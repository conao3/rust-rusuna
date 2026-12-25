mod support;

use async_graphql::dynamic::Schema;
use axum::Router;
use axum::extract::Path;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use rusuna_server::graphql::{Builder, Options, RemoteSchema, RestSource, role_schemas};
use rusuna_server::postgres::Subscriptions;
use rusuna_server::routes::{Endpoint, RestMethod, WsOptions, graphql_and_ws, rest};
use serde_json::{Value as Json, json};
use sqlx::PgPool;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use support::{database, post, session};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const WAIT: Duration = Duration::from_secs(20);

const SDL: &str = r#"
    type Query {
      items: [item!]! @list
      other: [item!]! @list
      slow: [pause!]! @list
    }
    type pause @native_query(sql: "SELECT 1 AS id FROM pg_sleep({{seconds}})", arguments: {seconds: "Float!"}) @permission(role: "user", columns: ["id"], where: {}) { id: Int! }
    type item @table(name: "item") @primary_key(columns: ["id"])
      @permission(role: "user", columns: ["id", "size"], where: {})
      @insert_permission(role: "user", columns: ["id", "size"], check: {}) {
      id: Int!
      size: Int
      label: String @rest(source: "labels", path: "/label/{{id}}", roles: ["user"])
    }
"#;

async fn listen(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    address
}

async fn items(name: &str) -> PgPool {
    let pool = database(name, &[]).await;
    sqlx::raw_sql(
        "CREATE TABLE item (id int PRIMARY KEY, size int CHECK (size < 100));
         INSERT INTO item SELECT n, n FROM generate_series(1, 5) n",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

struct Labels {
    source: RestSource,
    requests: Arc<AtomicUsize>,
    committed: Arc<AtomicBool>,
}

async fn labels(pool: &PgPool) -> Labels {
    let requests = Arc::new(AtomicUsize::new(0));
    let committed = Arc::new(AtomicBool::new(false));
    let address = listen(Router::new().route(
        "/label/{id}",
        get({
            let (pool, requests, committed) = (pool.clone(), requests.clone(), committed.clone());
            move |Path(id): Path<i32>| async move {
                requests.fetch_add(1, Ordering::SeqCst);
                let found: bool =
                    sqlx::query_scalar("SELECT EXISTS (SELECT FROM item WHERE id = $1)")
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                committed.store(found, Ordering::SeqCst);
                axum::Json(format!("label {id}"))
            }
        }),
    ))
    .await;
    Labels {
        source: RestSource::new("labels", &format!("http://{address}")).unwrap(),
        requests,
        committed,
    }
}

fn build(pool: &PgPool, source: &RestSource, options: &Options, roles: &[&str]) -> Vec<Schema> {
    let schema = Arc::new(rusuna::Schema::from_sdl(SDL).unwrap());
    let mut schemas = role_schemas(&schema, roles.iter().copied(), |builder: Builder| {
        Ok(builder
            .rest(source.clone())
            .options(options.clone())
            .build()?
            .schema()
            .data(pool.clone())
            .data(Subscriptions::new(pool.clone(), Default::default())))
    })
    .unwrap();
    roles
        .iter()
        .map(|role| schemas.remove(*role).unwrap())
        .collect()
}

async fn run(schema: &Schema, role: &str, query: &str) -> Json {
    let request = async_graphql::Request::new(query).data(rusuna::Session::new(role));
    serde_json::to_value(schema.execute(request).await).unwrap()
}

fn code(response: &Json) -> &Json {
    &response["errors"][0]["extensions"]["code"]
}

async fn count(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM item")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn database_error_details_reach_only_admin_or_roles_that_opt_in() {
    let pool = items("http_options_errors").await;
    let labels = labels(&pool).await;
    let query = "mutation { insert_item(objects: [{id: 1}]) { affected_rows } }";
    let hidden = build(
        &pool,
        &labels.source,
        &Options::default(),
        &["user", "admin"],
    );
    let response = run(&hidden[0], "user", query).await;
    assert_eq!(
        response["errors"][0]["message"],
        "the request violates a database constraint"
    );
    assert_eq!(
        response["errors"][0]["extensions"],
        json!({"code": "constraint-violation"})
    );
    assert!(!response.to_string().contains("item_pkey"), "{response}");
    let mut options = Options::default();
    options.expose_internal_errors = true;
    let exposed = build(&pool, &labels.source, &options, &["user"]);
    for (schema, role) in [(&hidden[1], "admin"), (&exposed[0], "user")] {
        let response = run(schema, role, query).await;
        let extensions = &response["errors"][0]["extensions"];
        assert_eq!(extensions["code"], "constraint-violation", "{response}");
        assert_eq!(extensions["internal"]["sqlstate"], "23505");
        assert!(
            extensions["internal"]["message"]
                .as_str()
                .unwrap()
                .contains("item_pkey"),
            "{response}"
        );
    }
}

#[tokio::test]
async fn remote_error_details_reach_only_roles_that_opt_in() {
    let pool = items("http_options_remote").await;
    let labels = labels(&pool).await;
    let answers = listen(Router::new().route(
        "/graphql",
        axum::routing::post(async || {
            axum::Json(json!({
                "data": null,
                "errors": [{
                    "message": "failed",
                    "path": ["ping"],
                    "extensions": {"stack": "secret-host:5432"},
                }],
            }))
        }),
    ))
    .await;
    let schema = Arc::new(rusuna::Schema::from_sdl(SDL).unwrap());
    let remote = RemoteSchema::new("remote", &format!("http://{answers}/graphql"))
        .unwrap()
        .sdl("type Query { ping: String }")
        .roles(["user"]);
    for expose in [false, true] {
        let mut options = Options::default();
        options.expose_internal_errors = expose;
        let schemas = role_schemas(&schema, ["user"], |builder| {
            Ok(builder
                .rest(labels.source.clone())
                .remote(remote.clone())
                .options(options.clone())
                .build()?
                .schema()
                .data(pool.clone()))
        })
        .unwrap();
        let response = run(&schemas["user"], "user", "{ ping }").await;
        let extensions = &response["errors"][0]["extensions"];
        assert_eq!(
            extensions["remote_errors"],
            json!([{"message": "failed", "path": ["ping"]}])
        );
        assert_eq!(response.to_string().contains("secret-host"), expose);
    }
}

#[tokio::test]
async fn remote_fields_receive_explicit_nulls_and_not_omitted_variables() {
    let documents = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = documents.clone();
    let address = listen(Router::new().route(
        "/graphql",
        axum::routing::post(async move |axum::Json(body): axum::Json<Json>| {
            recorded.lock().unwrap().push(body);
            axum::Json(json!({"data": {"greet": {"word": "hi"}}}))
        }),
    ))
    .await;
    let pool = items("http_options_nulls").await;
    let labels = labels(&pool).await;
    let schema = Arc::new(rusuna::Schema::from_sdl(SDL).unwrap());
    let remote = RemoteSchema::new("remote", &format!("http://{address}/graphql"))
        .unwrap()
        .sdl("type Query { greet(name: String = \"world\"): Greeting } type Greeting { word(size: Int = 1): String }");
    let schemas = role_schemas(&schema, ["admin"], |builder| {
        Ok(builder
            .rest(labels.source.clone())
            .remote(remote.clone())
            .build()?
            .schema()
            .data(pool.clone()))
    })
    .unwrap();
    for (query, sent) in [
        (
            "{ greet(name: null) { word(size: null) } }",
            vec![Json::Null, Json::Null],
        ),
        (
            "query($name: String) { greet(name: $name) { word(size: 2) } }",
            vec![json!(2)],
        ),
        ("{ greet { word } }", vec![]),
    ] {
        let response = run(&schemas["admin"], "admin", query).await;
        assert_eq!(
            response,
            json!({"data": {"greet": {"word": "hi"}}}),
            "{query}"
        );
        let body = documents.lock().unwrap().pop().unwrap();
        let values: Vec<_> = body["variables"]
            .as_object()
            .map(|variables| variables.values().cloned().collect())
            .unwrap_or_default();
        assert_eq!(values, sent, "{body}");
    }
    for name in ["Host", "content-length", "transfer-encoding", "connection"] {
        assert!(
            RemoteSchema::new("remote", "http://localhost/graphql")
                .unwrap()
                .forward_header(name)
                .is_err(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn options_bound_root_fields_statements_and_introspection() {
    let pool = items("http_options_limits").await;
    let labels = labels(&pool).await;
    let mut options = Options::default();
    options.max_root_fields = Some(2);
    options.statement_timeout = Some(Duration::from_millis(50));
    options.disable_introspection = true;
    let schema = build(&pool, &labels.source, &options, &["user"]).remove(0);
    let two = "{ items(order_by: [{id: asc}], limit: 1) { id } ...rest } fragment rest on Query { other(limit: 0) { id } }";
    assert_eq!(
        run(&schema, "user", two).await,
        json!({"data": {"items": [{"id": 1}], "other": []}})
    );
    let three = two.replace("other(", "third: items(limit: 0) { id } other(");
    let response = run(&schema, "user", &three).await;
    assert_eq!(code(&response), "validation-failed", "{response}");
    let response = run(&schema, "user", "{ slow(seconds: 5) { id } }").await;
    assert_eq!(code(&response), "unexpected", "{response}");
    assert!(response.to_string().len() < 400, "{response}");
    let quick = run(&schema, "user", "{ slow(seconds: 0) { id } }").await;
    assert_eq!(quick, json!({"data": {"slow": [{"id": 1}]}}));
    let response = run(&schema, "user", "{ __schema { types { name } } }").await;
    assert!(!response.to_string().contains("item"), "{response}");
    let _ = rest::<(), _, _>(
        [("user".to_string(), schema)].into(),
        vec![Endpoint::new(
            "items",
            "/items",
            [RestMethod::Get],
            "{ items { id } }",
        )],
        |parts: &axum::http::request::Parts| {
            let session = session(parts);
            async move { Ok(session) }
        },
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_query_snapshot_reads_all_root_fields_from_one_read_only_transaction() {
    let pool = database("http_options_snapshot", &[]).await;
    let sdl = r#"
        type Query {
          first: [state!]! @list
          second: [state!]! @list
        }
        type state @native_query(sql: "SELECT pg_current_snapshot()::text AS snapshot, pg_backend_pid() AS pid, current_setting('transaction_isolation') AS isolation, current_setting('transaction_read_only') AS read_only") { snapshot: String! pid: Int! isolation: String! read_only: String! }
    "#;
    let schema = Arc::new(rusuna::Schema::from_sdl(sdl).unwrap());
    let mut options = Options::default();
    options.query_snapshot = true;
    let schemas = role_schemas(&schema, ["admin"], |builder| {
        Ok(builder
            .options(options.clone())
            .build()?
            .schema()
            .data(pool.clone()))
    })
    .unwrap();
    let response = run(
        &schemas["admin"],
        "admin",
        "{ first { ...all } second { ...all } } fragment all on state { snapshot pid isolation read_only }",
    )
    .await;
    let first = &response["data"]["first"][0];
    assert_eq!(first["isolation"], "repeatable read", "{response}");
    assert_eq!(first["read_only"], "on");
    assert_eq!(first, &response["data"]["second"][0]);
    let isolation: String = sqlx::query_scalar("SHOW transaction_isolation")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(isolation, "read committed");
}

#[tokio::test]
async fn a_database_error_in_a_query_snapshot_fails_the_later_root_fields() {
    let pool = database("http_options_snapshot_error", &[]).await;
    let sdl = r#"
        type Query { ratios: [ratio!] @list }
        type ratio @native_query(sql: "SELECT 6 / {{divisor}} AS value", arguments: {divisor: "Int!"}) { value: Int! }
    "#;
    let schema = Arc::new(rusuna::Schema::from_sdl(sdl).unwrap());
    let query = "{ first: ratios(divisor: 3) { value } second: ratios(divisor: 0) { value } third: ratios(divisor: 2) { value } }";
    for (snapshot, third, errors) in [
        (
            true,
            Json::Null,
            vec![("data-exception", "22012"), ("unexpected", "25P02")],
        ),
        (
            false,
            json!([{"value": 3}]),
            vec![("data-exception", "22012")],
        ),
    ] {
        let mut options = Options::default();
        options.query_snapshot = snapshot;
        let admin = role_schemas(&schema, ["admin"], |builder| {
            Ok(builder
                .options(options.clone())
                .build()?
                .schema()
                .data(pool.clone()))
        })
        .unwrap()
        .remove("admin")
        .unwrap();
        let response = run(&admin, "admin", query).await;
        let data = &response["data"];
        assert_eq!(data["first"], json!([{"value": 2}]), "{response}");
        assert_eq!(data["second"], Json::Null, "{response}");
        assert_eq!(data["third"], third, "{response}");
        let actual: Vec<_> = response["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|error| {
                (
                    error["extensions"]["code"].as_str().unwrap(),
                    error["extensions"]["internal"]["sqlstate"]
                        .as_str()
                        .unwrap(),
                )
            })
            .collect();
        assert_eq!(actual, errors, "{response}");
        let response = run(&admin, "admin", "{ ratios(divisor: 1) { value } }").await;
        assert_eq!(response, json!({"data": {"ratios": [{"value": 6}]}}));
    }
}

#[tokio::test]
async fn table_to_rest_requests_of_a_mutation_follow_the_commit() {
    let pool = items("http_options_commit").await;
    let labels = labels(&pool).await;
    let schema = build(&pool, &labels.source, &Options::default(), &["user"]).remove(0);
    let response = run(
        &schema,
        "user",
        "mutation { first: insert_item(objects: [{id: 10}]) { affected_rows } second: insert_item(objects: [{id: 11}]) { returning { label } } }",
    )
    .await;
    assert_eq!(
        response,
        json!({"data": {"first": {"affected_rows": 1}, "second": {"returning": [{"label": "label 11"}]}}})
    );
    assert!(labels.committed.load(Ordering::SeqCst));
    assert_eq!(count(&pool).await, 7);

    let response = run(
        &schema,
        "user",
        "mutation { first: insert_item(objects: [{id: 12}]) { returning { label } } second: insert_item(objects: [{id: 13}]) { affected_rows } }",
    )
    .await;
    assert_eq!(code(&response), "validation-failed", "{response}");
    let response = run(
        &schema,
        "user",
        "mutation { first: insert_item(objects: [{id: 14, size: 500}]) { affected_rows } second: insert_item(objects: [{id: 15}]) { returning { label } } }",
    )
    .await;
    assert_eq!(code(&response), "constraint-violation", "{response}");
    assert_eq!(response["data"], Json::Null);
    assert_eq!(labels.requests.load(Ordering::SeqCst), 1);
    assert_eq!(count(&pool).await, 7);
}

#[tokio::test]
async fn table_to_rest_fields_without_a_batch_have_a_fan_out_limit() {
    let pool = items("http_options_fan_out").await;
    let labels = labels(&pool).await;
    let limited = labels.source.clone().max_fan_out(4);
    let schema = build(&pool, &limited, &Options::default(), &["user"]).remove(0);
    let response = run(&schema, "user", "{ items { id label } }").await;
    assert_eq!(code(&response), "validation-failed", "{response}");
    assert_eq!(labels.requests.load(Ordering::SeqCst), 0);
    let response = run(&schema, "user", "{ items(limit: 4) { id label } }").await;
    assert!(response.get("errors").is_none(), "{response}");
    assert_eq!(labels.requests.load(Ordering::SeqCst), 4);
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn connect(
    address: SocketAddr,
    protocol: &str,
) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{address}/graphql")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", protocol.parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(socket, _)| socket)
}

async fn send(socket: &mut Socket, message: Json) {
    socket
        .send(Message::text(message.to_string()))
        .await
        .unwrap();
}

async fn read(socket: &mut Socket) -> Message {
    loop {
        let message = tokio::time::timeout(WAIT, socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if matches!(message, Message::Text(_) | Message::Close(_)) {
            return message;
        }
    }
}

async fn read_json(socket: &mut Socket) -> Json {
    match read(socket).await {
        Message::Text(text) => serde_json::from_str(&text).unwrap(),
        message => panic!("{message:?}"),
    }
}

#[tokio::test]
async fn websocket_connections_limit_subscriptions_and_recheck_their_session() {
    let pool = items("http_options_ws").await;
    let labels = labels(&pool).await;
    let schema = build(&pool, &labels.source, &Options::default(), &["user"]).remove(0);
    let revoked = Arc::new(AtomicBool::new(false));
    let check = revoked.clone();
    let options = WsOptions::default().max_subscriptions(1).revalidate(
        Duration::from_millis(20),
        move |_, session| {
            assert_eq!(session.role, "user");
            let revoked = check.load(Ordering::SeqCst);
            async move {
                if revoked {
                    Err("the token was revoked".to_string())
                } else {
                    Ok(())
                }
            }
        },
    );
    let address = listen(Router::new().route(
        "/graphql",
        graphql_and_ws(
            [("user".to_string(), schema)].into(),
            |parts: &axum::http::request::Parts| {
                let session = session(parts);
                async move { Ok(session) }
            },
            |_: &axum::http::request::Parts, _| async { Ok(rusuna::Session::new("user")) },
            options,
        ),
    ))
    .await;
    let response = post(
        address,
        &[("x-hasura-role", "user".into())],
        &json!({"query": "{ items(limit: 1) { id } }"}),
    )
    .await;
    assert_eq!(response, json!({"data": {"items": [{"id": 1}]}}));

    match connect(address, "graphql-ws").await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status(), 400);
        }
        other => panic!("{other:?}"),
    }

    let mut socket = connect(address, "graphql-ws, graphql-transport-ws")
        .await
        .unwrap();
    send(&mut socket, json!({"type": "connection_init"})).await;
    assert_eq!(
        read_json(&mut socket).await,
        json!({"type": "connection_ack"})
    );
    let subscribe = |id: &str| {
        json!({
            "id": id,
            "type": "subscribe",
            "payload": {"query": "subscription { items(limit: 1, order_by: [{id: asc}]) { id } }"},
        })
    };
    send(&mut socket, subscribe("1")).await;
    let first = read_json(&mut socket).await;
    assert_eq!(first["payload"], json!({"data": {"items": [{"id": 1}]}}));
    send(&mut socket, subscribe("2")).await;
    let second = read_json(&mut socket).await;
    assert_eq!(second["id"], "2");
    assert!(second.to_string().contains("limit-exceeded"), "{second}");
    if second["type"] == "next" {
        assert_eq!(read_json(&mut socket).await["type"], "complete");
    }
    send(&mut socket, json!({"id": "1", "type": "complete"})).await;
    tokio::time::timeout(WAIT, async {
        loop {
            send(&mut socket, subscribe("3")).await;
            let message = loop {
                let message = read_json(&mut socket).await;
                if message["id"] == "3" && message["type"] != "complete" {
                    break message;
                }
            };
            if !message.to_string().contains("limit-exceeded") {
                assert_eq!(message["payload"]["data"]["items"], json!([{"id": 1}]));
                break;
            }
        }
    })
    .await
    .unwrap();

    revoked.store(true, Ordering::SeqCst);
    loop {
        if let Message::Close(frame) = read(&mut socket).await {
            let frame = frame.unwrap();
            assert_eq!(u16::from(frame.code), 4403);
            assert_eq!(frame.reason.as_str(), "the token was revoked");
            break;
        }
    }
}
