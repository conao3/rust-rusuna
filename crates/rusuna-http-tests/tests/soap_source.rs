use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use rusuna_async_graphql::{Builder, SoapSource, SoapVersion};
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

const SOAP11: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const SOAP12: &str = "http://www.w3.org/2003/05/soap-envelope";
const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";

const ORDER_SDL: &str = r#"
    type Query {
      read: String @soap(source: "orders", operation: "Read", namespace: "urn:service", roles: ["reader", "writer"])
    }
    type Mutation {
      submit(
        z: String!
        order: OrderInput! @column(name: "Order")
        status: [Status]
        nullable: String @xml(nillable: true)
        omitted: String @xml(nillable: true)
        entries: [String] @xml(item: "entry", nillable: true)
        context: String @xml(attribute: true)
      ): String @soap(source: "orders", operation: "Submit", namespace: "urn:service", action: "urn:submit",
                     result: ["Receipt"], roles: ["writer"])
    }
    input OrderInput @xml(namespace: "urn:orders", type: "{urn:models}Order") {
      z: String!
      amount: AmountInput!
      a: String! @xml(namespace: "")
      note: String @xml(nillable: true)
      omitted: String @xml(nillable: true)
      id: ID! @xml(attribute: true)
    }
    input AmountInput {
      value: String! @xml(text: true)
      currency: String! @column(name: "unit") @xml(attribute: true, namespace: "urn:money")
    }
    enum Status { OPEN CLOSED }
"#;

#[derive(Debug)]
struct Call {
    method: Method,
    headers: HeaderMap,
    body: String,
}

async fn upstream(
    respond: impl Fn(&Call, usize) -> Response + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Call>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let respond = Arc::new(respond);
    let app = Router::new()
        .fallback(
            move |State(calls): State<Arc<Mutex<Vec<Call>>>>, method: Method, headers, body| {
                let mut calls = calls.lock().unwrap();
                let call = Call {
                    method,
                    headers,
                    body,
                };
                let response = respond(&call, calls.len());
                calls.push(call);
                async { response }
            },
        )
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/soap", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, calls)
}

fn xml(status: StatusCode, envelope: &str, body: &str) -> Response {
    (
        status,
        [("content-type", "text/xml")],
        format!(r#"<s:Envelope xmlns:s="{envelope}"><s:Body>{body}</s:Body></s:Envelope>"#),
    )
        .into_response()
}

fn schema(sdl: &str, source: SoapSource, role: &str) -> async_graphql::dynamic::Schema {
    Builder::new(Arc::new(rusuna::Schema::from_sdl(sdl).unwrap()), role)
        .soap(source)
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap()
}

async fn execute(
    schema: &async_graphql::dynamic::Schema,
    role: &str,
    document: &str,
    variables: Json,
) -> Json {
    let request = async_graphql::Request::new(document)
        .variables(async_graphql::Variables::from_json(variables))
        .data(rusuna::Session::new(role));
    serde_json::to_value(schema.execute(request).await).unwrap()
}

#[tokio::test]
async fn soap_mutations_serialize_typed_inputs_in_sdl_order_in_both_versions() {
    for (version, envelope, content_type, prefix) in [
        (SoapVersion::V1_1, SOAP11, "text/xml; charset=utf-8", "m:"),
        (
            SoapVersion::V1_2,
            SOAP12,
            r#"application/soap+xml; charset=utf-8; action="urn:submit""#,
            "",
        ),
    ] {
        let (url, calls) = upstream(move |_, _| {
            let receipt = if version == SoapVersion::V1_1 {
                "<m:Receipt>ok</m:Receipt>"
            } else {
                "<Receipt>ok</Receipt>"
            };
            xml(
                StatusCode::OK,
                envelope,
                &format!(r#"<m:SubmitResponse xmlns:m="urn:service">{receipt}</m:SubmitResponse>"#),
            )
        })
        .await;
        let sdl = if version == SoapVersion::V1_2 {
            ORDER_SDL.replace(
                "result: [\"Receipt\"]",
                "elements: UNQUALIFIED, result: [\"Receipt\"]",
            )
        } else {
            ORDER_SDL.to_owned()
        };
        let schema = schema(
            &sdl,
            SoapSource::new("orders", &url).unwrap().version(version),
            "writer",
        );
        let result = execute(
            &schema,
            "writer",
            r#"mutation ($order: OrderInput!, $omitted: String) {
                submit(entries: ["one", "two"], context: "context&", omitted: $omitted,
                       status: [OPEN, null, CLOSED], order: $order, nullable: null, z: "first")
            }"#,
            json!({ "order": {
                "id": "a<&>\"'\t\n\r", "z": "nested <&", "note": null, "a": "last",
                "amount": {"currency": "a<&>\"'", "value": " a<&>\"' "},
            }}),
        )
        .await;
        assert_eq!(result, json!({"data":{"submit":"ok"}}));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!(call.method, Method::POST);
        assert_eq!(call.headers["content-type"], content_type);
        if version == SoapVersion::V1_1 {
            assert_eq!(call.headers["soapaction"], r#""urn:submit""#);
        } else {
            assert!(!call.headers.contains_key("soapaction"));
        }
        let expected = [
            format!(r#"<soap:Envelope xmlns:soap="{envelope}"><soap:Body><m:Submit xmlns:m="urn:service" context="context&amp;">"#),
            format!("<{prefix}z>first</{prefix}z>"),
            format!(r#"<ns1:Order xmlns:ns1="urn:orders" xmlns:xsi="{XSI}" xmlns:ns2="urn:models" xsi:type="ns2:Order" id="a&lt;&amp;&gt;&quot;&apos;&#9;&#10;&#13;">"#),
            r#"<ns3:z xmlns:ns3="urn:orders">nested &lt;&amp;</ns3:z>"#.into(),
            r#"<ns4:amount xmlns:ns4="urn:orders" xmlns:ns5="urn:money" ns5:unit="a&lt;&amp;&gt;&quot;&apos;"> a&lt;&amp;&gt;&quot;&apos; </ns4:amount>"#.into(),
            format!(r#"<a>last</a><ns6:note xmlns:ns6="urn:orders" xmlns:xsi="{XSI}" xsi:nil="true"/></ns1:Order>"#),
            format!("<{prefix}status>OPEN</{prefix}status><{prefix}status>CLOSED</{prefix}status>"),
            format!(r#"<{prefix}nullable xmlns:xsi="{XSI}" xsi:nil="true"/>"#),
            format!("<{prefix}entries><{prefix}entry>one</{prefix}entry><{prefix}entry>two</{prefix}entry></{prefix}entries>"),
            "</m:Submit></soap:Body></soap:Envelope>".into(),
        ].concat();
        assert_eq!(call.body, expected);
    }
}

#[tokio::test]
async fn soap_typed_templates_preserve_omission_defaults_and_empty_wrappers() {
    let sdl = r#"
        type Query {
          send(data: Values!, wrapped: [String] @xml(item: "entry", nillable: true)): String
            @soap(source: "orders", operation: "Send", namespace: "urn:service",
                  body: {z: "{{data}}", a: "{{wrapped}}"}, roles: ["writer"])
        }
        input Values {
          omitted: String @xml(nillable: true)
          actual: String @xml(nillable: true)
          fallback: String = "default"
          repeated: [Kind]!
        }
        enum Kind { ONE }
    "#;
    let (url, calls) = upstream(|_, _| {
        xml(
            StatusCode::OK,
            SOAP11,
            r#"<SendResponse xmlns="urn:service">ok</SendResponse>"#,
        )
    })
    .await;
    let schema = schema(sdl, SoapSource::new("orders", &url).unwrap(), "writer");
    let query = r#"query ($absent: String, $list: [String]) {
        send(data: {repeated: ONE, actual: null, omitted: $absent}, wrapped: $list)
    }"#;
    for (variables, expected) in [
        (json!({}), String::new()),
        (
            json!({"list": null}),
            format!(r#"<m:a xmlns:xsi="{XSI}" xsi:nil="true"/>"#),
        ),
        (json!({"list": []}), "<m:a></m:a>".into()),
    ] {
        assert_eq!(
            execute(&schema, "writer", query, variables).await,
            json!({"data":{"send":"ok"}})
        );
        let calls = calls.lock().unwrap();
        let body = &calls.last().unwrap().body;
        assert_eq!(
            body,
            &format!(
                r#"<soap:Envelope xmlns:soap="{SOAP11}"><soap:Body><m:Send xmlns:m="urn:service"><m:z><m:actual xmlns:xsi="{XSI}" xsi:nil="true"/><m:fallback>default</m:fallback><m:repeated>ONE</m:repeated></m:z>{expected}</m:Send></soap:Body></soap:Envelope>"#
            )
        );
    }
}

#[tokio::test]
async fn soap_rejects_invalid_xml_in_nested_element_text_and_attributes() {
    let (url, calls) = upstream(|_, _| StatusCode::OK.into_response()).await;
    let schema = schema(
        ORDER_SDL,
        SoapSource::new("orders", &url).unwrap(),
        "writer",
    );
    for (z, currency, value) in [
        ("bad\0", "USD", "value"),
        ("z", "bad\u{1}", "value"),
        ("z", "USD", "bad\u{fffe}"),
    ] {
        let result = execute(&schema, "writer", "mutation ($order: OrderInput!) { submit(z: \"first\", order: $order) }",
            json!({"order": {"id": "id", "z": z, "a": "last", "amount": {"currency": currency, "value": value}}})).await;
        assert_eq!(
            result["errors"][0]["extensions"]["code"], "validation-failed",
            "{result}"
        );
        assert!(
            result["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("XML 1.0")
        );
    }
    assert!(calls.lock().unwrap().is_empty());
}

const MUTATIONS: &str = r#"
    type Query {
      read: String @soap(source: "orders", operation: "Read", namespace: "urn:service", roles: ["reader", "writer"])
    }
    type Mutation {
      remove(id: ID!): String
        @soap(source: "orders", operation: "Remove", namespace: "urn:service", roles: ["writer"])
      absent: String
        @soap(source: "orders", operation: "Remove", namespace: "urn:service",
              null_fault: ["Missing"], roles: ["writer"])
    }
"#;

#[tokio::test]
async fn soap_mutations_send_each_call_once_in_document_order() {
    let (url, calls) = upstream(|_, index| {
        xml(
            StatusCode::OK,
            SOAP11,
            &format!(r#"<RemoveResponse xmlns="urn:service">{index}</RemoveResponse>"#),
        )
    })
    .await;
    let schema = schema(
        MUTATIONS,
        SoapSource::new("orders", &url).unwrap(),
        "writer",
    );
    let result = execute(
        &schema,
        "writer",
        r#"
        mutation { z: remove(id: "first") ...Middle a: remove(id: "first") }
        fragment Middle on Mutation { m: remove(id: "middle") }
    "#,
        json!({}),
    )
    .await;
    assert_eq!(result, json!({"data":{"z":"0", "m":"1", "a":"2"}}));
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].body, calls[2].body);
    assert!(calls[0].body.contains("<m:id>first</m:id>"));
    assert!(calls[1].body.contains("<m:id>middle</m:id>"));
}

#[tokio::test]
async fn soap_mutations_do_not_retry_503() {
    let (url, calls) =
        upstream(|_, _| (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")]).into_response())
            .await;
    let schema = schema(
        MUTATIONS,
        SoapSource::new("orders", &url)
            .unwrap()
            .retry(2, Duration::ZERO),
        "writer",
    );
    let result = execute(
        &schema,
        "writer",
        r#"mutation { remove(id: "first") }"#,
        json!({}),
    )
    .await;
    assert_eq!(
        result["errors"][0]["extensions"]["code"], "soap-source-error",
        "{result}"
    );
    assert_eq!(
        result["errors"][0]["extensions"]["http"]["status"], 503,
        "{result}"
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn soap_mutations_follow_role_visibility() {
    let (url, calls) = upstream(|_, _| StatusCode::OK.into_response()).await;
    for (role, mutation) in [
        ("reader", Json::Null),
        (
            "writer",
            json!({"fields":[{"name":"remove"},{"name":"absent"}]}),
        ),
        (
            "admin",
            json!({"fields":[{"name":"remove"},{"name":"absent"}]}),
        ),
    ] {
        let schema = schema(MUTATIONS, SoapSource::new("orders", &url).unwrap(), role);
        let result = execute(
            &schema,
            role,
            "{ __schema { mutationType { fields { name } } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            result,
            json!({"data":{"__schema":{"mutationType":mutation}}})
        );
        if role == "reader" {
            let rejected =
                execute(&schema, role, r#"mutation { remove(id: "a") }"#, json!({})).await;
            assert!(rejected["errors"].is_array(), "{rejected}");
        }
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn soap_mutations_report_or_map_faults_at_any_http_status() {
    for status in [StatusCode::OK, StatusCode::INTERNAL_SERVER_ERROR] {
        let (url, calls) = upstream(move |_, _| xml(status, SOAP12, r#"
            <s:Fault xmlns:m="urn:service">
              <s:Code><s:Value>s:Sender</s:Value><s:Subcode><s:Value>m:Missing</s:Value></s:Subcode></s:Code>
              <s:Reason><s:Text xml:lang="en">Unknown order</s:Text></s:Reason>
              <s:Detail><m:order>1</m:order></s:Detail>
            </s:Fault>
        "#)).await;
        let schema = schema(
            MUTATIONS,
            SoapSource::new("orders", &url)
                .unwrap()
                .version(SoapVersion::V1_2),
            "writer",
        );
        assert_eq!(
            execute(&schema, "writer", "mutation { absent }", json!({})).await,
            json!({"data":{"absent":null}})
        );
        let result = execute(
            &schema,
            "writer",
            r#"mutation { remove(id: "first") absent }"#,
            json!({}),
        )
        .await;
        assert_eq!(result["data"], Json::Null);
        assert_eq!(result["errors"][0]["path"], json!(["remove"]));
        assert_eq!(
            result["errors"][0]["extensions"],
            json!({
                "code":"soap-fault", "fault":{"code":"s:Sender", "subcode":"m:Missing"}
            })
        );
        assert_eq!(calls.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn soap_reads_namespaced_attributes_element_text_and_choice_fields() {
    let (url, _) = upstream(|_, _| {
        xml(
            StatusCode::OK,
            SOAP11,
            &format!(
                r#"
        <Response xmlns="urn:service" xmlns:i="{XSI}" xmlns:a="urn:alternate">
          <Result type="plain" a:type="wrong" i:type="a:Derived" i:nil="false">
            <Number a:unit="kg" unit="wrong"> 4<![CDATA[2]]> </Number>
          </Result>
        </Response>
    "#
            ),
        )
    })
    .await;
    let sdl = r#"
        type Query {
          result: Result! @soap(source: "orders", operation: "Read", namespace: "urn:service", response: "Response", result: ["Result"], roles: ["writer"])
          typeName: String @soap(source: "orders", operation: "Read", namespace: "urn:service", response: "Response", result: ["Result"], roles: ["writer"])
            @column(name: "type") @xml(attribute: true, namespace: "http://www.w3.org/2001/XMLSchema-instance")
        }
        type Result {
          kind: String! @column(name: "type") @xml(attribute: true, namespace: "http://www.w3.org/2001/XMLSchema-instance")
          plain: String! @column(name: "type") @xml(attribute: true)
          missing: String @xml(attribute: true)
          number: Number @column(name: "Number")
          other: String
        }
        type Number {
          unit: String! @xml(attribute: true, namespace: "urn:alternate")
          value: Int! @xml(text: true)
        }
    "#;
    let schema = schema(sdl, SoapSource::new("orders", &url).unwrap(), "writer");
    let result = execute(
        &schema,
        "writer",
        "{ typeName result { kind plain missing number { unit value } other } }",
        json!({}),
    )
    .await;
    assert_eq!(
        result,
        json!({"data":{
            "typeName":"a:Derived",
            "result":{"kind":"a:Derived","plain":"plain","missing":null,"number":{"unit":"kg","value":42},"other":null}
        }})
    );
}

#[tokio::test]
async fn soap_keeps_non_whitespace_text_in_json_elements_with_attributes() {
    let (url, _) = upstream(|_, _| {
        xml(
            StatusCode::OK,
            SOAP11,
            r#"
        <ReadResponse xmlns="urn:service"><value unit="kg"> 2 &amp; 3 </value>
          <value unit="g"> &#9; </value><value>plain</value>
          <mixed name="tag">left<child>value</child>right</mixed>
        </ReadResponse>
    "#,
        )
    })
    .await;
    let schema = schema(
        r#"
        scalar JSON
        type Query {
          read: JSON @soap(source: "orders", operation: "Read", namespace: "urn:service", roles: ["writer"])
        }
    "#,
        SoapSource::new("orders", &url).unwrap(),
        "writer",
    );
    let result = execute(&schema, "writer", "{ read }", json!({})).await;
    assert_eq!(
        result,
        json!({"data":{"read":{
            "value":[{"@unit":"kg", "#text":" 2 & 3 "}, {"@unit":"g"}, "plain"],
            "mixed":{"@name":"tag", "#text":"leftright", "child":"value"}
        }}})
    );
}

#[test]
fn soap_sdl_preserves_mutation_and_xml_mappings_and_rejects_sql_compilation() {
    let schema = rusuna::Schema::from_sdl(ORDER_SDL).unwrap();
    let expanded = schema.expanded_sdl("writer").unwrap();
    assert!(
        expanded.contains(
            r#"input OrderInput @xml(namespace: "urn:orders", type: "{urn:models}Order")"#
        )
    );
    assert!(expanded.contains(r#"entries: [String] @xml(item: "entry", nillable: true)"#));
    assert!(expanded.contains(r#"value: String! @xml(text: true)"#));
    let hidden = schema.expanded_sdl("reader").unwrap();
    assert!(!hidden.contains("submit("));
    assert!(!hidden.contains("OrderInput"));
    let error = schema.compile(
        r#"mutation { submit(z: "test", order: {z: "z", a: "a", amount: {value: "1", currency: "USD"}, id: "1"}) }"#,
        &json!({}), None, &rusuna::Session::new("writer"),
    ).unwrap_err();
    assert!(matches!(error, rusuna::Error::SoapField { field } if field == "submit"));
}

#[test]
fn soap_sdl_rejects_unknown_and_incompatible_xml_arguments() {
    for (arg_type, mapping, expected) in [
        (
            "String",
            "unknown: true",
            "unknown or repeated argument unknown",
        ),
        (
            "String",
            "attribute: true, attribute: false",
            "unknown or repeated argument attribute",
        ),
        ("String", "attribute: \"true\"", "must be a Boolean"),
        (
            "String",
            "attribute: true, text: true",
            "contradictory @xml arguments",
        ),
        (
            "String",
            "attribute: true, nillable: true",
            "contradictory @xml arguments",
        ),
        (
            "String",
            "attribute: true, type: \"{urn:types}Kind\"",
            "contradictory @xml arguments",
        ),
        (
            "String",
            "text: true, namespace: \"urn:types\"",
            "contradictory @xml arguments",
        ),
        ("String", "type: \"x:Kind\"", "requires {namespace}name"),
        (
            "String",
            "type: \"{urn:types}x:Kind\"",
            "invalid XML local name",
        ),
        ("String", "item: \"entry\"", "requires a list"),
        ("[String]", "attribute: true", "require a scalar field"),
        ("Input", "text: true", "require a scalar field"),
    ] {
        let sdl = format!(
            r#"
            input Input {{ value: String }}
            type Query {{ read(value: {arg_type} @xml({mapping})): String
                @soap(source: "orders", operation: "Read", namespace: "urn:service") }}
        "#
        );
        let error = rusuna::Schema::from_sdl(&sdl).err().unwrap().to_string();
        assert!(error.contains(expected), "{sdl}: {error}");
    }
    for definition in [
        r#"input Input @xml(attribute: true) { value: String }"#,
        r#"input Input { a: String @xml(text: true) b: String @xml(text: true) }"#,
        r#"input Input { a: String @xml(text: true) b: String }"#,
        r#"input Input { a: String @xml(text: true, unknown: true) }"#,
        r#"input Input { a: String @xml(attribute: true) b: String @column(name: "a") @xml(attribute: true) }"#,
        r#"input Input { a: String @column(name: "xmlns") @xml(attribute: true) }"#,
    ] {
        let sdl = format!(
            r#"{definition}
            type Query {{ read(value: Input): String @soap(source: "orders", operation: "Read", namespace: "urn:service") }}
        "#
        );
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
}
