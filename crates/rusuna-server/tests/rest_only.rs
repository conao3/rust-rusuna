use async_graphql::{EmptySubscription, Object, Request, Schema, SimpleObject};
use axum::{
    Json as Response, Router,
    routing::{get, post},
};
use futures_util::StreamExt;
use rusuna_server::graphql::{Builder, RemoteSchema, RestSource};
use serde_json::json;
use std::sync::Arc;
use tokio::net::TcpListener;

#[derive(SimpleObject)]
struct Label {
    text: String,
}

struct RemoteQuery;

#[Object]
impl RemoteQuery {
    async fn label(&self, id: i32) -> Label {
        Label {
            text: format!("item {id}"),
        }
    }
}

struct RemoteMutation;

#[Object]
impl RemoteMutation {
    async fn mark(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn rest_subscriptions_and_remote_roots_run_without_a_pool() {
    let remote = Schema::new(RemoteQuery, RemoteMutation, EmptySubscription);
    let remote_sdl = remote.sdl();
    let app = Router::new()
        .route("/item", get(|| async { Response(json!({"id": 7})) }))
        .route("/store", post(|| async { Response(true) }))
        .route(
            "/remote",
            post(move |Response(request): Response<Request>| async move {
                Response(remote.execute(request).await)
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let sdl = rusuna::Schema::from_sdl(
        r#"
        type Query {
          item: Item! @rest(source: "api", path: "/item", subscribe: true)
        }
        type Item {
          id: Int!
          label: Label! @remote_relation(schema: "remote", field: "label", arguments: {id: "{{id}}"})
        }
        type Mutation {
          store: Boolean! @rest(source: "api", method: POST, path: "/store")
        }
        "#,
    )
    .unwrap();
    let schema = Builder::new(Arc::new(sdl), "admin")
        .rest(RestSource::new("api", &base).unwrap())
        .remote(
            RemoteSchema::new("remote", &format!("{base}/remote"))
                .unwrap()
                .sdl(&remote_sdl),
        )
        .build()
        .unwrap()
        .schema()
        .data(rusuna::Session::new("admin"))
        .finish()
        .unwrap();

    for (operation, expected) in [
        (
            "{ label(id: 7) { text } }",
            json!({"label": {"text": "item 7"}}),
        ),
        (
            "mutation { store mark }",
            json!({"store": true, "mark": true}),
        ),
    ] {
        let response = schema.execute(operation).await.into_result().unwrap();
        assert_eq!(response.data.into_json().unwrap(), expected);
    }

    let mut stream = schema.execute_stream("subscription { item { id label { text } } }");
    let response = stream.next().await.unwrap().into_result().unwrap();
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({"item": {"id": 7, "label": {"text": "item 7"}}})
    );
}

#[cfg(not(feature = "postgres"))]
#[test]
fn table_schemas_require_postgres_even_for_roles_that_cannot_see_the_tables() {
    let schema = rusuna::Schema::from_sdl(
        r#"
        type Query { items: [Item!]! @list }
        type Item @table(name: "item") { id: Int! }
        "#,
    )
    .unwrap();
    let schema = Arc::new(schema);
    for role in ["admin", "anonymous"] {
        assert!(matches!(
            Builder::new(schema.clone(), role).build(),
            Err(rusuna_server::graphql::Error::PostgresRequired)
        ));
    }
}

#[tokio::test]
async fn soap_phase_four_runs_without_a_postgres_pool() {
    let remote = Schema::new(RemoteQuery, RemoteMutation, EmptySubscription);
    let remote_sdl = remote.sdl();
    let app = Router::new()
        .route("/item", get(|| async { Response(json!({"ID": 7, "Owner": 1})) }))
        .route("/soap", post(|body: String| async move {
            let response = if body.contains("<m:Rows ") {
                if body.contains("<m:Skip>0</m:Skip>") {
                    "<RowsResponse xmlns=\"urn:items\"><Row><ID>7</ID><Owner>1</Owner></Row><Row><ID>9</ID><Owner>2</Owner></Row></RowsResponse>"
                } else {
                    assert!(body.contains("<m:Skip>2</m:Skip>"), "{body}");
                    "<RowsResponse xmlns=\"urn:items\"/>"
                }
            } else if body.contains("<m:Lookup ") {
                assert!(body.contains("<m:Key>7</m:Key>"), "{body}");
                "<LookupResponse xmlns=\"urn:items\"><Item><ID>7</ID></Item></LookupResponse>"
            } else if body.contains("<m:Suggestions ") {
                assert!(body.contains("<m:Key>7</m:Key>"), "{body}");
                "<SuggestionsResponse xmlns=\"urn:items\"><Item><ID>7</ID></Item><Item><ID>3</ID></Item><Item><ID>6</ID></Item></SuggestionsResponse>"
            } else {
                assert!(body.contains("<m:Page "), "{body}");
                "<PageResponse xmlns=\"urn:items\"><Payload><Label>page</Label></Payload></PageResponse>"
            };
            (
                [("content-type", "text/xml"), ("x-count", "1")],
                format!(r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>{response}</s:Body></s:Envelope>"#),
            )
        }))
        .route("/remote", post(move |Response(request): Response<Request>| async move {
            Response(remote.execute(request).await)
        }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let sdl = rusuna::Schema::from_sdl(r#"
        scalar JSON
        type Query {
          rows: [Row!]! @soap(source: "soap", operation: "Rows", namespace: "urn:items", result: ["Row"],
                               filter: true, subscribe: true, roles: ["user"],
                               paginate: {offset: {element: "Skip", size: 2}})
          item: Row @rest(source: "rest", path: "/item", roles: ["user"])
          page: Page @soap(source: "soap", operation: "Page", namespace: "urn:items",
                           result: ["Payload"], roles: ["user"])
        }
        type Row @permission(role: "user", filter: {owner: {_eq: "X-Hasura-User-Id"}},
                             columns: ["id", "lookup", "label", "suggestions"]) {
          id: Int! @column(name: "ID")
          owner: Int! @column(name: "Owner")
          lookup: Item @soap(source: "soap", operation: "Lookup", namespace: "urn:items",
                             body: {Key: "{{id}}"}, result: ["Item"],
                             batch: {element: "Key", key: "id", max_size: 2}, roles: ["user"])
          suggestions: [Item!]! @soap(source: "soap", operation: "Suggestions", namespace: "urn:items",
                                      body: {Key: "{{id}}"}, result: ["Item"], filter: true, roles: ["user"])
          label: Label! @remote_relation(schema: "remote", field: "label", arguments: {id: "{{id}}"})
        }
        type Item { id: Int! @column(name: "ID") }
        type Page { raw: JSON @body count: Int @response_header(name: "x-count") }
    "#).unwrap();
    let schema = Builder::new(Arc::new(sdl), "user")
        .soap(rusuna_server::graphql::SoapSource::new("soap", &format!("{base}/soap")).unwrap())
        .rest(RestSource::new("rest", &base).unwrap())
        .remote(
            RemoteSchema::new("remote", &format!("{base}/remote"))
                .unwrap()
                .sdl(&remote_sdl)
                .roles(["user"]),
        )
        .build()
        .unwrap()
        .schema()
        .data(rusuna::Session::new("user").variable("x-hasura-user-id", rusuna::Value::Int(1)))
        .finish()
        .unwrap();

    let response = schema
        .execute(
            r#"
        {
          item {
            lookup { id }
            suggestions(where: {id: {_gt: 3}}, order_by: [{id: asc}], limit: 1) { id }
          }
          page { raw count }
          rows_aggregate { aggregate { count } nodes { id } }
        }
    "#,
        )
        .await
        .into_result()
        .unwrap();
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({
            "item": {"lookup": {"id": 7}, "suggestions": [{"id": 6}]},
            "page": {"raw": {"Label": "page"}, "count": 1},
            "rows_aggregate": {"aggregate": {"count": 1}, "nodes": [{"id": 7}]}
        })
    );

    let mut stream = schema.execute_stream(
        "subscription { rows(where: {id: {_gt: 0}}) { id lookup { id } label { text } } }",
    );
    let response = stream.next().await.unwrap().into_result().unwrap();
    assert_eq!(
        response.data.into_json().unwrap(),
        json!({
            "rows": [{"id": 7, "lookup": {"id": 7}, "label": {"text": "item 7"}}]
        })
    );
}
