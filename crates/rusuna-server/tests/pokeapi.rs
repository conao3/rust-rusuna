use axum::body::{Body, to_bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Json as AxumJson, Router};
use rusuna_server::graphql::{Builder, RestSource};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use tokio::{net::TcpListener, sync::Barrier};
use tower::ServiceExt;

#[derive(Default)]
struct Counts {
    paths: BTreeMap<String, usize>,
    detail_requests: usize,
    detail_in_flight: usize,
    max_detail_in_flight: usize,
}

struct Upstream {
    counts: Mutex<Counts>,
    first_details: Barrier,
}

impl Default for Upstream {
    fn default() -> Self {
        Self {
            counts: Mutex::default(),
            first_details: Barrier::new(2),
        }
    }
}

fn fixture(text: &str) -> Json {
    serde_json::from_str(text).unwrap()
}

async fn pokeapi(State(upstream): State<Arc<Upstream>>, uri: Uri) -> Response {
    let path = uri.path().strip_prefix("/api/v2").unwrap();
    *upstream
        .counts
        .lock()
        .unwrap()
        .paths
        .entry(path.into())
        .or_default() += 1;
    let body = match path {
        "/pokemon/" => {
            assert_eq!(uri.query(), Some("limit=20&offset=0"));
            fixture(include_str!("fixtures/pokeapi/list.json"))
        }
        "/pokemon-species/bulbasaur/" => fixture(include_str!("fixtures/pokeapi/species.json")),
        "/type/grass/" => fixture(include_str!("fixtures/pokeapi/grass.json")),
        "/type/poison/" => fixture(include_str!("fixtures/pokeapi/poison.json")),
        _ if path.starts_with("/pokemon/") => {
            let first_pair = {
                let mut counts = upstream.counts.lock().unwrap();
                counts.detail_requests += 1;
                counts.detail_in_flight += 1;
                counts.max_detail_in_flight =
                    counts.max_detail_in_flight.max(counts.detail_in_flight);
                counts.detail_requests <= 2
            };
            if first_pair {
                upstream.first_details.wait().await;
            }
            let mut pokemon = fixture(include_str!("fixtures/pokeapi/pokemon.json"));
            pokemon["name"] = json!(path.split('/').nth(2).unwrap());
            upstream.counts.lock().unwrap().detail_in_flight -= 1;
            pokemon
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    AxumJson(body).into_response()
}

async fn post(app: Router, query: &str) -> Json {
    let request = Request::post("/graphql")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"query": query}).to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn pokeapi_runs_without_a_pool_and_deduplicates_with_a_concurrency_limit() {
    let observed = Arc::new(Upstream::default());
    let upstream = Router::new().fallback(pokeapi).with_state(observed.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let source = RestSource::new("pokeapi", &format!("http://{address}/api/v2"))
        .unwrap()
        .concurrency(2);
    let sdl =
        Arc::new(rusuna::Schema::from_sdl(include_str!("../examples/pokeapi.graphql")).unwrap());
    let schema = Builder::new(sdl, "anonymous")
        .rest(source)
        .build()
        .unwrap()
        .schema()
        .finish()
        .unwrap();
    let app = Router::new().route(
        "/graphql",
        rusuna_server::routes::graphql(HashMap::from([("anonymous".into(), schema)]), |_| async {
            Ok(rusuna::Session::new("anonymous"))
        }),
    );
    let query = r#"{
      pokemons {
        name
        details { id baseExperience species { details { captureRate } } types { type { details { id name } } } }
        again: details { abilities { isHidden ability { name } } stats { baseStat } }
      }
      pokemon(name: "bulbasaur") { name height weight }
    }"#;
    let response = post(app.clone(), query).await;
    assert_eq!(response["errors"], Json::Null, "{response}");
    assert_eq!(
        response["data"]["pokemon"],
        json!({"name":"bulbasaur", "height":7, "weight":69})
    );
    let list = response["data"]["pokemons"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(
        list[0],
        json!({"name": "bulbasaur", "details": {"id": 1, "baseExperience": 64,
        "species": {"details": {"captureRate": 45}}, "types": [{"type":{"details":{"id":12,"name":"grass"}}}, {"type":{"details":{"id":4,"name":"poison"}}}]},
        "again": {"abilities": [{"isHidden":false, "ability":{"name":"overgrow"}}], "stats": [{"baseStat":45}]}})
    );
    {
        let counts = observed.counts.lock().unwrap();
        for path in [
            "/pokemon/",
            "/pokemon/bulbasaur/",
            "/pokemon/ivysaur/",
            "/pokemon/venusaur/",
            "/pokemon-species/bulbasaur/",
            "/type/grass/",
            "/type/poison/",
        ] {
            assert_eq!(counts.paths.get(path), Some(&1), "{path}");
        }
        assert_eq!(counts.max_detail_in_flight, 2);
    }
    let response = post(app, r#"{ pokemon(name: "bulbasaur") { name } }"#).await;
    assert_eq!(response["data"]["pokemon"]["name"], "bulbasaur");
    assert_eq!(
        observed.counts.lock().unwrap().paths["/pokemon/bulbasaur/"],
        2
    );
}
