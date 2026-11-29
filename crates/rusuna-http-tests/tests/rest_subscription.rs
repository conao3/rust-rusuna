use async_graphql::{
    Request,
    dynamic::{Field, FieldFuture, FieldValue, InputValue, Object, Schema, TypeRef},
};
use axum::{
    Json as Response, Router,
    extract::{Path, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use futures_util::{Stream, StreamExt, poll};
use rusuna::{Session, Value};
use rusuna_server::graphql::{Builder, ClientHeaders, RemoteSchema, RestSource};
use serde_json::{Value as Json, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc};

const SDL: &str = r#"
    schema { query: Root }
    type Root {
      records(group: Int = 4): [Record!]!
        @rest(source: "api", path: "/records", query: {group: "{{group}}"},
              roles: ["user"], filter: true, subscribe: true,
              paginate: {offset: {query: "offset", size: 4}})
      once: Int @rest(source: "api", path: "/once", roles: ["user"])
      rows: [Row!]! @list
    }
    type Record
      @permission(role: "user", columns: ["id", "label", "check", "status", "row"],
                  filter: {owner: {_eq: "X-Hasura-User-Id"}}) {
      id: Int!
      owner: Int!
      label: String!
      check: Int! @rest(source: "api", path: "/check/{{id}}", roles: ["user"])
      status: Status! @remote_relation(schema: "remote", field: "status", arguments: {id: "{{id}}"})
      row: Row @relation(columns: ["id"], references: ["id"])
    }
    type Row @table(name: "sub_rows") @permission(role: "user", columns: ["id"], where: {}) {
      id: Int!
      lookup: Int @rest(source: "api", path: "/check/{{id}}", roles: ["user"])
    }
"#;

async fn serve(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    address
}

fn pause_time() -> std::sync::mpsc::Sender<()> {
    let (resume, paused) = std::sync::mpsc::channel();
    tokio::task::spawn_blocking(move || paused.recv());
    tokio::time::pause();
    resume
}

async fn next_data(stream: &mut (impl Stream<Item = async_graphql::Response> + Unpin)) -> Json {
    let response = stream.next().await.unwrap().into_result().unwrap();
    response.data.into_json().unwrap()
}

fn user(query: &str) -> Request {
    Request::new(query).data(Session::new("user").variable("x-hasura-user-id", Value::Int(7)))
}

fn build(source: RestSource, upstream: SocketAddr) -> Schema {
    Builder::new(Arc::new(rusuna::Schema::from_sdl(SDL).unwrap()), "user")
        .rest(source)
        .remote(
            RemoteSchema::new("remote", &format!("http://{upstream}/remote"))
                .unwrap()
                .sdl("type Query { status(id: Int!): Status! } type Status { value: Int! }")
                .roles(["user"]),
        )
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap()
}

fn rest_only_schema(sdl: &str, source: RestSource) -> Schema {
    Builder::new(Arc::new(rusuna::Schema::from_sdl(sdl).unwrap()), "admin")
        .rest(source)
        .build()
        .unwrap()
        .schema()
        .data(Session::new("admin"))
        .finish()
        .unwrap()
}

#[tokio::test]
async fn shares_polls_and_emits_only_changes_to_the_selected_permitted_result() {
    let (hits, mut requests) = mpsc::unbounded_channel();
    let phase = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/records",
            get({
                let hits = hits.clone();
                let phase = phase.clone();
                move |Query(args): Query<BTreeMap<String, i32>>| async move {
                    assert_eq!(args["group"], 4);
                    assert_eq!(args["offset"], 0);
                    let phase = phase.load(Ordering::Relaxed);
                    hits.send("records").unwrap();
                    Response(json!([
                        {"id": 1, "owner": 7, "label": if phase >= 4 { "changed" } else { "visible" }},
                        {"id": 2, "owner": 7, "label": format!("filtered-{phase}")},
                        {"id": 3, "owner": 9, "label": format!("private-{phase}")}
                    ]))
                }
            }),
        )
        .route(
            "/check/{id}",
            get({
                let hits = hits.clone();
                let phase = phase.clone();
                move |Path(id): Path<i32>| async move {
                    assert_eq!(id, 1);
                    let value = usize::from(phase.load(Ordering::Relaxed) >= 2);
                    hits.send("check").unwrap();
                    Response(json!(value))
                }
            }),
        );
    let remote = Schema::build("Query", None, None)
        .register(Object::new("Status").field(Field::new(
            "value",
            TypeRef::named_nn(TypeRef::INT),
            |ctx| FieldFuture::Value(ctx.parent_value.as_value().cloned().map(FieldValue::value)),
        )))
        .register(
            Object::new("Query").field(
                Field::new("status", TypeRef::named_nn("Status"), {
                    let phase = phase.clone();
                    move |ctx| {
                        assert_eq!(ctx.args.try_get("id").unwrap().i64().unwrap(), 1);
                        let value = i32::from(phase.load(Ordering::Relaxed) >= 3);
                        hits.send("remote").unwrap();
                        FieldFuture::Value(Some(FieldValue::value(value)))
                    }
                })
                .argument(InputValue::new("id", TypeRef::named_nn(TypeRef::INT))),
            ),
        )
        .finish()
        .unwrap();
    let upstream = serve(router.route(
        "/remote",
        post(move |Response(request): Response<Request>| async move {
            Response(remote.execute(request).await)
        }),
    ))
    .await;
    let clock = pause_time();
    let interval = Duration::from_secs(2);
    let source = RestSource::new("api", &format!("http://{upstream}"))
        .unwrap()
        .poll_interval(interval);
    let schema = build(source.clone(), upstream);
    let second_schema = build(source, upstream);
    let first_query = "subscription($group: Int) { a: records(group: $group, where: {id: {_neq: 2}}) { id label check status { value } } }";
    let second_query = "subscription { b: records(group: 4, where: {id: {_neq: 2}}) { id text: label check status { value } } }";
    let mut first = schema.execute_stream(user(first_query));
    let mut second = second_schema.execute_stream(user(second_query));
    let expected = |root: &str, label: &str, text: &str, check: i32, value: i32| json!({(root): [{"id": 1, (label): text, "check": check, "status": {"value": value}}]});
    assert_eq!(
        next_data(&mut first).await,
        expected("a", "label", "visible", 0, 0)
    );
    assert_eq!(
        next_data(&mut second).await,
        expected("b", "text", "visible", 0, 0)
    );
    assert_eq!(requests.recv().await, Some("records"));
    assert_eq!(requests.recv().await, Some("remote"));
    assert_eq!(requests.recv().await, Some("check"));
    assert_eq!(requests.recv().await, Some("remote"));
    assert!(requests.try_recv().is_err());

    phase.store(1, Ordering::Relaxed);
    let mut first_event = first.next();
    let mut second_event = second.next();
    assert!(poll!(&mut first_event).is_pending());
    assert!(poll!(&mut second_event).is_pending());
    tokio::time::advance(interval + Duration::from_millis(1)).await;
    let mut unchanged = Vec::new();
    for _ in 0..4 {
        tokio::select! {
            biased;
            event = &mut first_event => panic!("unchanged first response: {event:?}"),
            event = &mut second_event => panic!("unchanged second response: {event:?}"),
            hit = requests.recv() => unchanged.push(hit.unwrap()),
        }
    }
    unchanged.sort_unstable();
    assert_eq!(unchanged, ["check", "records", "remote", "remote"]);
    assert!(poll!(&mut first_event).is_pending());
    assert!(poll!(&mut second_event).is_pending());

    phase.store(2, Ordering::Relaxed);
    tokio::time::advance(interval + Duration::from_millis(1)).await;
    let first_data = first_event.await.unwrap().into_result().unwrap().data;
    let second_data = second_event.await.unwrap().into_result().unwrap().data;
    assert_eq!(
        first_data.into_json().unwrap(),
        expected("a", "label", "visible", 1, 0)
    );
    assert_eq!(
        second_data.into_json().unwrap(),
        expected("b", "text", "visible", 1, 0)
    );

    for (step, label) in [(3, "visible"), (4, "changed")] {
        phase.store(step, Ordering::Relaxed);
        tokio::time::advance(interval + Duration::from_millis(1)).await;
        assert_eq!(
            next_data(&mut first).await,
            expected("a", "label", label, 1, 1)
        );
        assert_eq!(
            next_data(&mut second).await,
            expected("b", "text", label, 1, 1)
        );
    }
    for _ in 2..=4 {
        assert_eq!(requests.recv().await, Some("records"));
        assert_eq!(requests.recv().await, Some("remote"));
        assert_eq!(requests.recv().await, Some("check"));
        assert_eq!(requests.recv().await, Some("remote"));
    }
    assert!(requests.try_recv().is_err());
    drop(first);
    drop(second);

    let mut restarted = schema.execute_stream(user(first_query));
    assert_eq!(
        next_data(&mut restarted).await,
        expected("a", "label", "changed", 1, 1)
    );
    assert_eq!(requests.recv().await, Some("records"));
    drop(clock);
}

#[tokio::test]
async fn separates_polls_by_headers_and_arguments() {
    let (hits, mut requests) = mpsc::unbounded_channel();
    let upstream = serve(Router::new().route(
        "/value",
        get(move |headers: HeaderMap| async move {
            let tenant = headers["x-tenant"].to_str().unwrap().to_owned();
            hits.send(tenant.clone()).unwrap();
            Response(json!(tenant))
        }),
    ))
    .await;
    let clock = pause_time();
    let source = RestSource::new("api", &format!("http://{upstream}"))
        .unwrap()
        .forward_header("x-tenant")
        .unwrap();
    let schema = rest_only_schema(
        r#"type Query { value(id: Int): String! @rest(source: "api", path: "/value", subscribe: true) }"#,
        source,
    );
    let mut subscriptions = Vec::new();
    for (id, tenant) in [(1, "one"), (2, "one"), (1, "two"), (1, "one")] {
        let mut headers = HeaderMap::new();
        headers.insert("x-tenant", tenant.parse().unwrap());
        let mut subscription = schema.execute_stream(
            Request::new(format!("subscription {{ value(id: {id}) }}"))
                .data(ClientHeaders(headers)),
        );
        assert_eq!(next_data(&mut subscription).await, json!({"value": tenant}));
        subscriptions.push(subscription);
    }
    assert_eq!(requests.try_recv().unwrap(), "one");
    assert_eq!(requests.try_recv().unwrap(), "one");
    assert_eq!(requests.try_recv().unwrap(), "two");
    assert!(requests.try_recv().is_err());
    drop(clock);
}

#[tokio::test]
async fn a_waiting_subscriber_keeps_the_in_flight_poll_when_another_leaves() {
    let (hits, mut requests) = mpsc::unbounded_channel();
    let (release, allowed) = tokio::sync::watch::channel(false);
    let upstream = serve(Router::new().route(
        "/value",
        get(move || {
            let hits = hits.clone();
            let mut allowed = allowed.clone();
            async move {
                hits.send(()).unwrap();
                allowed.wait_for(|allowed| *allowed).await.unwrap();
                Response(json!(1))
            }
        }),
    ))
    .await;
    let clock = pause_time();
    let schema = rest_only_schema(
        r#"type Query { value: Int! @rest(source: "api", path: "/value", subscribe: true) }"#,
        RestSource::new("api", &format!("http://{upstream}")).unwrap(),
    );
    let mut first = schema.execute_stream("subscription { value }");
    {
        let mut event = first.next();
        tokio::select! {
            event = &mut event => panic!("poll finished before release: {event:?}"),
            hit = requests.recv() => assert_eq!(hit, Some(())),
        }
    }
    let mut second = schema.execute_stream("subscription { value }");
    let mut event = second.next();
    assert!(poll!(&mut event).is_pending());
    drop(first);
    release.send(true).unwrap();
    let data = event.await.unwrap().into_result().unwrap().data;
    assert_eq!(data.into_json().unwrap(), json!({"value": 1}));
    assert!(requests.try_recv().is_err());
    drop(clock);
}

#[tokio::test]
async fn rejects_sql_relationships_before_polling_and_exposes_only_opted_in_roots() {
    let calls = Arc::new(AtomicUsize::new(0));
    let upstream = serve(Router::new().fallback({
        let calls = calls.clone();
        move || async move {
            calls.fetch_add(1, Ordering::Relaxed);
            StatusCode::NOT_FOUND
        }
    }))
    .await;
    let schema = build(
        RestSource::new("api", &format!("http://{upstream}")).unwrap(),
        upstream,
    );
    for (document, message) in [
        (
            "subscription { records { ...Fields } } fragment Fields on Record { row { id } }",
            "subscriptions cannot select REST-to-table relationships",
        ),
        (
            "subscription { rows { lookup } }",
            "subscriptions cannot select table-to-REST fields",
        ),
    ] {
        let mut stream = schema.execute_stream(user(document));
        let errors = stream.next().await.unwrap().errors;
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].message, message);
        assert_eq!(
            errors[0].extensions.as_ref().unwrap().get("code"),
            Some(&"validation-failed".into())
        );
        assert!(stream.next().await.is_none());
    }
    for field in ["once", "records_aggregate { nodes { id } }"] {
        let response = schema
            .execute_stream(user(&format!("subscription {{ {field} }}")))
            .next()
            .await
            .unwrap();
        assert!(!response.errors.is_empty());
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn polls_nullable_results_and_reports_upstream_errors() {
    let phase = Arc::new(AtomicUsize::new(0));
    let upstream = serve(Router::new().route(
        "/items",
        get({
            let phase = phase.clone();
            move || async move {
                match phase.load(Ordering::Relaxed) {
                    0 => StatusCode::NOT_FOUND.into_response(),
                    1 => Response(json!([1, 2])).into_response(),
                    _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                }
            }
        }),
    ))
    .await;
    let clock = pause_time();
    let schema = rest_only_schema(
        r#"type Query { items: [Int!] @rest(source: "api", path: "/items", not_found: null, subscribe: true) }"#,
        RestSource::new("api", &format!("http://{upstream}")).unwrap(),
    );
    let mut subscription = schema.execute_stream("subscription { items }");
    assert_eq!(next_data(&mut subscription).await, json!({"items": null}));

    phase.store(1, Ordering::Relaxed);
    let mut event = subscription.next();
    assert!(poll!(&mut event).is_pending());
    tokio::time::advance(Duration::from_millis(1001)).await;
    let data = event.await.unwrap().into_result().unwrap().data;
    assert_eq!(data.into_json().unwrap(), json!({"items": [1, 2]}));

    phase.store(2, Ordering::Relaxed);
    tokio::time::advance(Duration::from_millis(1001)).await;
    let response = subscription.next().await.unwrap();
    assert_eq!(response.data.into_json().unwrap(), json!({"items": null}));
    assert_eq!(response.errors.len(), 1);
    let error = &response.errors[0];
    assert_eq!(
        error.path,
        [async_graphql::PathSegment::Field("items".into())]
    );
    let extensions = error.extensions.as_ref().unwrap();
    assert_eq!(extensions.get("code"), Some(&"rest-source-error".into()));
    assert_eq!(
        extensions.get("http").unwrap().clone().into_json().unwrap(),
        json!({"status": 503})
    );
    assert!(subscription.next().await.is_none());
    drop(clock);
}
