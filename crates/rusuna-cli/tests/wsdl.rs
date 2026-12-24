use axum::http::StatusCode;
use axum::response::IntoResponse;
use rusuna_server::graphql::{Builder, SoapSource};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;
use tokio::net::TcpListener;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/wsdl");
const SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";

fn import(path: &Path, options: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rusuna"))
        .args(["schema", "import-wsdl"])
        .arg(path)
        .args(["--source", "test", "--role", "anonymous"])
        .args(options)
        .output()
        .unwrap()
}

fn generate(file: &str, options: &[&str]) -> String {
    let output = import(&Path::new(FIXTURES).join(file), options);
    assert!(
        output.status.success(),
        "{file}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    let sdl = String::from_utf8(output.stdout).unwrap();
    rusuna::Schema::from_sdl(&sdl).unwrap();
    sdl
}

#[test]
fn wsdl_imports_match_committed_sdl() {
    for file in ["country", "calc", "vies", "mixed", "ndfd"] {
        let sdl = generate(&format!("{file}.wsdl"), &[]);
        let expected = Path::new(FIXTURES).join(format!("{file}.graphql"));
        if std::env::var_os("RUSUNA_UPDATE_EXPECTED").is_some() {
            std::fs::write(&expected, &sdl).unwrap();
        }
        assert_eq!(sdl, std::fs::read_to_string(expected).unwrap(), "{file}");
    }
}

#[test]
fn wsdl_port_selection_and_operation_overrides() {
    let mixed = generate("mixed.wsdl", &["--port", "Example12"]);
    assert!(mixed.starts_with("# SOAP 1.2 port Example12: https://example.test/soap12\n"));
    assert!(mixed.contains(r#"action: "urn:check12""#));
    assert!(!mixed.contains("get_other"));
    let missing = import(
        &Path::new(FIXTURES).join("mixed.wsdl"),
        &["--port", "Missing"],
    );
    assert_eq!(missing.status.code(), Some(2));
    assert!(missing.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("Missing"));

    let mixed = generate("mixed.wsdl", &[]);
    let (queries, mutations) = mixed.split_once("type Mutation").unwrap();
    for name in [
        "check_vat",
        "check_vat_2",
        "is_prime",
        "is_prime_2",
        "get_other",
    ] {
        assert!(queries.contains(&format!("  {name}")));
    }
    assert!(mutations.starts_with(" {\n  issue_invoice"));
    let mixed = generate("mixed.wsdl", &["--query", "*", "--mutation", "CheckVat"]);
    let (queries, mutations) = mixed.split_once("type Mutation").unwrap();
    assert!(queries.contains("  issue_invoice"));
    assert!(mutations.starts_with(" {\n  check_vat("));
    let mixed = generate(
        "mixed.wsdl",
        &["--mutation", "*", "--query", "IssueInvoice"],
    );
    let (queries, mutations) = mixed.split_once("type Mutation").unwrap();
    assert!(queries.contains("  issue_invoice"));
    assert!(mutations.starts_with(" {\n  check_vat("));
}

#[test]
fn wsdl_imports_stay_inside_the_import_root() {
    let root = std::env::temp_dir().join(format!("rusuna-wsdl-root-{}", std::process::id()));
    let nested = root.join("service");
    std::fs::create_dir_all(&nested).unwrap();
    let wsdl = "http://schemas.xmlsoap.org/wsdl/";
    std::fs::write(
        nested.join("service.wsdl"),
        format!(r#"<definitions xmlns="{wsdl}"><import location="../shared.wsdl"/></definitions>"#),
    )
    .unwrap();
    std::fs::write(
        root.join("shared.wsdl"),
        format!(r#"<definitions xmlns="{wsdl}"/>"#),
    )
    .unwrap();
    let path = nested.join("service.wsdl");
    let outside = import(&path, &[]);
    assert_eq!(outside.status.code(), Some(2));
    let stderr = String::from_utf8(outside.stderr).unwrap();
    assert!(
        stderr.contains("leaves the import root") && stderr.contains("../shared.wsdl"),
        "{stderr}"
    );
    let inside = import(&path, &["--import-root", root.to_str().unwrap()]);
    let stderr = String::from_utf8(inside.stderr).unwrap();
    assert!(!stderr.contains("import root"), "{stderr}");
    let elsewhere = import(
        &path,
        &[
            "--import-root",
            nested.join("..").join("service").to_str().unwrap(),
        ],
    );
    assert!(
        String::from_utf8(elsewhere.stderr)
            .unwrap()
            .contains("leaves the import root")
    );
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn wsdl_rejects_doctype_depth_and_nonlocal_imports() {
    let temp = std::env::temp_dir().join(format!("rusuna-invalid-wsdl-{}.xml", std::process::id()));
    let wsdl = "http://schemas.xmlsoap.org/wsdl/";
    let xsd = "http://www.w3.org/2001/XMLSchema";
    let root = format!(r#"<definitions xmlns="{wsdl}" xmlns:x="{xsd}">"#);
    let make = |inner: &str| format!("{root}{inner}</definitions>");
    for (document, error, location) in [
        (format!("<!DOCTYPE definitions>{}", make("")), "DOCTYPE", ""),
        (
            make(&format!("{}{}", "<a>".repeat(128), "</a>".repeat(128))),
            "128 levels",
            "",
        ),
        (
            make(r#"<import location="https://example.test/service.wsdl"/>"#),
            "local relative path",
            "https://example.test/service.wsdl",
        ),
        (
            make(
                r#"<types><x:schema><x:import schemaLocation="/example/service.xsd"/></x:schema></types>"#,
            ),
            "local relative path",
            "/example/service.xsd",
        ),
        (
            make(
                r#"<types><x:schema><x:include schemaLocation="file%3A/example/service.xsd"/></x:schema></types>"#,
            ),
            "local relative path",
            "file%3A/example/service.xsd",
        ),
        (
            make(r#"<import location="missing-test.wsdl"/>"#),
            "cannot resolve import",
            "missing-test.wsdl",
        ),
    ] {
        std::fs::write(&temp, document).unwrap();
        let result = import(&temp, &[]);
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(
            stderr.contains(error) && stderr.contains(location),
            "{stderr}"
        );
    }
    std::fs::remove_file(temp).unwrap();
}

#[test]
fn wsdl_rejects_invalid_generated_sdl_before_printing() {
    let result = Command::new(env!("CARGO_BIN_EXE_rusuna"))
        .args(["schema", "import-wsdl"])
        .arg(Path::new(FIXTURES).join("mixed.wsdl"))
        .args(["--source", ""])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("invalid generated SDL"));
}

#[test]
fn wsdl_detects_cyclic_xsd_groups_and_supports_json_output() {
    let temp = std::env::temp_dir().join(format!("rusuna-cyclic-wsdl-{}.xml", std::process::id()));
    let document = r#"<definitions xmlns="http://schemas.xmlsoap.org/wsdl/"
        xmlns:soap="http://schemas.xmlsoap.org/wsdl/soap/"
        xmlns:tns="urn:cyclic"
        xmlns:xs="http://www.w3.org/2001/XMLSchema"
        targetNamespace="urn:cyclic">
      <types>
        <xs:schema targetNamespace="urn:cyclic">
          <xs:group name="SelfLoop">
            <xs:sequence>
              <xs:group ref="tns:SelfLoop"/>
              <xs:group ref="tns:SelfLoop"/>
            </xs:sequence>
          </xs:group>
          <xs:group name="Alpha">
            <xs:sequence>
              <xs:group ref="tns:Beta"/>
            </xs:sequence>
          </xs:group>
          <xs:group name="Beta">
            <xs:sequence>
              <xs:group ref="tns:Alpha"/>
            </xs:sequence>
          </xs:group>
          <xs:element name="GetSelf">
            <xs:complexType>
              <xs:sequence>
                <xs:group ref="tns:SelfLoop"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
          <xs:element name="GetSelfResponse">
            <xs:complexType>
              <xs:sequence>
                <xs:element name="ok" type="xs:string"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
          <xs:element name="GetMutual">
            <xs:complexType>
              <xs:sequence>
                <xs:group ref="tns:Alpha"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
          <xs:element name="GetMutualResponse">
            <xs:complexType>
              <xs:sequence>
                <xs:element name="ok" type="xs:string"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
          <xs:element name="GetHealth">
            <xs:complexType>
              <xs:sequence/>
            </xs:complexType>
          </xs:element>
          <xs:element name="GetHealthResponse">
            <xs:complexType>
              <xs:sequence>
                <xs:element name="status" type="xs:string"/>
              </xs:sequence>
            </xs:complexType>
          </xs:element>
        </xs:schema>
      </types>
      <message name="SelfIn"><part name="parameters" element="tns:GetSelf"/></message>
      <message name="SelfOut"><part name="parameters" element="tns:GetSelfResponse"/></message>
      <message name="MutualIn"><part name="parameters" element="tns:GetMutual"/></message>
      <message name="MutualOut"><part name="parameters" element="tns:GetMutualResponse"/></message>
      <message name="HealthIn"><part name="parameters" element="tns:GetHealth"/></message>
      <message name="HealthOut"><part name="parameters" element="tns:GetHealthResponse"/></message>
      <portType name="CyclicPortType">
        <operation name="GetSelf"><input message="tns:SelfIn"/><output message="tns:SelfOut"/></operation>
        <operation name="GetMutual"><input message="tns:MutualIn"/><output message="tns:MutualOut"/></operation>
        <operation name="GetHealth"><input message="tns:HealthIn"/><output message="tns:HealthOut"/></operation>
      </portType>
      <binding name="CyclicBinding" type="tns:CyclicPortType">
        <soap:binding style="document" transport="http://schemas.xmlsoap.org/soap/http"/>
        <operation name="GetSelf"><soap:operation soapAction=""/><input><soap:body use="literal"/></input><output><soap:body use="literal"/></output></operation>
        <operation name="GetMutual"><soap:operation soapAction=""/><input><soap:body use="literal"/></input><output><soap:body use="literal"/></output></operation>
        <operation name="GetHealth"><soap:operation soapAction=""/><input><soap:body use="literal"/></input><output><soap:body use="literal"/></output></operation>
      </binding>
      <service name="CyclicService">
        <port name="CyclicPort" binding="tns:CyclicBinding">
          <soap:address location="https://example.test/cyclic"/>
        </port>
      </service>
    </definitions>"#;
    std::fs::write(&temp, document).unwrap();
    let result = import(&temp, &[]);
    std::fs::remove_file(&temp).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let sdl = String::from_utf8(result.stdout).unwrap();
    assert!(
        sdl.contains("# Skipped GetSelf: cyclic XSD group reference"),
        "{sdl}"
    );
    assert!(
        sdl.contains("# Skipped GetMutual: cyclic XSD group reference"),
        "{sdl}"
    );
    assert!(sdl.contains("get_health"), "{sdl}");
    rusuna::Schema::from_sdl(&sdl).unwrap();

    let json_output = import(
        &Path::new(FIXTURES).join("country.wsdl"),
        &["--output", "json"],
    );
    assert!(json_output.status.success());
    let parsed: Value = serde_json::from_slice(&json_output.stdout).unwrap();
    assert_eq!(
        parsed["Sdl"].as_str().unwrap(),
        std::fs::read_to_string(Path::new(FIXTURES).join("country.graphql")).unwrap()
    );
}

async fn mock(
    sdl: &str,
    respond: impl Fn(axum::http::HeaderMap, String) -> axum::response::Response + Send + Sync + 'static,
) -> async_graphql::dynamic::Schema {
    let respond = Arc::new(respond);
    let app = axum::Router::new().route(
        "/soap",
        axum::routing::post(move |headers, body| {
            let respond = respond.clone();
            async move { respond(headers, body) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/soap", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Builder::new(
        Arc::new(rusuna::Schema::from_sdl(sdl).unwrap()),
        "anonymous",
    )
    .soap(SoapSource::new("test", &url).unwrap())
    .build()
    .unwrap()
    .schema()
    .finish()
    .unwrap()
}

fn xml(body: impl Into<String>) -> axum::response::Response {
    ([("content-type", "text/xml")], body.into()).into_response()
}

async fn execute(schema: &async_graphql::dynamic::Schema, query: &str) -> Value {
    let request = async_graphql::Request::new(query).data(rusuna::Session::new("anonymous"));
    let response = serde_json::to_value(schema.execute(request).await).unwrap();
    assert_eq!(response["errors"], Value::Null, "{response}");
    response["data"].clone()
}

#[tokio::test]
async fn generated_countryinfo_sdl_runs_wrapped_operations() {
    let sdl = generate("country.wsdl", &["--query", "*"]);
    let schema = mock(&sdl, |headers, body| {
        assert_eq!(headers["soapaction"], "\"\"");
        let namespace = "http://www.oorsprong.org/websamples.countryinfo";
        if body.contains("ListOfContinentsByName") {
            assert_eq!(body, format!(r#"<soap:Envelope xmlns:soap="{SOAP}"><soap:Body><m:ListOfContinentsByName xmlns:m="{namespace}"></m:ListOfContinentsByName></soap:Body></soap:Envelope>"#));
            xml(include_str!("../../rusuna-server/tests/fixtures/countryinfo/continents.xml"))
        } else {
            assert_eq!(body, format!(r#"<soap:Envelope xmlns:soap="{SOAP}"><soap:Body><m:FullCountryInfo xmlns:m="{namespace}"><m:sCountryISOCode>JP</m:sCountryISOCode></m:FullCountryInfo></soap:Body></soap:Envelope>"#));
            xml(include_str!("../../rusuna-server/tests/fixtures/countryinfo/japan.xml"))
        }
    }).await;
    let data = execute(&schema, r#"{
        list_of_continents_by_name { sCode sName }
        full_country_info(sCountryISOCode: "JP") { sName sCurrencyISOCode Languages { sISOCode sName } }
    }"#).await;
    assert_eq!(
        data["list_of_continents_by_name"].as_array().unwrap().len(),
        6
    );
    assert_eq!(
        data["list_of_continents_by_name"][0],
        json!({"sCode": "AF", "sName": "Africa"})
    );
    assert_eq!(
        data["full_country_info"],
        json!({
            "sName": "Japan",
            "sCurrencyISOCode": "JPY",
            "Languages": [{"sISOCode": "jpn", "sName": "Japanese"}]
        })
    );
}

#[tokio::test]
async fn generated_mixed_sdl_runs_cross_namespace_and_bare_operations() {
    let sdl = generate("mixed.wsdl", &[]);
    let schema = mock(&sdl, |headers, body| {
        let wrap = |payload| format!(r#"<s:Envelope xmlns:s="{SOAP}"><s:Body>{payload}</s:Body></s:Envelope>"#);
        match headers["soapaction"].to_str().unwrap() {
            "\"urn:check\"" => {
                let request = concat!(
                    r#"<m:CheckVat xmlns:m="urn:service"><m:payload active="true" xmlns:ns1="urn:one" ns1:global-one="3">"#,
                    "<id>7</id><next active=\"true\"><id>8</id></next></m:payload>",
                    "<payload-raw active=\"true\"><id>9</id></payload-raw><m:flags>true</m:flags>",
                    r#"<m:items><item active="true"><id>10</id></item><item xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:nil="true"/></m:items>"#,
                    "<m:details><m:child><flag>true</flag></m:child></m:details></m:CheckVat>"
                );
                assert_eq!(body, format!(r#"<soap:Envelope xmlns:soap="{SOAP}"><soap:Body>{request}</soap:Body></soap:Envelope>"#));
                xml(wrap(concat!(
                    r#"<p:CheckVatResponse xmlns:p="urn:service" xmlns:a="urn:one" xmlns:b="urn:two">"#,
                    r#"<p:code-result a:global-one="3"><id>7</id><next><id>8</id></next><b:id>seven</b:id><b:grade>ACTIVE</b:grade></p:code-result>"#,
                    "</p:CheckVatResponse>"
                )))
            }
            "\"urn:other\"" => {
                assert!(body.contains(r#"<ns1:Global xmlns:ns1="urn:one" active="true"><id>5</id></ns1:Global>"#), "{body}");
                assert!(body.contains("<m:open><m:custom>value</m:custom></m:open><m:more>extra</m:more>"), "{body}");
                xml(wrap(concat!(
                    r#"<p:GetOtherResponse xmlns:p="urn:service" xmlns:a="urn:one">"#,
                    r#"<display-name a:lang="en">Alpha</display-name><a:Global><id>1</id></a:Global><p:copy><id>2</id></p:copy>"#,
                    r#"<p:mapping><p:status>not ready</p:status></p:mapping><p:root><p:code-result xmlns:b="urn:two"><id>4</id><b:id>four</b:id><b:grade>PAUSED</b:grade></p:code-result></p:root>"#,
                    "<p:items><item><id>3</id></item></p:items><p:raw><custom>R</custom></p:raw><unexpected>yes</unexpected></p:GetOtherResponse>"
                )))
            }
            "\"urn:issue\"" => {
                assert!(body.contains(concat!(
                    r#"<soap:Body xmlns:m="urn:service"><ns1:Invoice xmlns:ns1="urn:two" active="true">"#,
                    r#"<id>17</id><ns2:id xmlns:ns2="urn:two">seventeen</ns2:id><ns3:grade xmlns:ns3="urn:two">ACTIVE</ns3:grade>"#,
                    "</ns1:Invoice><m:extra>9223372036854775807</m:extra></soap:Body>"
                )), "{body}");
                xml(wrap(r#"<b:ticket-id xmlns:b="urn:two">4294967295</b:ticket-id><m:extra xmlns:m="urn:service">9223372036854775807</m:extra>"#))
            }
            "\"\"" => {
                assert_eq!(body, format!(r#"<soap:Envelope xmlns:soap="{SOAP}"><soap:Body xmlns:m="urn:service"></soap:Body></soap:Envelope>"#));
                StatusCode::NO_CONTENT.into_response()
            }
            action => panic!("unexpected SOAP action {action}"),
        }
    }).await;

    let data = execute(&schema, r#"{
        check_vat(payload: {id: 7, next: {id: 8}, global_one: 3}, payload_raw: {id: 9},
            items: [{id: 10}, null], details: {child: {flag: true}}) { id id_2 next { id } global_one grade }
        get_other(Global: {id: 5}, open: {custom: "value"}, any: {more: "extra"}) {
            display_name { value lang } Global { id } copy { id } mapping { status }
            root { code_result { id id_2 } } items { id } raw any
        }
        is_prime
    }"#).await;
    assert_eq!(
        data,
        json!({
            "check_vat": {"id": 7, "id_2": "seven", "next": {"id": 8}, "global_one": 3, "grade": "ACTIVE"},
            "get_other": {
                "display_name": {"value": "Alpha", "lang": "en"},
                "Global": {"id": 1},
                "copy": {"id": 2},
                "mapping": {"status": "not ready"},
                "root": {"code_result": {"id": 4, "id_2": "four"}},
                "items": [{"id": 3}],
                "raw": {"custom": "R"},
                "any": {"unexpected": "yes"}
            },
            "is_prime": null
        })
    );
    let data = execute(&schema, r#"mutation {
        issue_invoice(Invoice: {id: 17, id_2: "seventeen", grade: ACTIVE}, extra: "9223372036854775807") { ticket_id extra }
    }"#).await;
    assert_eq!(
        data["issue_invoice"],
        json!({"ticket_id": "4294967295", "extra": "9223372036854775807"})
    );
}
