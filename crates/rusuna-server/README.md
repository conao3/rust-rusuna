# rusuna-server

rusuna-server runs the statements that [rusuna](https://crates.io/crates/rusuna) compiles
from GraphQL on PostgreSQL, and serves them from your own Rust process: an async-graphql
schema per role, axum routes for `POST`, WebSocket and REST endpoints, subscriptions, REST,
SOAP and GraphQL data sources, and event triggers.

```sh
cargo add rusuna rusuna-server
```

| Feature | Module | Role |
|---|---|---|
| `postgres` | `rusuna_server::postgres` | Executes compiled statements with sqlx 0.9 and polls PostgreSQL subscriptions. |
| `graphql` | `rusuna_server::graphql` | Builds an async-graphql 7 dynamic schema per role with hand-written fields and remote schemas. |
| `rest` | `rusuna_server::graphql::RestSource` | Resolves `@rest` fields from HTTP APIs. Enables `graphql`. |
| `soap` | `rusuna_server::graphql::SoapSource` | Resolves `@soap` fields from SOAP services, with the XML and MTOM dependencies. Enables `rest`. |
| `axum` | `rusuna_server::routes` | Serves GraphQL over POST and WebSocket and adds REST endpoints with axum 0.8. Enables `graphql`. |
| `events` | `rusuna_server::events` | Delivers PostgreSQL row changes, cron occurrences and scheduled events to Rust handlers and webhooks. Enables `postgres`. |

The default features are `postgres`, `axum`, `rest` and `soap`. A feature set without
`postgres`, such as `--no-default-features --features axum,rest`, serves REST data sources
and remote schemas only. For a standalone event worker, use
`--no-default-features --features events`.

```rust,ignore
use std::sync::Arc;

let schema = Arc::new(rusuna::Schema::from_sdl(sdl)?);
let schemas = rusuna_server::graphql::role_schemas(&schema, schema.roles(), |builder| {
    Ok(builder.build()?.schema().data(pool.clone()))
})?;
let app = axum::Router::new().route(
    "/graphql",
    rusuna_server::routes::graphql(schemas, |parts: &axum::http::request::Parts| {
        let session = authenticate(&parts.headers);
        async move { session }
    }),
);
```

`authenticate` is yours: rusuna-server applies the permissions of the role in the
`rusuna::Session` you return and doesn't authenticate requests.
[Server](https://github.com/conao3/rust-rusuna/blob/master/docs/server.md) describes the
schema, its options, the routes and the duties of the caller. The other pages are listed in
the [rusuna README](https://github.com/conao3/rust-rusuna#documentation).

## License

Apache-2.0
