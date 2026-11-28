use async_graphql::{EmptySubscription, Object, Request, Schema, SimpleObject};
use axum::{
    Json as Response, Router,
    routing::{get, post},
};
use futures_util::StreamExt;
use rusuna_async_graphql::{Builder, RemoteSchema, RestSource};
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
            Err(rusuna_async_graphql::Error::PostgresRequired)
        ));
    }
}
