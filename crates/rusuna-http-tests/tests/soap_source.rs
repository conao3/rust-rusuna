mod support;

use async_graphql::Request;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json as AxumJson, Router};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, TimeDelta};
use futures_util::StreamExt;
use rusuna::{Session, Value};
use rusuna_server::graphql::{
    Builder, ClientHeaders, PasswordType, RemoteSchema, RestSource, SoapSource, SoapVersion,
};
use serde_json::{Value as Json, json};
use sha1::{Digest, Sha1};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use support::database;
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
    uri: Uri,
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
            move |State(calls): State<Arc<Mutex<Vec<Call>>>>,
                  method: Method,
                  uri: Uri,
                  headers,
                  body| {
                let mut calls = calls.lock().unwrap();
                let call = Call {
                    method,
                    uri,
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

fn soap_reply(envelope: &str, operation: &str, children: &str) -> Response {
    xml(
        StatusCode::OK,
        envelope,
        &format!("<{operation}Response xmlns=\"urn:service\">{children}</{operation}Response>"),
    )
}

fn user(owner: i64) -> Session {
    Session::new("user")
        .variable("x-hasura-user-id", Value::Int(owner))
        .variable("owner", Value::Int(owner))
}

async fn query(schema: &async_graphql::dynamic::Schema, document: &str, session: Session) -> Json {
    serde_json::to_value(schema.execute(Request::new(document).data(session)).await).unwrap()
}

#[tokio::test]
async fn soap_and_rest_share_response_filters_permissions_and_aggregates() {
    let (url, calls) = upstream(|call, _| {
        if call.method == Method::GET {
            return AxumJson(json!([
                {"ID": "b", "Owner": 7, "Amount": 12, "Detail": {"Zone": "east"}},
                {"ID": "z", "Owner": 9, "Amount": 1000, "Detail": {"Zone": "east"}},
                {"ID": "a", "Owner": 7, "Amount": 20, "Detail": {"Zone": "east"}},
                {"ID": "c", "Owner": 7, "Amount": 4, "Detail": {"Zone": "west"}}
            ])).into_response();
        }
        soap_reply(SOAP11, "Search", concat!(
            "<Row><ID>b</ID><Owner>7</Owner><Amount>12</Amount><Detail><Zone>east</Zone></Detail></Row>",
            "<Row><ID>z</ID><Owner>9</Owner><Amount>1000</Amount><Detail><Zone>east</Zone></Detail></Row>",
            "<Row><ID>a</ID><Owner>7</Owner><Amount>20</Amount><Detail><Zone>east</Zone></Detail></Row>",
            "<Row><ID>c</ID><Owner>7</Owner><Amount>4</Amount><Detail><Zone>west</Zone></Detail></Row>"
        ))
    }).await;
    let sdl = rusuna::Schema::from_sdl(
        r#"
        type Query {
          soapRows: [Row!]! @soap(source: "api", operation: "Search", namespace: "urn:service",
                                   result: ["Row"], filter: true, roles: ["user"])
          restRows: [Row!]! @rest(source: "api", path: "/rows", filter: true, roles: ["user"])
          soapOne: Row @soap(source: "api", operation: "Search", namespace: "urn:service",
                              result: ["Row"], roles: ["user"])
        }
        type Row @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}},
                             columns: ["id", "amount", "detail"], limit: 2) {
          id: ID! @column(name: "ID")
          owner: Int! @column(name: "Owner")
          amount: Int! @column(name: "Amount")
          detail: Detail! @column(name: "Detail")
        }
        type Detail { zone: String! @column(name: "Zone") }
    "#,
    )
    .unwrap();
    let schema = Builder::new(Arc::new(sdl), "user")
        .soap(SoapSource::new("api", &url).unwrap())
        .rest(RestSource::new("api", url.strip_suffix("/soap").unwrap()).unwrap())
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap();
    for field in ["soapRows", "restRows"] {
        let result = query(&schema, &format!(r#"{{
            rows: {field}(where: {{detail: {{zone: {{_eq: "east"}}}}}},
                           order_by: [{{amount: desc}}], offset: 1, limit: 1) {{ id amount }}
            summary: {field}_aggregate(order_by: [{{amount: desc}}]) {{
              nodes {{ id detail {{ zone }} }}
              aggregate {{ count sum {{ amount }} avg {{ amount }} min {{ amount }} max {{ amount }} }}
            }}
        }}"#), user(7)).await;
        assert_eq!(
            result,
            json!({"data": {
                "rows": [{"id": "b", "amount": 12}],
                "summary": {
                    "nodes": [{"id": "a", "detail": {"zone": "east"}}, {"id": "b", "detail": {"zone": "east"}}],
                    "aggregate": {"count": 3, "sum": {"amount": 36}, "avg": {"amount": 12.0},
                                  "min": {"amount": 4}, "max": {"amount": 20}}
                }
            }})
        );
    }
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(
        query(&schema, "{ soapOne { id } }", user(9)).await,
        json!({"data": {"soapOne": null}})
    );
    assert!(
        query(&schema, "{ soapRows { owner } }", user(7))
            .await
            .get("errors")
            .is_some()
    );
}

#[tokio::test]
async fn soap_relates_to_tables_and_runs_table_fields_in_nodes_and_returning() {
    let (url, calls) = upstream(|call, _| {
        if call.body.contains("<m:Parents ") {
            return soap_reply(
                SOAP11,
                "Parents",
                concat!(
                    "<Row><Owner>7</Owner><Group>west</Group></Row>",
                    "<Row><Owner>9</Owner><Group>east</Group></Row>"
                ),
            );
        }
        if call.body.contains("<m:Batch ") {
            return soap_reply(
                SOAP11,
                "Batch",
                concat!(
                    "<Row><Key>c</Key><Owner>9</Owner><Label>private</Label></Row>",
                    "<Row><Key>a</Key><Owner>7</Owner><Label>first</Label></Row>",
                    "<Row><Key>b</Key><Owner>7</Owner><Label>second</Label></Row>"
                ),
            );
        }
        assert!(call.body.contains("<m:Code>new</m:Code>"), "{}", call.body);
        soap_reply(SOAP11, "Detail", "<Label>inserted</Label>")
    })
    .await;
    let pool = database("http_soap_tables", &[]).await;
    sqlx::raw_sql(
        "CREATE TABLE account (id integer PRIMARY KEY, owner integer NOT NULL, region text NOT NULL, code text);
         INSERT INTO account VALUES (1, 7, 'west', 'a'), (2, 7, 'west', 'a'),
             (3, 7, 'west', 'b'), (4, 9, 'west', 'hidden'), (5, 7, 'east', 'c'),
             (6, 7, 'east', NULL);",
    ).execute(&pool).await.unwrap();
    let sdl = rusuna::Schema::from_sdl(r#"
        type Query {
          parents: [Parent!]! @soap(source: "api", operation: "Parents", namespace: "urn:service",
                                    roles: ["user"], result: ["Row"], subscribe: true)
          accounts: [Account!]! @list
          accounts_aggregate: Account_aggregate! @aggregate(target: "Account")
        }
        type Parent @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["accounts"]) {
          owner: Int! @column(name: "Owner")
          region: String! @column(name: "Group")
          accounts: [Account!]! @relation(columns: ["region"], references: ["region"])
        }
        type Account @table(name: "account") @primary_key(columns: ["id"])
          @permission(role: "user", columns: ["id", "code", "region"], where: {owner: {_eq: "$owner"}},
                      allow_aggregations: true) {
          id: Int!
          owner: Int!
          region: String!
          code: String
          detail: String @soap(source: "api", operation: "Detail", namespace: "urn:service",
                               roles: ["user"], body: {Code: "{{code}}"}, result: ["Label"])
          batch: Detail @soap(source: "api", operation: "Batch", namespace: "urn:service",
                               roles: ["user"], body: {Keys: "{{code}}"}, result: ["Row"],
                               batch: {element: "Keys", key: "Key", max_size: 2})
        }
        type Detail @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["label"]) {
          key: String! @column(name: "Key")
          owner: Int! @column(name: "Owner")
          label: String! @column(name: "Label")
        }
    "#).unwrap();
    let builder = |role| {
        Builder::new(Arc::new(sdl.clone()), role)
            .soap(SoapSource::new("api", &url).unwrap())
            .build()
            .unwrap()
            .schema()
            .data(pool.clone())
            .finish()
            .unwrap()
    };

    let schema = builder("user");
    assert_eq!(query(&schema, "{ parents { accounts(where: {id: {_gte: 2}}, order_by: [{id: desc}]) { id batch { label } } } }", user(7)).await,
        json!({"data": {"parents": [{"accounts": [{"id": 3, "batch": {"label": "second"}}, {"id": 2, "batch": {"label": "first"}}]}]}}));
    assert_eq!(query(&schema, "{ accounts_aggregate(order_by: [{id: asc}]) { aggregate { count } nodes { id batch { label } } } }", user(7)).await,
        json!({"data": {"accounts_aggregate": {"aggregate": {"count": 5}, "nodes": [
            {"id": 1, "batch": {"label": "first"}}, {"id": 2, "batch": {"label": "first"}},
            {"id": 3, "batch": {"label": "second"}}, {"id": 5, "batch": null}, {"id": 6, "batch": null}
        ]}}}));
    let response = query(
        &builder("admin"),
        r#"mutation { insert_account: insert_Account(objects: [{id: 7, owner: 7, region: "north", code: "new"}]) {
            returning { id detail }
        } }"#,
        Session::new("admin"),
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"insert_account": {"returning": [{"id": 7, "detail": "inserted"}]}}})
    );
    let mut stream = schema.execute_stream(
        Request::new("subscription { parents { accounts { batch { label } } } }").data(user(7)),
    );
    let response = serde_json::to_value(stream.next().await.unwrap()).unwrap();
    assert_eq!(
        response["errors"][0]["extensions"]["code"],
        "validation-failed"
    );
    let calls = calls.lock().unwrap();
    let batches: Vec<_> = calls
        .iter()
        .filter(|call| call.body.contains("<m:Batch "))
        .collect();
    assert_eq!(batches.len(), 3);
    assert!(batches.iter().all(|call| !call.body.contains("hidden")));
    assert_eq!(
        batches
            .iter()
            .map(|call| call.body.matches("<m:Keys>").count())
            .sum::<usize>(),
        5
    );
}

#[tokio::test]
async fn soap_remote_relations_receive_mapped_keys_from_permitted_rows() {
    let (url, calls) = upstream(|call, _| {
        if call.uri.path() == "/remote" {
            let request: Json = serde_json::from_str(&call.body).unwrap();
            assert_eq!(request["variables"], json!({"v0": 17}));
            return AxumJson(json!({"data": {"r0": {"message": "item 17"}}})).into_response();
        }
        soap_reply(
            SOAP11,
            "Parents",
            concat!(
                "<Row><Key>17</Key><Owner>7</Owner></Row>",
                "<Row><Key>98</Key><Owner>9</Owner></Row>",
                "<Row><Key>17</Key><Owner>7</Owner></Row>"
            ),
        )
    })
    .await;
    let sdl = rusuna::Schema::from_sdl(r#"
        type Query { parents: [Parent!]! @soap(source: "api", operation: "Parents",
                    namespace: "urn:service", roles: ["user"], result: ["Row"]) }
        type Parent @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["label"]) {
          id: Int! @column(name: "Key")
          owner: Int! @column(name: "Owner")
          label: Label @remote_relation(schema: "remote", field: "label", arguments: {id: "{{id}}"})
        }
    "#).unwrap();
    let schema = Builder::new(Arc::new(sdl), "user")
        .soap(SoapSource::new("api", &url).unwrap())
        .remote(
            RemoteSchema::new("remote", &url.replace("/soap", "/remote"))
                .unwrap()
                .sdl("type Query { label(id: Int!): Label } type Label { message: String! }")
                .roles(["user"]),
        )
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap();
    assert_eq!(
        query(&schema, "{ parents { label { message } } }", user(7)).await,
        json!({"data": {"parents": [{"label": {"message": "item 17"}}, {"label": {"message": "item 17"}}]}})
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn mixed_sources_render_parent_values_deduplicate_and_report_source_errors() {
    for (version, envelope) in [(SoapVersion::V1_1, SOAP11), (SoapVersion::V1_2, SOAP12)] {
        let (url, calls) = upstream(move |call, _| {
            if call.method == Method::GET {
                return match call.uri.path() {
                    "/parent" => AxumJson(json!({"WireID": "a&b"})).into_response(),
                    "/rest" => {
                        assert_eq!(call.uri.query(), Some("key=a%26b"));
                        AxumJson(json!("rest")).into_response()
                    }
                    "/bad" => (StatusCode::BAD_GATEWAY, "failed").into_response(),
                    other => panic!("unexpected REST path {other}"),
                };
            }
            if call.body.contains("<m:Parent ") {
                return soap_reply(envelope, "Parent", "<WireID>a&amp;b</WireID>");
            }
            assert!(
                call.body.contains("<m:Key>a&amp;b</m:Key>"),
                "{}",
                call.body
            );
            if call.body.contains("<m:Child ") {
                soap_reply(envelope, "Child", "<Value>soap</Value>")
            } else {
                (StatusCode::OK, "invalid envelope").into_response()
            }
        })
        .await;
        let sdl = rusuna::Schema::from_sdl(r#"
            type Query {
              soap: Parent @soap(source: "api", operation: "Parent", namespace: "urn:service")
              rest: Parent @rest(source: "api", path: "/parent")
            }
            type Parent {
              id: String! @column(name: "WireID")
              rest: String @rest(source: "api", path: "/rest", query: {key: "{{id}}"})
              soap: String @soap(source: "api", operation: "Child", namespace: "urn:service",
                                 body: {Key: "{{id}}"}, result: ["Value"])
              badSoap: String @soap(source: "api", operation: "Bad", namespace: "urn:service", body: {Key: "{{id}}"})
              badRest: String @rest(source: "api", path: "/bad")
            }
        "#).unwrap();
        let schema = Builder::new(Arc::new(sdl), "admin")
            .soap(SoapSource::new("api", &url).unwrap().version(version))
            .rest(RestSource::new("api", url.strip_suffix("/soap").unwrap()).unwrap())
            .build()
            .unwrap()
            .schema()
            .finish()
            .unwrap();
        let result = query(
            &schema,
            "{ soap { id rest soap again: soap badRest } rest { id soap badSoap } }",
            Session::new("admin"),
        )
        .await;
        assert_eq!(
            result["data"],
            json!({
                "soap": {"id": "a&b", "rest": "rest", "soap": "soap", "again": "soap", "badRest": null},
                "rest": {"id": "a&b", "soap": "soap", "badSoap": null}
            })
        );
        let errors = result["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 2);
        for (path, code) in [
            (["soap", "badRest"], "rest-source-error"),
            (["rest", "badSoap"], "soap-source-error"),
        ] {
            assert!(
                errors.iter().any(
                    |error| error["path"] == json!(path) && error["extensions"]["code"] == code
                ),
                "{errors:?}"
            );
        }
        assert_eq!(calls.lock().unwrap().len(), 6);
    }
}

#[tokio::test]
async fn soap_nested_batches_escape_distinct_keys_skip_nulls_and_report_each_failure() {
    let (url, calls) = upstream(|call, _| {
        if call.method == Method::GET {
            return AxumJson(json!([{"Key": "a<&", "Owner": 7}, {"Key": "c", "Owner": 7}])).into_response();
        }
        if call.body.contains("<m:Parents ") {
            return soap_reply(SOAP11, "Parents", concat!(
                "<Row><Key>a&lt;&amp;</Key><Owner>7</Owner></Row>",
                "<Row><Key>b</Key><Owner>7</Owner></Row>",
                "<Row><Key>a&lt;&amp;</Key><Owner>7</Owner></Row>",
                "<Row><Key>hidden</Key><Owner>9</Owner></Row>",
                "<Row><Owner>7</Owner></Row>",
                "<Row><Key>c</Key><Owner>7</Owner></Row>"
            ));
        }
        assert!(!call.body.contains("hidden"));
        if call.body.contains("<m:Keys>b</m:Keys>") {
            assert!(call.body.contains("<m:Before>x</m:Before><m:Keys>a&lt;&amp;</m:Keys><m:Keys>b</m:Keys><m:After>y</m:After>"));
            return xml(StatusCode::OK, SOAP11, "<s:Fault><faultcode>s:Server</faultcode></s:Fault>");
        }
        if call.body.contains("<m:Keys>c</m:Keys>") && !call.body.contains("a&lt;&amp;") {
            return (StatusCode::BAD_GATEWAY, "bad gateway").into_response();
        }
        let mut response = soap_reply_with_header("Lookup", r#"<Trace xmlns="urn:trace">batch trace</Trace>"#, concat!(
            "<Item><WireKey>c</WireKey><Owner>9</Owner><Label>blocked</Label></Item>",
            "<Item><WireKey>a&lt;&amp;</WireKey><Owner>7</Owner><Label>visible</Label></Item>"
        ));
        response.headers_mut().insert("x-origin", "batch".parse().unwrap());
        response
    }).await;
    let sdl = rusuna::Schema::from_sdl(r#"
        scalar JSON
        type Query {
          parents: [Parent!]! @soap(source: "api", operation: "Parents", namespace: "urn:service",
                                    result: ["Row"], filter: true, roles: ["user"])
          restParents: [Parent!]! @rest(source: "api", path: "/parents", roles: ["user"])
        }
        type Parent @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["key", "lookup"]) {
          key: String @column(name: "Key")
          owner: Int! @column(name: "Owner")
          lookup: Item @soap(source: "api", operation: "Lookup", namespace: "urn:service",
                             body: {Before: "x", Keys: "{{key}}", After: "y"},
                             result: ["Item"], roles: ["user"],
                             batch: {element: "Keys", key: "key", max_size: 2})
        }
        type Item @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["label", "raw", "origin", "trace"]) {
          key: String! @column(name: "WireKey")
          owner: Int! @column(name: "Owner")
          label: String! @column(name: "Label")
          raw: JSON! @body
          origin: String @response_header(name: "x-origin")
          trace: String @soap_header(name: "Trace", namespace: "urn:trace")
        }
    "#).unwrap();
    let schema = Builder::new(Arc::new(sdl), "user")
        .soap(SoapSource::new("api", &url).unwrap())
        .rest(RestSource::new("api", url.strip_suffix("/soap").unwrap()).unwrap())
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap();
    let result = query(
        &schema,
        "{ parents { key lookup { label } alias: lookup { label } } }",
        user(7),
    )
    .await;
    let parents: Vec<_> = [Some("a<&"), Some("b"), Some("a<&"), None, Some("c")]
        .into_iter()
        .map(|key| json!({"key": key, "lookup": null, "alias": null}))
        .collect();
    assert_eq!(result["data"], json!({"parents": parents}));
    let errors = result["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 8);
    for (index, code) in [
        (0, "soap-fault"),
        (1, "soap-fault"),
        (2, "soap-fault"),
        (4, "soap-source-error"),
    ] {
        for field in ["lookup", "alias"] {
            assert!(
                errors
                    .iter()
                    .any(|error| error["path"] == json!(["parents", index, field])
                        && error["extensions"]["code"] == code),
                "{result}"
            );
        }
    }
    assert_eq!(calls.lock().unwrap().len(), 3);
    let result = query(&schema, "{ restParents { lookup { label raw origin trace } } parents_aggregate(where: {key: {_neq: \"b\"}}) { nodes { lookup { label } } } }", user(7)).await;
    assert_eq!(
        result,
        json!({"data": {
            "restParents": [{"lookup": {"label": "visible", "raw": {"WireKey": "a<&", "Owner": "7", "Label": "visible"}, "origin": "batch", "trace": "batch trace"}}, {"lookup": null}],
            "parents_aggregate": {"nodes": [{"lookup": {"label": "visible"}}, {"lookup": {"label": "visible"}}, {"lookup": null}]}
        }})
    );
    assert_eq!(calls.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn soap_pagination_preserves_element_order_and_stops_at_repeated_requests_and_limits() {
    let (url, calls) = upstream(|call, _| {
        let xml = call.body.as_str();
        if xml.contains("<m:Cursor ") {
            if xml.contains("<m:After>") {
                assert!(
                    xml.contains(
                        "<m:First>a</m:First><m:After>x&lt;&amp;</m:After><m:Last>b</m:Last>"
                    ),
                    "{xml}"
                );
                soap_reply(
                    SOAP11,
                    "Cursor",
                    "<Row>2</Row><Meta><Next>x&lt;&amp;</Next></Meta>",
                )
            } else {
                assert!(
                    xml.contains("<m:First>a</m:First><m:Last>b</m:Last>"),
                    "{xml}"
                );
                soap_reply(
                    SOAP11,
                    "Cursor",
                    "<Row>1</Row><Meta><Next>x&lt;&amp;</Next></Meta>",
                )
            }
        } else if xml.contains("<m:Offset ") {
            if xml.contains("<m:Skip>0</m:Skip>") {
                assert!(
                    xml.contains("<m:before>a</m:before><m:Skip>0</m:Skip><m:after>b</m:after>"),
                    "{xml}"
                );
                soap_reply(SOAP11, "Offset", "<Row>3</Row><Row>4</Row>")
            } else {
                assert!(
                    xml.contains("<m:before>a</m:before><m:Skip>2</m:Skip><m:after>b</m:after>"),
                    "{xml}"
                );
                soap_reply(SOAP11, "Offset", "<Row>5</Row>")
            }
        } else {
            assert!(
                xml.contains("<m:before>a</m:before><m:Skip>0</m:Skip>"),
                "{xml}"
            );
            soap_reply(SOAP11, "Limited", "<Row>6</Row><Row>7</Row>")
        }
    })
    .await;
    let schema = schema(
        r#"
        type Query {
          cursor: [Int!]! @soap(source: "api", operation: "Cursor", namespace: "urn:service",
                                body: {First: "a", After: null, Last: "b"}, result: ["Row"],
                                paginate: {cursor: {next: ["Meta", "Next"], element: "After"}})
          offset(before: String = "a", skip: Int = 999 @column(name: "Skip"), after: String = "b"): [Int!]!
            @soap(source: "api", operation: "Offset", namespace: "urn:service", result: ["Row"],
                  paginate: {offset: {element: "Skip", size: 2}})
          limited(before: String = "a"): [Int!]!
            @soap(source: "api", operation: "Limited", namespace: "urn:service", result: ["Row"],
                  paginate: {offset: {element: "Skip", size: 2}, max_pages: 1})
        }
    "#,
        SoapSource::new("api", &url).unwrap(),
        "admin",
    );
    let result = query(&schema, "{ cursor offset limited }", Session::new("admin")).await;
    assert_eq!(
        result,
        json!({"data": {"cursor": [1, 2], "offset": [3, 4, 5], "limited": [6, 7]}})
    );
    assert_eq!(calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn soap_response_fields_expose_http_headers_and_the_raw_result_element() {
    let (url, _) = upstream(|_, _| {
        let mut response = soap_reply(SOAP11, "Page",
            r#"<Noise>outside</Noise><Result unit="cm"><Length>15</Length><Tag>x</Tag><Tag>y</Tag></Result>"#);
        response.headers_mut().insert("x-total", "2".parse().unwrap());
        response.headers_mut().insert("x-broken", "text".parse().unwrap());
        response
    }).await;
    let schema = schema(
        r#"
        scalar JSON
        type Query {
          page: Page! @soap(source: "api", operation: "Page", namespace: "urn:service", result: ["Result"])
        }
        type Page {
          length: Int! @column(name: "Length")
          raw: JSON! @body
          total: Int @response_header(name: "X-Total")
          missing: String @response_header(name: "x-missing")
          broken: Boolean @response_header(name: "x-broken")
        }
    "#,
        SoapSource::new("api", &url).unwrap(),
        "admin",
    );
    let result = query(
        &schema,
        "{ page { length raw total missing broken } }",
        Session::new("admin"),
    )
    .await;
    assert_eq!(
        result["data"],
        json!({"page": {
            "length": 15, "raw": {"@unit": "cm", "Length": "15", "Tag": ["x", "y"]},
            "total": 2, "missing": null, "broken": null
        }})
    );
    assert_eq!(result["errors"].as_array().unwrap().len(), 1);
    assert_eq!(result["errors"][0]["path"], json!(["page", "broken"]));
    assert_eq!(
        result["errors"][0]["extensions"]["code"],
        "soap-source-error"
    );
}

#[tokio::test]
async fn soap_subscriptions_share_by_request_and_apply_each_subscribers_permissions() {
    let changed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (url, calls) = upstream({
        let changed = changed.clone();
        move |call, _| {
            assert!(call.body.contains("<wsse:UsernameToken>"));
            assert!(call.body.contains("urn:uuid:"));
            if call.body.contains("<Tenant>other</Tenant>") {
                return soap_reply(SOAP11, "Poll", "<Row><ID>9</ID><Owner>7</Owner></Row>");
            }
            if call.body.contains("<m:Group>5</m:Group>") {
                return soap_reply(SOAP11, "Poll", "<Row><ID>5</ID><Owner>7</Owner></Row>");
            }
            if call.headers.get("x-view").is_some() {
                return soap_reply(SOAP11, "Poll", "<Row><ID>8</ID><Owner>7</Owner></Row>");
            }
            let id = if changed.load(std::sync::atomic::Ordering::Relaxed) {
                3
            } else {
                2
            };
            soap_reply_with_header(
                "Poll",
                r#"<Trace xmlns="urn:trace">poll</Trace>"#,
                &format!(
                    "<Row><ID>1</ID><Owner>7</Owner></Row><Row><ID>{id}</ID><Owner>9</Owner></Row>"
                ),
            )
        }
    })
    .await;
    let (resume, paused) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || paused.recv().unwrap());
    tokio::time::pause();
    let source = SoapSource::new("api", &url)
        .unwrap()
        .forward_header("x-view")
        .unwrap()
        .soap_header("<Tenant>{{$tenant}}</Tenant>")
        .unwrap()
        .username_token("poll-user", PASSWORD, PasswordType::Digest)
        .timestamp(Duration::from_secs(60))
        .addressing(true)
        .poll_interval(Duration::from_secs(10));
    let sdl = r#"
        type Query {
          rows(group: Int = 4, unused: Int): [Row!]!
            @soap(source: "api", operation: "Poll", namespace: "urn:service", action: "urn:poll", body: {Group: "{{group}}"},
                  result: ["Row"], filter: true, subscribe: true, roles: ["user"])
        }
        type Row @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}}, columns: ["id", "trace"]) {
          id: Int! @column(name: "ID")
          owner: Int! @column(name: "Owner")
          trace: String @soap_header(name: "Trace", namespace: "urn:trace")
        }
    "#;
    let poll_user = |owner| user(owner).variable("tenant", Value::Text("same".into()));
    let first = schema(sdl, source.clone(), "user");
    let second = schema(sdl, source, "user");
    let mut first_stream = first.execute_stream(
        Request::new("subscription { rows(where: {id: {_eq: 1}}) { id } }").data(poll_user(7)),
    );
    let mut second_stream = second.execute_stream(
        Request::new("subscription { rows(unused: 100) { id trace } }").data(poll_user(9)),
    );
    assert_eq!(
        first_stream
            .next()
            .await
            .unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 1}]})
    );
    assert_eq!(
        second_stream
            .next()
            .await
            .unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 2, "trace": "poll"}]})
    );
    assert_eq!(calls.lock().unwrap().len(), 1);

    let mut changed_body = first
        .execute_stream(Request::new("subscription { rows(group: 5) { id } }").data(poll_user(7)));
    assert_eq!(
        changed_body
            .next()
            .await
            .unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 5}]})
    );
    let mut headers = HeaderMap::new();
    headers.insert("x-view", "extra".parse().unwrap());
    let mut changed_header = first.execute_stream(
        Request::new("subscription { rows { id } }")
            .data(poll_user(7))
            .data(ClientHeaders(headers)),
    );
    assert_eq!(
        changed_header
            .next()
            .await
            .unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 8}]})
    );
    let mut changed_soap_header = first.execute_stream(
        Request::new("subscription { rows { id } }")
            .data(user(7).variable("tenant", Value::Text("other".into()))),
    );
    assert_eq!(
        changed_soap_header
            .next()
            .await
            .unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 9}]})
    );
    assert_eq!(calls.lock().unwrap().len(), 4);
    changed.store(true, std::sync::atomic::Ordering::Relaxed);
    tokio::time::advance(Duration::from_secs(10)).await;
    let mut first_event = first_stream.next();
    let mut second_event = second_stream.next();
    let next = tokio::select! {
        biased;
        response = &mut first_event => panic!("permitted rows did not change: {response:?}"),
        response = &mut second_event => response,
    };
    assert_eq!(
        next.unwrap()
            .into_result()
            .unwrap()
            .data
            .into_json()
            .unwrap(),
        json!({"rows": [{"id": 3, "trace": "poll"}]})
    );
    assert_eq!(calls.lock().unwrap().len(), 5);
    resume.send(()).unwrap();
}

#[test]
fn soap_phase_four_rejects_incompatible_directives_in_sdl() {
    let operation = r#"source: "api", operation: "Read", namespace: "urn:service""#;
    for (field, options, types) in [
        ("items: [Int]", "filter: true", ""),
        (
            "items(where: Int): [Item]",
            "filter: true",
            "type Item { id: Int }",
        ),
        ("items: Int", "filter: 7", ""),
        ("items: [Int]", "paginate: {link: true}", ""),
        (
            "items: [Int]",
            "paginate: {offset: {query: \"skip\", size: 2}}",
            "",
        ),
        (
            "items: [Int]",
            "paginate: {offset: {element: \"bad:name\", size: 2}}",
            "",
        ),
        (
            "items: [Int]",
            "paginate: {cursor: {element: \"after\", next: [\"bad/name\"]}}",
            "",
        ),
        (
            "items: [Int]",
            "paginate: {offset: {element: \"skip\", size: 2}, max_pages: 1001}",
            "",
        ),
        (
            "items: Int",
            "paginate: {offset: {element: \"skip\", size: 2}}",
            "",
        ),
        (
            "items(skip: [Int]): [Int]",
            "paginate: {offset: {element: \"skip\", size: 2}}",
            "",
        ),
        (
            "items: [Item]",
            "batch: {element: \"key\", key: \"id\", max_size: 2}",
            "type Item { id: Int }",
        ),
        (
            "items: [Item]",
            "subscribe: \"true\"",
            "type Item { id: Int }",
        ),
        (
            "items: [Item]",
            "subscribe: true",
            "scalar JSON type Item { raw: JSON @body }",
        ),
        (
            "items: Item",
            "subscribe: true",
            "type Item { raw: String @body }",
        ),
        (
            "items: Item",
            "subscribe: true",
            "type Item { bad: ID @response_header(name: \"x-test\") }",
        ),
        (
            "items: Item",
            "response_empty: true",
            "scalar JSON type Item { nested: Nested } type Nested { raw: JSON @body }",
        ),
    ] {
        let sdl = format!("type Query {{ {field} @soap({operation}, {options}) }} {types}");
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
    for options in [
        "subscribe: true",
        "batch: {element: \"key\", key: \"id\", max_size: 0}",
        "batch: {element: \"key\", key: \"missing\", max_size: 2}",
        "batch: {element: \"other\", key: \"id\", max_size: 2}",
        "batch: {element: \"key\", key: \"id\", max_size: 2}, paginate: {offset: {element: \"offset\", size: 2}}",
    ] {
        let sdl = format!(
            r#"
            type Query {{ parent: Parent @soap({operation}) }}
            type Parent {{ id: Int lookup: Child @soap({operation}, body: {{key: "{{{{id}}}}"}}, {options}) }}
            type Child {{ id: Int }}
        "#
        );
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
    for options in [
        "subscribe: true",
        "paginate: {offset: {element: \"skip\", size: 2}}",
    ] {
        let sdl = format!(
            "type Query {{ read: Int @soap({operation}) }} type Mutation {{ write: [Int] @soap({operation}, {options}) }}"
        );
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
}

const WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
const WSU: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";
const WSA: &str = "http://www.w3.org/2005/08/addressing";
const PASSWORD: &str = "a secret <&é>";
const AUTH_SDL: &str = r#"
    type Query {
      read: Output @soap(source: "api", operation: "Read", namespace: "urn:service", action: "urn:read")
    }
    type Output {
      value: String @column(name: "Value")
      trace: String @soap_header(name: "Trace", namespace: "urn:trace")
    }
"#;

fn soap_reply_with_header(operation: &str, header: &str, children: &str) -> Response {
    (
        StatusCode::OK,
        [("content-type", "text/xml")],
        format!("<s:Envelope xmlns:s=\"{SOAP11}\"><s:Header>{header}</s:Header>\
                 <s:Body><{operation}Response xmlns=\"urn:service\">{children}</{operation}Response></s:Body></s:Envelope>"),
    )
        .into_response()
}

fn xml_child<'a, 'input>(
    parent: roxmltree::Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> roxmltree::Node<'a, 'input> {
    parent
        .children()
        .find(|node| {
            node.is_element()
                && node.tag_name().name() == name
                && node.tag_name().namespace().unwrap_or("") == namespace
        })
        .unwrap_or_else(|| panic!("missing {name} in {namespace}"))
}

#[tokio::test]
async fn soap_digest_and_addressing_refresh_per_retry_and_keep_query_deduplication() {
    let (url, calls) = upstream(|_, index| {
        if index == 0 {
            return (StatusCode::SERVICE_UNAVAILABLE, "retry").into_response();
        }
        soap_reply_with_header(
            "Read",
            r#"<Trace xmlns="urn:wrong">wrong</Trace><t:Trace xmlns:t="urn:trace">retry &amp; ok</t:Trace>"#,
            "<Value>ok</Value>",
        )
    })
    .await;
    let endpoint = format!("{url}?a=1&b=2");
    let source = SoapSource::new("api", &endpoint)
        .unwrap()
        .soap_header(r#"<h:Context xmlns:h="urn:context" h:tenant='pre {{$tenant}} &amp; "'><![CDATA[<{{$tenant}}>]]><h:Child>{{$tenant}}</h:Child></h:Context>"#)
        .unwrap()
        .username_token("user<&", PASSWORD, PasswordType::Digest)
        .timestamp(Duration::from_secs(75))
        .addressing(true)
        .ignore_namespaces(true)
        .retry(1, Duration::ZERO);
    let schema = schema(AUTH_SDL, source, "admin");
    let tenant = "a<&\"'\r\n\t";
    let session = Session::new("admin").variable("tenant", Value::Text(tenant.into()));
    let result = query(
        &schema,
        "{ read { value trace } alias: read { trace } }",
        session,
    )
    .await;
    assert_eq!(
        result,
        json!({"data":{"read":{"value":"ok","trace":"retry & ok"},"alias":{"trace":"retry & ok"}}})
    );

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    let mut nonces = Vec::new();
    let mut ids = Vec::new();
    for call in &*calls {
        assert!(!call.body.contains(PASSWORD));
        let document = roxmltree::Document::parse(&call.body).unwrap();
        let envelope = document.root_element();
        let header = xml_child(envelope, SOAP11, "Header");
        assert_eq!(
            header.next_sibling_element(),
            Some(xml_child(envelope, SOAP11, "Body"))
        );
        let context = xml_child(header, "urn:context", "Context");
        assert_eq!(
            context.attribute(("urn:context", "tenant")),
            Some(format!("pre {tenant} & \"").as_str())
        );
        assert_eq!(context.text(), Some(format!("<{tenant}>").as_str()));
        assert_eq!(
            xml_child(context, "urn:context", "Child").text(),
            Some(tenant)
        );
        assert_eq!(
            header
                .children()
                .filter(|node| node.has_tag_name((WSSE, "Security")))
                .count(),
            1
        );
        let security = xml_child(header, WSSE, "Security");
        assert_eq!(security.attribute((SOAP11, "mustUnderstand")), Some("1"));
        let token = xml_child(security, WSSE, "UsernameToken");
        let pass = xml_child(token, WSSE, "Password");
        assert!(pass.attribute("Type").unwrap().ends_with("#PasswordDigest"));
        assert_eq!(xml_child(token, WSSE, "Username").text(), Some("user<&"));
        let nonce = xml_child(token, WSSE, "Nonce");
        assert!(
            nonce
                .attribute("EncodingType")
                .unwrap()
                .ends_with("#Base64Binary")
        );
        let nonce = STANDARD.decode(nonce.text().unwrap()).unwrap();
        assert_eq!(nonce.len(), 16);
        let created = xml_child(token, WSU, "Created").text().unwrap();
        let digest =
            Sha1::digest([nonce.as_slice(), created.as_bytes(), PASSWORD.as_bytes()].concat());
        assert_eq!(pass.text().unwrap(), STANDARD.encode(digest));
        let timestamp = xml_child(security, WSU, "Timestamp");
        let expiry = xml_child(timestamp, WSU, "Expires").text().unwrap();
        assert_eq!(xml_child(timestamp, WSU, "Created").text(), Some(created));
        assert!(created.ends_with('Z') && expiry.ends_with('Z'));
        assert_eq!(
            DateTime::parse_from_rfc3339(expiry).unwrap()
                - DateTime::parse_from_rfc3339(created).unwrap(),
            TimeDelta::seconds(75)
        );
        assert_eq!(xml_child(header, WSA, "To").text(), Some(endpoint.as_str()));
        assert_eq!(xml_child(header, WSA, "Action").text(), Some("urn:read"));
        let reply = xml_child(header, WSA, "ReplyTo");
        assert_eq!(
            xml_child(reply, WSA, "Address").text(),
            Some("http://www.w3.org/2005/08/addressing/anonymous")
        );
        let id = xml_child(header, WSA, "MessageID")
            .text()
            .unwrap()
            .strip_prefix("urn:uuid:")
            .unwrap();
        let id = uuid::Uuid::parse_str(id).unwrap();
        assert_eq!(id.get_version_num(), 4);
        nonces.push(nonce);
        ids.push(id);
    }
    assert_ne!(nonces[0], nonces[1]);
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn soap_header_requires_one_well_formed_element_and_session_only_templates() {
    let source = SoapSource::new("api", "https://example.test/soap").unwrap();
    for invalid in [
        "<!DOCTYPE h><h/>",
        "<h/><h/>",
        "<h>",
        "<1h/>",
        "<p:h/>",
        "<h a='1'a2='2'/>",
        "<h a='<'/>",
        "<h a='&bogus;'/>",
        "<h xmlns:p='urn:one' xmlns:q='urn:one' p:a='1' q:a='2'/>",
        "<h{{$session}}/>",
        "<h {{$session}}='x'/>",
        "<h>{{argument}}</h>",
        "<h a='{{$unterminated'/>",
        "<h>&#0;</h>",
    ] {
        assert!(source.clone().soap_header(invalid).is_err(), "{invalid}");
    }
    assert!(
        source
            .soap_header(
                r#" <x:Token xmlns:x="urn:token" attribute="a{b}">{{$session-variable}}</x:Token> "#
            )
            .is_ok()
    );
}

#[tokio::test]
async fn soap_header_missing_or_null_session_values_fail_before_sending() {
    let (url, calls) = upstream(|_, _| unreachable!()).await;
    let source = SoapSource::new("api", &url)
        .unwrap()
        .session_header("x-tenant", "{{$http-tenant}}")
        .unwrap()
        .soap_header("<Header>{{$soap-tenant}}</Header>")
        .unwrap();
    let schema = schema(AUTH_SDL, source, "admin");
    for (http, soap, expected) in [
        (None, None, "missing session variable `http-tenant`"),
        (
            Some(Value::Text("http".into())),
            None,
            "missing session variable `soap-tenant`",
        ),
        (
            Some(Value::Text("http".into())),
            Some(Value::Null),
            "a session header value is null",
        ),
        (
            Some(Value::Text("http".into())),
            Some(Value::Text("\0".into())),
            "the SOAP request contains a character outside XML 1.0",
        ),
    ] {
        let mut session = Session::new("admin");
        if let Some(value) = http {
            session = session.variable("http-tenant", value);
        }
        if let Some(value) = soap {
            session = session.variable("soap-tenant", value);
        }
        let result = query(&schema, "{ read { value } }", session).await;
        assert_eq!(result["errors"][0]["message"], expected);
        assert_eq!(
            result["errors"][0]["extensions"]["code"],
            "validation-failed"
        );
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn soap_addressing_requires_an_action_when_the_adapter_schema_is_built() {
    let sdl = AUTH_SDL.replace(r#"action: "urn:read""#, r#"action: """#);
    let schema = Arc::new(rusuna::Schema::from_sdl(&sdl).unwrap());
    let source = SoapSource::new("api", "https://example.test/soap").unwrap();
    assert!(
        Builder::new(schema.clone(), "admin")
            .soap(source.clone())
            .build()
            .is_ok()
    );
    let error = Builder::new(schema, "admin")
        .soap(source.addressing(true))
        .build()
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("WS-Addressing requires a non-empty @soap action on Query.read")
    );
}

#[test]
fn soap_response_header_rejects_non_soap_placements_and_invalid_fields() {
    for field in [
        "trace: String! @soap_header(name: \"Trace\")",
        "trace: [String] @soap_header(name: \"Trace\")",
        "trace: Int @soap_header(name: \"Trace\")",
        "trace(arg: String): String @soap_header(name: \"Trace\")",
        "trace: String @soap_header(name: \"Trace\") @column(name: \"Trace\")",
        "trace: String @soap_header(name: \"q:Trace\")",
        "trace: String @soap_header(name: \"Trace\", namespace: 42)",
    ] {
        let sdl = AUTH_SDL.replace(
            r#"trace: String @soap_header(name: "Trace", namespace: "urn:trace")"#,
            field,
        );
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{field}");
    }
    for sdl in [
        AUTH_SDL.replace(r#"type Query {"#, r#"type Query { trace: String @soap_header(name: "Trace")"#),
        AUTH_SDL.replace(r#"type Query {"#, r#"type Query { other: Output @rest(source: "r", path: "/")"#),
        AUTH_SDL.replace(r#"type Query {"#, r#"type Query { other: Outer @rest(source: "r", path: "/")"#) + "type Outer { nested: [Output!] }",
        AUTH_SDL.replace(r#"@soap(source: "api", operation: "Read", namespace: "urn:service", action: "urn:read")"#, r#"@rest(source: "r", path: "/")"#),
        AUTH_SDL.replace("read: Output", r#"read(arg: Input): Output"#) + r#"input Input { value: String @soap_header(name: "Trace") }"#,
    ] {
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
}

#[tokio::test]
async fn soap_response_headers_follow_each_page_into_nested_lists() {
    let (url, calls) = upstream(|call, _| {
        if call.body.contains("<m:After>next</m:After>") {
            soap_reply_with_header("Read", r#"<h:Trace xmlns:h="urn:trace">second</h:Trace>"#, "<Row><Item><Value>two</Value></Item><Item><Value>three</Value></Item></Row><Next>next</Next>")
        } else {
            soap_reply_with_header("Read", "<Trace>wrong namespace</Trace>", "<Row><Item><Value>one</Value></Item></Row><Next>next</Next>")
        }
    })
    .await;
    let sdl = AUTH_SDL.replace("read: Output", "read: [Row!]!")
        .replace(r#"action: "urn:read")"#, r#"action: "urn:read", result: ["Row"], paginate: {cursor: {next: ["Next"], element: "After"}})"#)
        + r#"type Row { items: [Output!]! @column(name: "Item") }"#;
    let source = SoapSource::new("api", &url)
        .unwrap()
        .username_token("user", PASSWORD, PasswordType::Digest)
        .timestamp(Duration::from_secs(60))
        .addressing(true);
    let schema = schema(&sdl, source, "admin");
    let result = query(
        &schema,
        "{ read { items { value trace } } }",
        Session::new("admin"),
    )
    .await;
    assert_eq!(
        result,
        json!({"data":{"read":[
            {"items":[{"value":"one","trace":null}]},
            {"items":[{"value":"two","trace":"second"},{"value":"three","trace":"second"}]}
        ]}})
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn soap_must_understand_faults_keep_their_code_and_hide_reflected_passwords() {
    let (url, _) = upstream(|_, index| {
        if index == 0 {
            return xml(StatusCode::INTERNAL_SERVER_ERROR, SOAP12,
                "<s:Fault><s:Code><s:Value>s:MustUnderstand</s:Value></s:Code>\
                 <s:Reason><s:Text xml:lang=\"en\">a secret &lt;&amp;é&gt;</s:Text></s:Reason>\
                 <s:Detail><Message>reflected a secret &lt;&amp;é&gt;</Message></s:Detail></s:Fault>");
        }
        (StatusCode::BAD_REQUEST, format!("HTTP error with {PASSWORD}")).into_response()
    }).await;
    let source = SoapSource::new("api", &url)
        .unwrap()
        .version(SoapVersion::V1_2)
        .username_token("user", PASSWORD, PasswordType::Text)
        .expose_error_body(true);
    assert!(!format!("{source:?}").contains(PASSWORD));
    let schema = schema(AUTH_SDL, source, "admin");
    let fault = query(&schema, "{ read { value } }", Session::new("admin")).await;
    assert_eq!(
        fault["errors"][0]["extensions"],
        json!({
            "code":"soap-fault",
            "fault":{"code":"s:MustUnderstand","string":"[redacted]","detail":{"Message":"reflected [redacted]"}}
        })
    );
    let http = query(&schema, "{ read { value } }", Session::new("admin")).await;
    assert_eq!(
        http["errors"][0]["extensions"],
        json!({
            "code":"soap-source-error",
            "http":{"status":400,"body":"HTTP error with [redacted]"}
        })
    );
}

const ENC11: &str = "http://schemas.xmlsoap.org/soap/encoding/";
const ENC12: &str = "http://www.w3.org/2003/05/soap-encoding";
const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const XOP: &str = "http://www.w3.org/2004/08/xop/include";

#[tokio::test]
async fn rpc_literal_parts_are_unqualified_in_both_versions() {
    for (version, envelope) in [(SoapVersion::V1_1, SOAP11), (SoapVersion::V1_2, SOAP12)] {
        let (url, calls) = upstream(move |_, _| {
            xml(
                StatusCode::OK,
                envelope,
                concat!(
                    r#"<r:ReadResponse xmlns:r="urn:alternate" xmlns:c="urn:child">"#,
                    "<r:count>9</r:count><count>2</count><record><c:name>ok</c:name></record>",
                    "</r:ReadResponse>"
                ),
            )
        })
        .await;
        let sdl = r#"
          type Query {
            read(record: RecordInput!, count: Int!): RecordResponse
              @soap(source: "api", operation: "Read", namespace: "urn:service", style: RPC)
            fixed: RecordResponse @soap(source: "api", operation: "Read", namespace: "urn:service",
                                        response_namespace: "urn:fixed", style: RPC)
          }
          input RecordInput @xml(namespace: "urn:child") { name: String! }
          type Record @xml(namespace: "urn:child") { name: String! }
          type RecordResponse { count: Int!, record: Record! }
        "#;
        let schema = schema(
            sdl,
            SoapSource::new("api", &url).unwrap().version(version),
            "admin",
        );
        let response = query(
            &schema,
            r#"{ read(record: {name: "A"}, count: 1) { count record { name } }
            fixed { count } }"#,
            Session::new("admin"),
        )
        .await;
        assert_eq!(
            response["data"],
            json!({"read": {"count": 2, "record": {"name": "ok"}}, "fixed": null})
        );
        assert_eq!(response["errors"][0]["path"], json!(["fixed"]));
        assert_eq!(
            response["errors"][0]["extensions"]["reason"],
            "unexpected-response"
        );
        let calls = calls.lock().unwrap();
        let call = calls
            .iter()
            .find(|call| call.body.contains("<record>"))
            .unwrap();
        let doc = roxmltree::Document::parse(&call.body).unwrap();
        let wrapper = xml_child(
            xml_child(doc.root_element(), envelope, "Body"),
            "urn:service",
            "Read",
        );
        let record = xml_child(wrapper, "", "record");
        assert_eq!(xml_child(record, "urn:child", "name").text(), Some("A"));
        assert_eq!(xml_child(wrapper, "", "count").text(), Some("1"));
        assert!(wrapper.attribute((envelope, "encodingStyle")).is_none());
    }
}

#[tokio::test]
async fn rpc_encoded_types_references_and_arrays_in_both_versions() {
    for (version, envelope, encoding) in [
        (SoapVersion::V1_1, SOAP11, ENC11),
        (SoapVersion::V1_2, SOAP12, ENC12),
    ] {
        let (url, calls) = upstream(move |_, _| {
            let (id, reference, prefix) = if version == SoapVersion::V1_1 {
                ("id", "href", "#")
            } else {
                ("e:id", "e:ref", "")
            };
            xml(
                StatusCode::OK,
                envelope,
                &format!(
                    r#"
                <w:ReadResponse xmlns:w="urn:response" xmlns:e="{encoding}" xmlns:i="{XSI}">
                  <first {reference}="{prefix}row"/>
                  <second {reference}="{prefix}row"/>
                  <values {reference}="{prefix}array"/>
                  <empty i:type="e:Array"/>
                  <nil i:type="e:Array" i:nil="1"/>
                  <matrix i:type="e:Array"><row i:type="e:Array"><n>7</n></row></matrix>
                </w:ReadResponse>
                <ref xmlns:e="{encoding}" {id}="row"><label {reference}="{prefix}text"/></ref>
                <stash xmlns:e="{encoding}"><data {id}="text">same</data></stash>
                <ref xmlns:e="{encoding}" xmlns:i="{XSI}" {id}="array" i:type="e:Array">
                    <different {reference}="{prefix}number"/><other i:nil="true"/><more>3</more>
                </ref>
                <ref xmlns:e="{encoding}" {id}="number">2</ref>
            "#
                ),
            )
        })
        .await;
        let sdl = r#"
          scalar DateTime
          type Query {
            read(text: ID!, flag: Boolean!, ratio: Float!, time: DateTime!, values: [Int]!,
                 empty: [Int]!, nil: [Int] @xml(nillable: true),
                 item: RecordInput! @xml(type: "{urn:models}Model")): Result
              @soap(source: "api", operation: "Read", namespace: "urn:service",
                    encoded: true, elements: UNQUALIFIED,
                    body: {text: "{{text}}", flag: "{{flag}}", ratio: "{{ratio}}", time: "{{time}}",
                           values: "{{values}}", empty: "{{empty}}", nil: "{{nil}}", item: "{{item}}",
                           literal: 5, enabled: true})
          }
          input RecordInput { amount: String! @xml(type: "{http://www.w3.org/2001/XMLSchema}long") }
          type Record { label: String! }
          type Result { first: Record!, second: Record!, values: [Int], empty: [Int], nil: [Int], matrix: [[Int]] }
        "#;
        let schema = schema(
            sdl,
            SoapSource::new("api", &url).unwrap().version(version),
            "admin",
        );
        let response = query(
            &schema,
            r#"{ read(text: "id", flag: true, ratio: 1.5,
            time: "2026-01-01T00:00:00Z", values: [1, null], empty: [], nil: null,
            item: {amount: "7"}) { first { label } second { label } values empty nil matrix } }"#,
            Session::new("admin"),
        )
        .await;
        assert_eq!(
            response,
            json!({"data": {"read": {"first": {"label": "same"}, "second": {"label": "same"},
            "values": [2, null, 3], "empty": [], "nil": null, "matrix": [[7]]}}})
        );
        let calls = calls.lock().unwrap();
        let doc = roxmltree::Document::parse(&calls[0].body).unwrap();
        let wrapper = xml_child(
            xml_child(doc.root_element(), envelope, "Body"),
            "urn:service",
            "Read",
        );
        assert_eq!(
            wrapper.attribute((envelope, "encodingStyle")),
            Some(encoding)
        );
        for (field, ty) in [
            ("text", "string"),
            ("flag", "boolean"),
            ("ratio", "double"),
            ("time", "dateTime"),
            ("literal", "int"),
            ("enabled", "boolean"),
        ] {
            let node = xml_child(wrapper, "", field);
            assert_eq!(
                qname_value(node, node.attribute((XSI, "type")).unwrap()),
                (XSD, ty)
            );
        }
        let item = xml_child(wrapper, "", "item");
        assert_eq!(
            qname_value(item, item.attribute((XSI, "type")).unwrap()),
            ("urn:models", "Model")
        );
        let amount = xml_child(item, "", "amount");
        assert_eq!(
            qname_value(amount, amount.attribute((XSI, "type")).unwrap()),
            (XSD, "long")
        );
        for (field, length) in [("values", 2), ("empty", 0)] {
            let array = xml_child(wrapper, "", field);
            assert_eq!(
                qname_value(array, array.attribute((XSI, "type")).unwrap()),
                (encoding, "Array")
            );
            assert_eq!(
                array.children().filter(roxmltree::Node::is_element).count(),
                length
            );
            if version == SoapVersion::V1_1 {
                let size = format!("xsd:int[{length}]");
                assert_eq!(
                    array.attribute((encoding, "arrayType")),
                    Some(size.as_str())
                );
            } else {
                let size = length.to_string();
                assert_eq!(
                    array.attribute((encoding, "arraySize")),
                    Some(size.as_str())
                );
                assert_eq!(array.attribute((encoding, "itemType")), Some("xsd:int"));
            }
        }
        let values = xml_child(wrapper, "", "values");
        let nil_item = values
            .children()
            .filter(roxmltree::Node::is_element)
            .nth(1)
            .unwrap();
        assert_eq!(nil_item.attribute((XSI, "nil")), Some("true"));
        assert_eq!(nil_item.attribute((XSI, "type")), Some("xsd:int"));
        assert_eq!(
            xml_child(wrapper, "", "nil").attribute((XSI, "nil")),
            Some("true")
        );
    }
}

fn qname_value<'a>(node: roxmltree::Node<'a, '_>, value: &'a str) -> (&'a str, &'a str) {
    let (prefix, local) = value.split_once(':').unwrap();
    (node.lookup_namespace_uri(Some(prefix)).unwrap(), local)
}

#[tokio::test]
async fn rpc_encoded_rejects_invalid_and_excessive_reference_expansion() {
    let doubling = (0..20)
        .map(|n| {
            format!(
                r##"<ref id="n{n}"><a href="#n{}"/><b href="#n{}"/></ref>"##,
                n + 1,
                n + 1
            )
        })
        .collect::<String>();
    let cases = [
        r##"<ReadResponse><value href="#a"/></ReadResponse><ref id="a"><nested href="#a"/></ref>"##
            .into(),
        r##"<ReadResponse><value href="#missing"/></ReadResponse>"##.into(),
        r##"<ReadResponse><value href="https://example.test/a"/></ReadResponse>"##.into(),
        r##"<ReadResponse><value href="#a"/></ReadResponse><ref id="a"/><ref id="a"/>"##.into(),
        format!(
            r##"<ReadResponse><value href="#n0"/></ReadResponse>{doubling}<ref id="n20">x</ref>"##
        ),
    ];
    let (url, _) = upstream(move |_, i| xml(StatusCode::OK, SOAP11, &cases[i])).await;
    let sdl = r#"
        scalar JSON
        type Query { read: JSON @soap(source: "api", operation: "Read", namespace: "urn:service",
                                     result: ["value"], encoded: true) }
    "#;
    let schema = schema(sdl, SoapSource::new("api", &url).unwrap(), "admin");
    for _ in 0..5 {
        let response = query(&schema, "{ read }", Session::new("admin")).await;
        assert_eq!(
            response["errors"][0]["extensions"]["reason"], "unexpected-response",
            "{response}"
        );
    }
}

#[test]
fn soap_rejects_incompatible_rpc_directives() {
    for options in [
        "style: DOCUMENT, encoded: true",
        "style: OTHER",
        "style: \"RPC\"",
        "encoded: \"true\"",
        "style: RPC, request_bare: true",
        "style: RPC, response_bare: true",
    ] {
        let sdl = format!(
            r#"type Query {{ read: String @soap(source: "api", operation: "Read",
                           namespace: "urn:service", {options}) }}"#
        );
        assert!(rusuna::Schema::from_sdl(&sdl).is_err(), "{sdl}");
    }
}

const MTOM_SDL: &str = r#"
    type Query {
        read: Payload @soap(source: "api", operation: "Read", namespace: "urn:service")
    }
    type Payload { word: String, first: String, second: String }
"#;

fn xop(id: &str) -> String {
    format!(r#"<x:Include xmlns:x="{XOP}" href="cid:{id}"/>"#)
}

fn mtom_body(root: &str, envelope: &str) -> String {
    format!(r#"<s:Envelope xmlns:s="{envelope}"><s:Body>{root}</s:Body></s:Envelope>"#)
}

fn mime_package(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (headers, data) in parts {
        body.extend_from_slice(b"--demo\r\n");
        body.extend_from_slice(headers.as_bytes());
        body.extend_from_slice(b"\r\n\r\n");
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"--demo--\r\n");
    body
}

fn mtom_response(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response {
    (status, [("content-type", content_type)], body).into_response()
}

#[tokio::test]
async fn mtom_resolves_binary_and_base64_parts_with_charset_and_root_selection() {
    const TYPE11: &str = "multipart/related; type=application/xop+xml; boundary=demo";
    const TYPE12: &str = r#"multipart/related; boundary="demo"; type="application/xop+xml"; start="<root@example.test>"; start-info="application/soap+xml""#;
    let (url, _) = upstream(move |_, i| {
        let payload = format!(r#"<ReadResponse xmlns="urn:service"><word>café</word><first>{}</first>{}</ReadResponse>"#,
            xop("data%2Bfile%40example.test"),
            if i == 1 { format!("<second>{}</second>", xop("base64")) } else { String::new() });
        if i == 0 {
            let root = mtom_body(&payload, SOAP11);
            let latin1: Vec<_> = root.chars().map(|c| c as u8).collect();
            return mtom_response(StatusCode::OK, TYPE11, mime_package(&[
                ("Content-Type: application/xop+xml; type=text/xml; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit", &latin1),
                ("Content-ID: <data+file@example.test>\r\nContent-Transfer-Encoding: binary", b"\x00\xff\r\n--demo-other\r\n"),
            ]));
        }
        let text = mtom_body(&payload, SOAP12);
        let utf16: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        mtom_response(StatusCode::OK, TYPE12, mime_package(&[
            ("Content-ID: <data+file@example.test>\r\nContent-Transfer-Encoding: binary", b"\x01\x02"),
            ("Content-Type: application/xop+xml;\r\n type=\"application/soap+xml\"; charset=utf-16le\r\nContent-ID: <root@example.test>\r\nContent-Transfer-Encoding: binary", &utf16),
            ("Content-ID: <base64>\r\nContent-Transfer-Encoding: BASE64", b"YQ\r\n=="),
        ]))
    }).await;
    for (version, first, second) in [
        (
            SoapVersion::V1_1,
            STANDARD.encode(b"\x00\xff\r\n--demo-other\r\n"),
            Json::Null,
        ),
        (SoapVersion::V1_2, "AQI=".into(), json!("YQ==")),
    ] {
        let schema = schema(
            MTOM_SDL,
            SoapSource::new("api", &url).unwrap().version(version),
            "admin",
        );
        assert_eq!(
            query(
                &schema,
                "{ read { word first second } }",
                Session::new("admin")
            )
            .await,
            json!({"data": {"read": {"word": "café", "first": first, "second": second}}})
        );
    }
}

#[tokio::test]
async fn mtom_exposes_fault_details_at_http_error_status() {
    let (url, _) = upstream(move |_, _| {
        let body = mtom_body(&format!("<s:Fault><faultcode>s:Server</faultcode><detail><bytes>{}</bytes></detail></s:Fault>", xop("error")), SOAP11);
        mtom_response(StatusCode::INTERNAL_SERVER_ERROR, "multipart/related; type=application/xop+xml; boundary=demo", mime_package(&[
            ("Content-Type: application/xop+xml; type=\"text/xml\"", body.as_bytes()),
            ("Content-ID: <error>\r\nContent-Transfer-Encoding: binary", b"fault"),
        ]))
    }).await;
    let schema = schema(
        MTOM_SDL,
        SoapSource::new("api", &url)
            .unwrap()
            .expose_error_body(true),
        "admin",
    );
    let response = query(&schema, "{ read { first } }", Session::new("admin")).await;
    assert_eq!(
        response["errors"][0]["extensions"],
        json!({"code": "soap-fault", "fault": {"code": "s:Server", "detail": {"bytes": "ZmF1bHQ="}}})
    );
}

#[tokio::test]
async fn mtom_rejects_malformed_packages_and_bounds_wire_and_expanded_sizes() {
    const MEDIA: &str = "multipart/related; type=application/xop+xml; boundary=demo";
    let (url, _) = upstream(move |_, i| {
        let payload = format!(
            r#"<ReadResponse xmlns="urn:service"><first>{}</first>{}</ReadResponse>"#,
            xop(if i == 0 { "missing" } else { "data" }),
            if i == 7 {
                format!("<second>{}</second>", xop("data"))
            } else {
                String::new()
            }
        );
        let root = mtom_body(&payload, SOAP11);
        let data = vec![0xff; if i >= 6 { 500 } else { 1 }];
        let mut parts: Vec<(&str, &[u8])> = vec![
            (
                "Content-Type: application/xop+xml; type=text/xml",
                root.as_bytes(),
            ),
            (
                if i == 2 {
                    "Content-ID: <data>\r\nContent-Transfer-Encoding: quoted-printable"
                } else {
                    "Content-ID: <data>\r\nContent-Transfer-Encoding: binary"
                },
                &data,
            ),
        ];
        if i == 1 {
            parts.push(parts[1]);
        }
        if i == 5 {
            let size = vec![b'a'; 17 * 1024];
            parts.push(("Content-ID: <extra>\r\nX-Fill: ", b""));
            let body = mime_package(&parts);
            let pos = body
                .windows(8)
                .position(|bytes| bytes == b"X-Fill: ")
                .unwrap()
                + 8;
            let oversized = [&body[..pos], &size, &body[pos..]].concat();
            return mtom_response(StatusCode::OK, MEDIA, oversized);
        }
        let mut body = mime_package(&parts);
        if i == 4 {
            body.truncate(body.len() - "--demo--\r\n".len());
        }
        let media = if i == 3 {
            "multipart/related; type=application/xop+xml"
        } else {
            MEDIA
        };
        mtom_response(StatusCode::OK, media, body)
    })
    .await;
    for (limit, reason) in [
        (32_768, "unexpected-response"),
        (32_768, "unexpected-response"),
        (32_768, "unexpected-response"),
        (32_768, "unexpected-response"),
        (32_768, "unexpected-response"),
        (32_768, "unexpected-response"),
        (600, "too-large"),
        (1100, "too-large"),
    ] {
        let schema = schema(
            MTOM_SDL,
            SoapSource::new("api", &url).unwrap().max_body_bytes(limit),
            "admin",
        );
        let response = query(&schema, "{ read { first second } }", Session::new("admin")).await;
        assert_eq!(
            response["errors"][0]["extensions"]["reason"], reason,
            "{response}"
        );
    }
}

#[tokio::test]
async fn rpc_filter_batch_and_subscription_handle_missing_keys() {
    let (url, calls) = upstream(|call, _| {
        if call.body.contains("<m:Read ") {
            return xml(StatusCode::OK, SOAP11, r#"<r:ReadResponse xmlns:r="urn:service">
                <row><id>1</id></row><row><id>2</id></row><row><id>3</id></row><row><id>2</id></row>
                </r:ReadResponse>"#);
        }
        assert!(call.body.contains("<Key>2</Key><Key>3</Key>") || call.body.contains("<Key>3</Key>"), "{}", call.body);
        xml(StatusCode::OK, SOAP11, r#"<r:LookupResponse xmlns:r="urn:service"><row><id>2</id><name>two</name></row></r:LookupResponse>"#)
    }).await;
    let sdl = r#"
        type Query {
            read: [Row!]! @soap(source: "api", operation: "Read", namespace: "urn:service",
                                style: RPC, elements: UNQUALIFIED, result: ["row"], filter: true, subscribe: true)
        }
        type Row {
            id: Int!
            detail: Detail @soap(source: "api", operation: "Lookup", namespace: "urn:service",
                                 style: RPC, elements: UNQUALIFIED, result: ["row"], body: {Key: "{{id}}"},
                                 batch: {element: "Key", key: "id", max_size: 10})
            required: Detail! @soap(source: "api", operation: "Lookup", namespace: "urn:service",
                                    style: RPC, elements: UNQUALIFIED, result: ["row"], body: {Key: "{{id}}"},
                                    batch: {element: "Key", key: "id", max_size: 10})
        }
        type Detail { id: Int!, name: String! }
    "#;
    let schema = schema(sdl, SoapSource::new("api", &url).unwrap(), "admin");
    let mut stream = schema.execute_stream(
        Request::new(
            r#"subscription {
        read(where: {id: {_gte: 2}}) { id detail { name } }
    }"#,
        )
        .data(Session::new("admin")),
    );
    let data = serde_json::to_value(stream.next().await.unwrap()).unwrap();
    assert_eq!(
        data,
        json!({"data": {"read": [
            {"id": 2, "detail": {"name": "two"}}, {"id": 3, "detail": null}, {"id": 2, "detail": {"name": "two"}}
        ]}})
    );
    drop(stream);
    let response = query(
        &schema,
        "{ read(where: {id: {_eq: 3}}) { required { name } } }",
        Session::new("admin"),
    )
    .await;
    assert_eq!(
        response["errors"][0]["extensions"]["reason"], "unexpected-response",
        "{response}"
    );
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.body.contains("<m:Lookup "))
            .count(),
        2
    );
}

#[tokio::test]
async fn generated_rpc_sdl_runs_literal_and_encoded_operations() {
    let sdl = rusuna_cli::import_wsdl(
        std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../rusuna-cli/tests/fixtures/wsdl/rpc.wsdl"
        )),
        "api",
        &[],
        &[],
        &[],
        None,
        None,
    )
    .unwrap();
    assert!(
        sdl.contains("# Skipped GetUnsupported: unknown XSD type {urn:types}Unknown"),
        "{sdl}"
    );
    let (url, _) = upstream(|call, _| {
        let rpc_reply = |payload| ([("content-type", "text/xml")], payload).into_response();
        let encoded = call.headers["soapaction"] == "\"urn:get-encoded\"";
        let doc = roxmltree::Document::parse(&call.body).unwrap();
        let encoding = "http://schemas.xmlsoap.org/soap/encoding/";
        let xsi = "http://www.w3.org/2001/XMLSchema-instance";
        let operation = if encoded { "GetEncoded" } else { "GetLiteral" };
        let wrapper = doc.descendants().find(|node| node.has_tag_name(("urn:request", operation))).unwrap();
        let parts: Vec<_> = wrapper.children().filter(roxmltree::Node::is_element).collect();
        let record = parts.last().unwrap();
        assert!(record.has_tag_name("record"));
        assert!(record.tag_name().namespace().is_none());
        assert_eq!(record.first_element_child().unwrap().tag_name().namespace(), Some("urn:types"));
        assert_eq!(record.first_element_child().unwrap().text(), Some("sample"));
        if encoded {
            assert_eq!(parts.len(), 2);
            assert_eq!(wrapper.attribute((SOAP11, "encodingStyle")), Some(encoding));
            assert_eq!(parts[0].tag_name().name(), "numbers");
            assert_eq!(parts[0].attribute((encoding, "arrayType")), Some("xsd:long[2]"));
            assert_eq!(parts[0].first_element_child().unwrap().attribute((xsi, "type")), Some("xsd:long"));
            rpc_reply(format!(r##"<s:Envelope xmlns:s="{SOAP11}" xmlns:i="{xsi}" xmlns:e="{encoding}">
                <s:Body><r:GetEncodedResponse xmlns:r="urn:response"><result href="#array"/><ok>1</ok></r:GetEncodedResponse>
                <ref id="array" i:type="e:Array"><n>9223372036854775807</n><p>2</p></ref></s:Body></s:Envelope>"##))
        } else {
            assert_eq!(parts.len(), 1);
            assert!(wrapper.attribute((SOAP11, "encodingStyle")).is_none());
            rpc_reply(format!(r#"<s:Envelope xmlns:s="{SOAP11}"><s:Body><r:GetLiteralResponse xmlns:r="urn:literal-response">
                <record><t:label xmlns:t="urn:types">ok</t:label></record></r:GetLiteralResponse></s:Body></s:Envelope>"#))
        }
    }).await;
    let schema = schema(&sdl, SoapSource::new("api", &url).unwrap(), "admin");
    let data = query(
        &schema,
        r#"{
        get_encoded(numbers: ["9223372036854775807", "2"], record: {label: "sample"}) { result ok }
        get_literal(record: {label: "sample"}) { label }
    }"#,
        Session::new("admin"),
    )
    .await;
    assert_eq!(
        data,
        json!({"data": {"get_encoded": {"result": ["9223372036854775807", "2"], "ok": true},
        "get_literal": {"label": "ok"}}})
    );
}
