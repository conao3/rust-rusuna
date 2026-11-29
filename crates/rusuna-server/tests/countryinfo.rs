use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Router, extract::State};
use rusuna_server::graphql::{Builder, ClientHeaders, RestSource, SoapSource, SoapVersion};
use serde_json::{Value as Json, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;

const SDL: &str = include_str!("../examples/countryinfo.graphql");
const SOAP11: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const SOAP12: &str = "http://www.w3.org/2003/05/soap-envelope";

#[derive(Clone, Debug)]
struct Call {
    method: Method,
    headers: HeaderMap,
    body: String,
}

fn xml(status: StatusCode, body: impl Into<axum::body::Body>) -> Response {
    (status, [("content-type", "text/xml")], body.into()).into_response()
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
                  headers: HeaderMap,
                  body: String| {
                let response = {
                    let mut calls = calls.lock().unwrap();
                    let call = Call {
                        method,
                        headers,
                        body,
                    };
                    let response = respond(&call, calls.len());
                    calls.push(call);
                    response
                };
                async { response }
            },
        )
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/endpoint", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, calls)
}

type Graphql = async_graphql::dynamic::Schema;

fn schema(sdl: &str, sources: impl FnOnce(Builder) -> Builder) -> Graphql {
    sources(Builder::new(
        Arc::new(rusuna::Schema::from_sdl(sdl).unwrap()),
        "anonymous",
    ))
    .build()
    .unwrap()
    .schema()
    .finish()
    .unwrap()
}

async fn query(schema: &Graphql, query: &str) -> Json {
    let mut session = rusuna::Session::new("anonymous");
    session
        .variables
        .insert("sample".into(), rusuna::Value::Text("a<b".into()));
    let mut headers = HeaderMap::new();
    headers.insert("x-caller", "client".parse().unwrap());
    let request = async_graphql::Request::new(query)
        .data(session)
        .data(ClientHeaders(headers));
    serde_json::to_value(schema.execute(request).await).unwrap()
}

#[tokio::test]
async fn countryinfo_projects_recorded_responses_through_both_soap_versions() {
    for (version, content_type, envelope) in [
        (SoapVersion::V1_1, "text/xml; charset=utf-8", SOAP11),
        (
            SoapVersion::V1_2,
            "application/soap+xml; charset=utf-8",
            SOAP12,
        ),
    ] {
        let (url, calls) = upstream(move |call, _| {
            assert_eq!(call.method, Method::POST);
            assert_eq!(call.headers["content-type"], content_type);
            if version == SoapVersion::V1_1 {
                assert_eq!(call.headers["soapaction"], "\"\"");
            } else {
                assert!(!call.headers.contains_key("soapaction"));
            }
            assert!(call.body.contains(envelope));
            let fixture = if call.body.contains("FullCountryInfo") {
                if call.body.contains(">JP<") {
                    include_str!("fixtures/countryinfo/japan.xml")
                } else {
                    assert!(call.body.contains(">ZZ<"));
                    include_str!("fixtures/countryinfo/unknown.xml")
                }
            } else if call.body.contains("CurrencyName") {
                assert!(
                    call.body
                        .contains("<m:sCurrencyISOCode>JPY</m:sCurrencyISOCode>")
                );
                include_str!("fixtures/countryinfo/yen.xml")
            } else {
                assert!(call.body.contains("ListOfContinentsByName"));
                include_str!("fixtures/countryinfo/continents.xml")
            };
            xml(StatusCode::OK, fixture.replace(SOAP11, envelope))
        })
        .await;
        let schema = schema(SDL, |builder| {
            builder.soap(
                SoapSource::new("countryinfo", &url)
                    .unwrap()
                    .version(version),
            )
        });
        let data = query(
            &schema,
            r#"{
            continents { code name }
            japan: country(code: "JP") { code name languages { code name } currency { name } }
            alias: country(code: "JP") { name again: currency { name } }
            unknown: country(code: "ZZ") { code }
        }"#,
        )
        .await;
        assert_eq!(data["errors"], Json::Null, "{data}");
        assert_eq!(data["data"]["continents"].as_array().unwrap().len(), 6);
        assert_eq!(
            data["data"]["continents"][0],
            json!({"code": "AF", "name": "Africa"})
        );
        assert_eq!(
            data["data"]["japan"],
            json!({
                "code": "JP", "name": "Japan", "languages": [{"code": "jpn", "name": "Japanese"}],
                "currency": {"name": "Yen"}
            })
        );
        assert_eq!(
            data["data"]["alias"],
            json!({"name": "Japan", "again": {"name": "Yen"}})
        );
        assert_eq!(data["data"]["unknown"], Json::Null);
        assert_eq!(calls.lock().unwrap().len(), 4);
        assert_eq!(
            query(&schema, r#"{ country(code: "JP") { name } }"#).await["data"]["country"]["name"],
            "Japan"
        );
        assert_eq!(calls.lock().unwrap().len(), 5);
    }
}

#[tokio::test]
async fn soap_retries_the_same_post_and_deduplicates_by_source_and_body() {
    let (url, calls) = upstream(|call, count| {
        if call.method == Method::GET {
            return ([("content-type", "application/json")], "\"rest\"").into_response();
        }
        if count == 0 {
            return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "0")], "retry").into_response();
        }
        xml(
            StatusCode::OK,
            format!(r#"<s:Envelope xmlns:s="{SOAP11}"><s:Body><m:SearchResponse xmlns:m="urn:search"><Result>ok</Result><Other>second</Other></m:SearchResponse></s:Body></s:Envelope>"#),
        )
    }).await;
    let schema = schema(
        r#"
        type Query {
            first(z: String!, a: String!): String @soap(source: "shared", namespace: "urn:search", operation: "Search", action: "urn:find", elements: UNQUALIFIED, body: {z: "before {{z}}", a: "{{a}}", session: "{{$sample}}"}, result: ["Result"], roles: ["anonymous"])
            another(z: String!, a: String!): String @soap(source: "shared", namespace: "urn:search", operation: "Search", action: "urn:find", elements: UNQUALIFIED, body: {z: "before {{z}}", a: "{{a}}", session: "{{$sample}}"}, result: ["Other"], roles: ["anonymous"])
            second(z: String!, a: String!): String @soap(source: "second", namespace: "urn:search", operation: "Search", action: "urn:find", elements: UNQUALIFIED, body: {z: "before {{z}}", a: "{{a}}", session: "{{$sample}}"}, result: ["Result"], roles: ["anonymous"])
            implicit(z: String!, a: String!): String @soap(source: "shared", namespace: "urn:search", operation: "Search", action: "urn:find", elements: UNQUALIFIED, result: ["Result"], roles: ["anonymous"])
            rest: String @rest(source: "shared", path: "/rest", roles: ["anonymous"])
        }
    "#,
        |builder| {
            let source = |name| {
                SoapSource::new(name, &url)
                    .unwrap()
                    .version(SoapVersion::V1_2)
                    .retry(1, Duration::ZERO)
                    .session_header("x-session", "{{$sample}}")
                    .unwrap()
                    .forward_header("x-caller")
                    .unwrap()
            };
            builder
                .soap(source("shared"))
                .soap(source("second"))
                .rest(RestSource::new("shared", &url).unwrap())
        },
    );
    let response = query(
        &schema,
        r#"{ first(z: "<tag>&\"'", a: "a") another(z: "<tag>&\"'", a: "a") }"#,
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"first": "ok", "another": "second"}})
    );
    {
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].body, calls[1].body);
        assert!(calls[0].body.contains(
            "<z>before &lt;tag&gt;&amp;&quot;&apos;</z><a>a</a><session>a&lt;b</session>"
        ));
        assert_eq!(
            calls[0].headers["content-type"],
            "application/soap+xml; charset=utf-8; action=\"urn:find\""
        );
        assert_eq!(calls[0].headers["x-session"], "a<b");
        assert_eq!(calls[0].headers["x-caller"], "client");
    }
    let response = query(
        &schema,
        r#"{
        first(z: "z", a: "a")
        again: first(z: "z", a: "b")
        second(z: "z", a: "a")
        implicit(z: "z", a: "a")
        rest
    }"#,
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"first": "ok", "again": "ok", "second": "ok", "implicit": "ok", "rest": "rest"}})
    );
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 7);
    assert!(
        calls
            .iter()
            .any(|call| call.body.contains("<z>z</z><a>a</a>"))
    );
}

#[tokio::test]
async fn soap_faults_override_http_status_and_hide_details_by_default() {
    for (status, fixture, code, subcode, reason, detail) in [
        (
            StatusCode::OK,
            include_str!("fixtures/countryinfo/vies-fault.xml"),
            "env:Server",
            None,
            "INVALID_INPUT",
            Json::Null,
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            include_str!("fixtures/countryinfo/calculator-fault.xml"),
            "soap:Server",
            None,
            "System.Web.Services.Protocols.SoapException: Server was unable to process request.",
            json!(""),
        ),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            include_str!("fixtures/countryinfo/fault-12.xml"),
            "s:Receiver",
            Some("m:Missing"),
            "Failed to read /srv/service/data",
            json!({"path": "/srv/service/data"}),
        ),
    ] {
        let (url, calls) = upstream(move |_, _| xml(status, fixture)).await;
        let sdl = r#"
          type Query {
            fault: String @soap(source: "redacted", operation: "Check", namespace: "urn:service", roles: ["anonymous"])
            exposed: String @soap(source: "exposed", operation: "Check", namespace: "urn:service", roles: ["anonymous"])
            absent: String @soap(source: "redacted", operation: "Check", namespace: "urn:service", null_fault: ["Server", "Missing"], roles: ["anonymous"])
          }
        "#;
        let schema = schema(sdl, |builder| {
            builder
                .soap(
                    SoapSource::new("redacted", &url)
                        .unwrap()
                        .retry(3, Duration::ZERO),
                )
                .soap(
                    SoapSource::new("exposed", &url)
                        .unwrap()
                        .expose_error_body(true),
                )
        });
        let result = query(&schema, "{ fault exposed absent }").await;
        assert_eq!(
            result["data"],
            json!({"fault": null, "exposed": null, "absent": null})
        );
        let errors = result["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 2, "{result}");
        for error in errors {
            let extensions = &error["extensions"];
            assert_eq!(extensions["code"], "soap-fault");
            let fault = &extensions["fault"];
            assert_eq!(fault["code"], code);
            assert_eq!(fault["subcode"], json!(subcode));
            if error["path"] == json!(["exposed"]) {
                assert_eq!(fault["detail"], detail);
                assert_eq!(fault["string"], reason);
            } else {
                assert_eq!(error["path"], json!(["fault"]));
                assert!(fault.get("detail").is_none());
                assert!(fault.get("string").is_none());
            }
        }
        assert_eq!(calls.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn soap_rejects_doctype_excess_depth_html_and_illegal_request_characters() {
    let (url, calls) = upstream(|call, _| {
        let valid = |response| format!(r#"<s:Envelope xmlns:s="{SOAP11}"><s:Body><m:CheckResponse xmlns:m="urn:service">{response}</m:CheckResponse></s:Body></s:Envelope>"#);
        if call.body.contains(">html<") {
            return (StatusCode::INTERNAL_SERVER_ERROR, [("content-type", "text/html")], "<html>private</html>").into_response();
        }
        if call.body.contains(">missing<") {
            return xml(StatusCode::OK, "<html/>");
        }
        let text = if call.body.contains(">dtd<") {
            format!("<!DOCTYPE Envelope>{}", valid("text".into()))
        } else if call.body.contains(">deep<") {
            valid(format!("{}{}", "<a>".repeat(126), "</a>".repeat(126)))
        } else {
            valid(format!("{}{}", "<a>".repeat(125), "</a>".repeat(125)))
        };
        xml(StatusCode::OK, text)
    }).await;
    let schema = schema(
        r#"
        type Query {
            check(value: String!): JSON @soap(source: "soap", namespace: "urn:service", operation: "Check", roles: ["anonymous"])
        }
        scalar JSON
    "#,
        |builder| builder.soap(SoapSource::new("soap", &url).unwrap()),
    );
    let response = query(
        &schema,
        r#"{
        dtd: check(value: "dtd")
        deep: check(value: "deep")
        edge: check(value: "edge")
        html: check(value: "html")
        missing: check(value: "missing")
        invalid: check(value: "\u0000")
    }"#,
    )
    .await;
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 5, "{response}");
    for error in errors {
        let extension = &error["extensions"];
        match error["path"][0].as_str().unwrap() {
            "dtd" | "deep" | "missing" => {
                assert_eq!(extension["code"], "soap-source-error");
                assert_eq!(extension["reason"], "unexpected-response");
            }
            "html" => {
                assert_eq!(extension["code"], "soap-source-error");
                assert_eq!(extension["http"], json!({"status": 500}));
            }
            "invalid" => assert_eq!(extension["code"], "validation-failed"),
            path => panic!("{path}: {error}"),
        }
    }
    assert_eq!(calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn soap_matches_namespace_uris_and_projects_lists_typed_values_and_json() {
    let (url, _) = upstream(|_, _| xml(StatusCode::OK, format!(r#"
        <s:Envelope xmlns:s="{SOAP11}"><s:Body>
          <r:Data xmlns:r="urn:service" xmlns:a="urn:one" xmlns:b="urn:two" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
            <r:Number>wrong namespace</r:Number><a:Number> 42 </a:Number><b:Number> 1.25 </b:Number>
            <a:truth>true</a:truth><a:truth> 0 </a:truth>
            <a:date> 2026-11-29T01:02:03Z </a:date>
            <a:id> 001 </a:id><a:label> x &amp; <![CDATA[y]]>&#33; </a:label><a:state>ON</a:state>
            <a:nothing xsi:nil="true">hidden</a:nothing><a:empty> </a:empty>
            <a:bad>NaN</a:bad><a:wrong>2026-11-29</a:wrong>
            <a:raw unit="y"><item>1</item><other>2</other><item>3</item></a:raw>
            <b:people><b:person><b:label>One</b:label></b:person></b:people>
          </r:Data>
        </s:Body></s:Envelope>"#))).await;
    let sdl = r#"
        type Query {
          values: Values @soap(source: "soap", namespace: "urn:service", operation: "Read", response: "Data", roles: ["anonymous"])
          loose: Values @soap(source: "loose", namespace: "urn:unrelated", operation: "Read", response: "Data", roles: ["anonymous"])
        }
        type Values @xml(namespace: "urn:one") {
          integer: Int! @column(name: "Number")
          decimal: Float! @column(name: "Number") @xml(namespace: "urn:two")
          truth: [Boolean!]!
          date: DateTime!
          id: ID!
          label: String!
          state: State!
          nothing: String
          absent: String
          empty: Int
          missingList: [Int!]!
          bad: Float
          wrong: DateTime
          lookup: String @soap(source: "soap", namespace: "urn:service", operation: "Lookup", body: {q: "{{bad}}"}, roles: ["anonymous"])
          raw: JSON!
          people: [Person!]!
        }
        type Person @xml(namespace: "urn:two", item: "person") { label: String! }
        enum State { ON OFF }
        scalar JSON
    "#;
    let schema = schema(sdl, |builder| {
        builder.soap(SoapSource::new("soap", &url).unwrap()).soap(
            SoapSource::new("loose", &url)
                .unwrap()
                .ignore_namespaces(true),
        )
    });
    let response = query(&schema, r#"{
        values {integer decimal truth date id label state nothing absent empty missingList bad wrong lookup raw people {label}}
        loose {label}
    }"#).await;
    assert_eq!(
        response["data"]["values"],
        json!({
            "integer": 42, "decimal": 1.25, "truth": [true, false], "date": "2026-11-29T01:02:03Z",
            "id": " 001 ", "label": " x & y! ", "state": "ON", "nothing": null, "absent": null,
            "empty": null, "missingList": [], "bad": null, "wrong": null, "lookup": null,
            "raw": {"@unit":"y", "item":["1","3"], "other":"2"},
            "people": [{"label":"One"}],
        })
    );
    assert_eq!(response["data"]["loose"], json!({"label": " x & y! "}));
    let errors = response["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 3, "{response}");
    for error in errors {
        assert!(matches!(
            error["path"][1].as_str(),
            Some("bad" | "wrong" | "lookup")
        ));
        assert_eq!(
            error["extensions"],
            json!({"code": "soap-source-error", "reason": "unexpected-response"})
        );
    }
    let expanded = rusuna::Schema::from_sdl(sdl)
        .unwrap()
        .expanded_sdl("anonymous")
        .unwrap();
    assert!(expanded.contains(r#"type Person @xml(namespace: "urn:two", item: "person")"#));
    assert!(expanded.contains(r#"@column(name: "Number") @xml(namespace: "urn:two")"#));
    assert!(expanded.contains(r#"@soap(source: "soap""#));
}

#[tokio::test]
async fn soap_decodes_charset_from_the_declaration_or_content_type() {
    let (url, _) = upstream(|call, _| {
        let text = |label, value| format!(r#"<?xml version="1.0" encoding="{label}"?><s:Envelope xmlns:s="{SOAP11}"><s:Body><m:ReadResponse xmlns:m="urn:service">{value}</m:ReadResponse></s:Body></s:Envelope>"#);
        if call.body.contains(">utf16<") {
            let value: Vec<_> = text("utf-16", "日本")
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            return ([( "content-type", "text/xml; charset=utf-16")], value).into_response();
        }
        if call.body.contains(">latin1<") {
            let value = text("ISO-8859-1", "Café").chars().map(|c| c as u8).collect::<Vec<_>>();
            return ([( "content-type", "text/xml")], value).into_response();
        }
        let value = text("windows-1252", "Price \u{80}").chars().map(|c| c as u8).collect::<Vec<_>>();
        ([( "content-type", "text/xml; Charset=\"windows-1252\"")], value).into_response()
    }).await;
    let schema = schema(
        r#"
        type Query {
            read(encoding: String!): String @soap(source: "soap", namespace: "urn:service", operation: "Read", roles: ["anonymous"])
        }
    "#,
        |builder| builder.soap(SoapSource::new("soap", &url).unwrap()),
    );
    let response = query(&schema, r#"{
        utf16: read(encoding: "utf16") latin1: read(encoding: "latin1") windows: read(encoding: "windows")
    }"#).await;
    assert_eq!(
        response,
        json!({"data": {"utf16": "日本", "latin1": "Café", "windows": "Price €"}})
    );
}

#[test]
fn soap_sdl_validates_directives_and_compile_reports_a_soap_field() {
    let schema = rusuna::Schema::from_sdl(SDL).unwrap();
    let error = schema
        .compile(
            "{ ...Country } fragment Country on Query { japan: country(code: \"JP\") { name } }",
            &json!({}),
            None,
            &rusuna::Session::new("anonymous"),
        )
        .unwrap_err();
    assert!(matches!(error, rusuna::Error::SoapField { field } if field == "country"));
    assert!(!schema.expanded_sdl("guest").unwrap().contains("@soap"));
    let builder = Builder::new(Arc::new(schema), "anonymous")
        .rest(RestSource::new("countryinfo", "http://localhost").unwrap());
    assert!(
        matches!(builder.build(), Err(rusuna_server::graphql::Error::Soap { name, .. }) if name == "countryinfo")
    );
    for sdl in [
        r#"type Query { x: String! @soap(source:"s", operation:"X", namespace:"urn:x", null_fault:["Missing"]) }"#,
        r#"type Query { x: String! @soap(source:"s", operation:"X", namespace:"urn:x", null_when:{path:[], equals:""}) }"#,
        r#"type Query { x: String @soap(source:"s", operation:"p:X", namespace:"urn:x") }"#,
        r#"type Query { x(arg: String): String @soap(source:"s", operation:"X", namespace:"urn:x", body:{a:"{{unknown}}"}) }"#,
        r#"type Query { x: String @soap(source:"s", operation:"X", namespace:"urn:x") @xml(item:"item") }"#,
    ] {
        assert!(rusuna::Schema::from_sdl(sdl).is_err(), "{sdl}");
    }
}

#[tokio::test]
async fn soap_password_text_timestamp_and_response_header_work_in_both_versions() {
    for (version, envelope, must_understand) in [
        (SoapVersion::V1_1, SOAP11, "1"),
        (SoapVersion::V1_2, SOAP12, "true"),
    ] {
        let (url, calls) = upstream(move |call, _| {
            assert!(call.body.contains(&format!(r#"soap:mustUnderstand="{must_understand}""#)));
            assert!(call.body.contains("<wsse:Username>user&lt;</wsse:Username>"));
            assert!(call.body.contains("#PasswordText\">pass&lt;&amp;</wsse:Password>"));
            assert!(call.body.contains("<wsu:Timestamp><wsu:Created>"));
            assert!(call.body.contains("</wsu:Expires></wsu:Timestamp>"));
            assert!(call.body.contains("<t:Context xmlns:t=\"urn:context\">a&lt;b</t:Context>"));
            assert!(!call.body.contains("<wsse:Nonce"));
            xml(StatusCode::OK, format!(
                "<s:Envelope xmlns:s=\"{envelope}\"><s:Header><Trace xmlns=\"urn:trace\">ok &amp; done</Trace></s:Header>\
                 <s:Body><ReadResponse xmlns=\"urn:service\"/></s:Body></s:Envelope>"
            ))
        }).await;
        let schema = schema(
            r#"
            type Query {
              read: Metadata @soap(source: "api", operation: "Read", namespace: "urn:service", roles: ["anonymous"])
            }
            type Metadata {
              trace: String @soap_header(name: "Trace", namespace: "urn:trace")
              missing: String @soap_header(name: "Missing")
            }
            "#,
            |builder| {
                builder.soap(
                    SoapSource::new("api", &url)
                        .unwrap()
                        .version(version)
                        .soap_header(r#"<t:Context xmlns:t="urn:context">{{$sample}}</t:Context>"#)
                        .unwrap()
                        .username_token(
                            "user<",
                            "pass<&",
                            rusuna_server::graphql::PasswordType::Text,
                        )
                        .timestamp(Duration::from_secs(60)),
                )
            },
        );
        assert_eq!(
            query(&schema, "{ read { trace missing } }").await,
            json!({"data": {"read": {"trace": "ok & done", "missing": null}}})
        );
        assert_eq!(calls.lock().unwrap().len(), 1);
    }
}
