# Server

`rusuna-server` runs compiled statements on PostgreSQL, builds an async-graphql schema per
role and serves it with axum.

## Running on PostgreSQL with sqlx

```rust
let fields = schema.compile(query, &variables, None, &session)?;
let data: serde_json::Map<String, serde_json::Value> = rusuna_server::postgres::execute(&pool, &fields).await?;
```

`rusuna_server::postgres::execute(&PgPool, &[CompiledField])` runs a query's root fields one after
another on one pooled connection. When any field is a mutation root, it runs all fields in
document order on one transaction, rolls back on the first error and commits otherwise.
`rusuna_server::postgres::fetch(&mut PgConnection, &Compiled)` runs one statement, including on a
transaction the caller holds, and returns its JSON value (`null` for an absent row).

Parameters take the types PostgreSQL infers for them: `fetch` prepares the statement
(sqlx caches it per connection), reads the parameter types and encodes each `Value` for
its type. `Int` binds to `int2`, `int4` (both range checked), `int8`, `float4`,
`float8` and `numeric`; `Float` to `float4`, `float8` and `numeric`; `Bool` to `bool`;
`Text` to `text`, `varchar`, `bpchar` and `name`, and to `uuid`, `timestamptz` (RFC 3339,
or `YYYY-MM-DD HH:MM[:SS[.f]]` with a `±HH[:MM]` offset), `timestamp` (the same without
an offset) and `date` (`YYYY-MM-DD`). `Null` binds to any type. Other combinations are
`Error::Parameter` before the statement runs.

`rusuna_server::postgres::Error` is `PermissionCheck` for a violated insert or update check
(`rusuna::is_permission_check_error`), `Parameter { index, message }`, `Statement(String)`
for a statement that cannot be multiplexed, `Options(String)` for invalid settings and
`Database(sqlx::Error)`. The error enums of `postgres`, `graphql` and `events` are
`#[non_exhaustive]`, so a `match` on them needs a wildcard arm. `PermissionCheck`
displays Hasura's message, `PERMISSION_CHECK_MESSAGE`.

## async-graphql schema

`rusuna_server::graphql` turns `Schema::expanded_sdl(role)` into the types of an
[async-graphql 7 dynamic schema](https://docs.rs/async-graphql/7.2.1/async_graphql/dynamic/index.html):
objects, input objects, enums, custom scalars and the root fields. Each rusuna root field
is resolved by one statement. Its resolver reads the field's alias, arguments with
variables substituted, and its selection with fragments expanded
(`Context::field()`). It writes them as a single-field GraphQL document whose arguments are
variables declared with the arguments' types, and compiles that document with
`Schema::compile`, the argument values as JSON variables and the request's `Session`, so
enum values arrive as JSON strings the way a client sends them. Fields below the root read
their values from the statement's JSON by response key, so no field below a root issues
SQL.

```rust
use async_graphql::dynamic::{Field, FieldFuture, FieldValue, Object, TypeRef};

let parts = rusuna_server::graphql::Builder::new(schema.clone(), "user")
    .field("article", "wordCount", TypeRef::named_nn(TypeRef::INT), &["title"], |ctx| {
        FieldFuture::new(async move {
            let title = rusuna_server::graphql::parent_column(&ctx, "title")?;
            Ok(Some(async_graphql::Value::from(
                title.as_str().unwrap_or_default().split_whitespace().count() as i32,
            )))
        })
    })
    .build()?;
let viewer = Object::new("Viewer").field(parts.root_field("article").unwrap());
let graphql = parts
    .query_field(Field::new("viewer", TypeRef::named_nn("Viewer"), |_| {
        FieldFuture::new(async { Ok(Some(FieldValue::owned_any(()))) })
    }))
    .schema()
    .register(viewer)
    .data(pool)
    .finish()?;
let response = graphql
    .execute(async_graphql::Request::new("{ viewer { article { title wordCount } } }").data(session))
    .await;
```

- **One schema per role.** `Builder::new(schema, role)` builds the types of that role's
  expanded SDL, so types, root fields, columns and operations the role may not use are
  absent from both introspection and execution. Build one async-graphql schema for each
  role (`rusuna::Schema::roles()`) and choose it per request; `rusuna_server::routes` does this.
  `role_schemas(&schema, roles, configure)` builds the map the routes take: `configure`
  receives the `Builder` of each role and returns its schema builder.
  The resolver rejects a `Session` of another role with `access-denied`.
- **Session and pool.** The resolvers read `rusuna::Session` from the request data
  (`Request::data`) or the WebSocket connection data, and `sqlx::PgPool` (and
  `rusuna_server::postgres::Subscriptions` for subscriptions) from the schema or request data. Authentication
  and the construction of the session belong to the caller.
- **Hand-written fields above rusuna.** `Parts::root_field(name)` returns a new
  `dynamic::Field` that resolves the query root `name` wherever it is registered, for
  example under a hand-written `viewer`. `Parts::query_field` and `Parts::mutation_field`
  add hand-written root fields, and `Parts::schema()` returns a `SchemaBuilder` with
  every rusuna type registered; register further hand-written types on it.
  `Parts::register(builder)` registers the same types on a builder the caller creates; pass
  `parts.subscription_name()` as its subscription root.
- **Hand-written fields on rusuna types.** `Builder::field(type, name, type_ref,
  requires, resolver)` adds a field to a rusuna row type. `requires` names scalar
  fields of that type. The statement selects each of them under the alias
  `__rusuna_<field>` whenever the hand-written field is selected, and
  `parent_column(&ctx, field)` reads it from the parent row. A role that can't read the
  type or a required field doesn't get the hand-written field. Required names are at
  most 54 bytes so the alias fits the 63-byte limit. A type that isn't a row type of
  the schema, or a required name that isn't one of its scalar fields, is an error of
  `build` for every role.
- **Static types.** async-graphql 7 schemas are either static (`Schema<Query, Mutation,
  Subscription>` from derive macros) or dynamic; a dynamic schema can't register a
  `#[derive(SimpleObject)]` or `#[Object]` type, and a static schema can't hold dynamic
  types. Write the hand-written resolvers that share the schema with rusuna as
  `dynamic::Object` and `dynamic::Field`. Their resolvers can call the same async
  functions a static resolver calls, and can convert a serializable result with
  `async_graphql::to_value` and `FieldValue::value`.
- **Mutations.** A mutation operation runs its rusuna root fields in document order on
  one transaction, which the schema's extension opens with the first such field. After a
  field fails, the transaction is rolled back, later rusuna root fields don't run, and
  the response has `data: null` with the error. The transaction commits only when the
  response has no errors, so an error of a hand-written field also rolls back the rusuna
  writes. Hand-written mutation fields use their own connections. Two mutation root
  fields with the same response key are a `validation-failed` error: async-graphql
  7.2.1 resolves each occurrence separately, and a write runs once.
- **Mutations with external calls.** The transaction covers PostgreSQL only. When an
  operation mixes PostgreSQL root fields with remote schema, REST or SOAP mutation fields,
  a failing external field rolls back the PostgreSQL writes, but an external write that
  succeeded stays when a later field or the commit fails. Put the external field last, or
  record an event in the transaction and call the service from an
  [event trigger](events.md), when both sides must agree.
  Fields of a table backed by `@rest` or `@soap` inside `returning` are requested after the
  commit, so no row lock is held during the calls. Such a selection is accepted only in the
  last root field of the operation (`validation-failed` otherwise), and an error of the call
  leaves the committed writes in place.
- **Subscriptions.** Each field of the role's `Subscription` root resolves to a stream: the
  resolver compiles the field like a query root field and subscribes to the statement on
  the `rusuna_server::postgres::Subscriptions` it reads from the schema or request data (see [Subscriptions](subscriptions.md)).
  `Parts::subscription_field` adds a hand-written `dynamic::SubscriptionField`. A role
  without query root fields has no `Subscription` root, and async-graphql 7.2.1 then
  answers every operation sent over WebSocket, including queries, with `Subscription root
  not found`; serve its queries over `POST`.
- **Errors.** Errors carry `extensions.code`. A violated insert or update check has
  Hasura's message `check constraint of an insert/update permission has failed` and code
  `permission-error`. Compilation errors are `validation-failed`; database errors are
  `constraint-violation` (SQLSTATE class 23), `data-exception` (class 22, and
  parameters that don't fit their column type) or `unexpected`, each with a fixed message;
  a missing or foreign session is `access-denied`. For the role `admin`, and for a role
  whose `Options::expose_internal_errors` is set, a database error also has
  `extensions.internal` with the database's `message` and `sqlstate`, which can name
  tables, columns and constraints. async-graphql reports validation errors and positions in
  its own words, and errors carry `locations` rather than Hasura's `extensions.path`.
- **Variables.** The extension applies variable defaults and binds omitted nullable
  variables to null before async-graphql validates and prunes `@skip` and `@include`;
  async-graphql 7.2.1 reads only the provided variables for those directives.
- **Introspection.** Introspection lists the types reachable from the root fields, equal
  to the role's expanded SDL except for comparison inputs no field uses. Object and input
  types left without fields are removed with the fields and nullable arguments that use
  them; a role without any root field needs a hand-written query field. `__typename` is
  answered by async-graphql, from the same type names. The tests of
  `crates/rusuna-http-tests` compare introspection with the expanded SDL of every role.

### Options

`Builder::options(options)` sets the limits of one role's schema. `Options` is
`#[non_exhaustive]`: start from `Options::default()` and assign fields.

```rust
let mut options = rusuna_server::graphql::Options::default();
options.max_root_fields = Some(20);
options.statement_timeout = Some(std::time::Duration::from_secs(5));
let schemas = rusuna_server::graphql::role_schemas(&schema, schema.roles(), |builder| {
    Ok(builder.options(options.clone()).build()?.schema().data(pool.clone()))
})?;
```

| Field | Default | Effect |
|---|---|---|
| `expose_internal_errors` | `false` | Adds the details of database and remote schema errors as `extensions.internal`. `admin` always receives them. |
| `disable_introspection` | `false` | Turns introspection queries off for the role. |
| `max_root_fields` | none | Rejects an operation that selects more root fields with `validation-failed`, before any of them runs. Fields in fragments count. |
| `statement_timeout` | none | Sets PostgreSQL's `statement_timeout` for each SQL root field of a query or mutation. A query root field then runs in a transaction of its own. |
| `query_snapshot` | `false` | Runs the SQL root fields of a query one after another in one `REPEATABLE READ`, `READ ONLY` transaction, so they read the same snapshot. A database error in one root field aborts the transaction, so the SQL root fields after it fail as well, with the code `unexpected`. Without it they run concurrently on connections of their own. |

Subscriptions and the statements of REST-to-table relationships use the settings of the
pool's connections; set their `statement_timeout` with `PgConnectOptions::options`.
`SchemaBuilder::limit_depth` and `limit_complexity` of async-graphql also apply.

## axum routes

```rust
let app = axum::Router::new().route(
    "/api/graphql",
    rusuna_server::routes::graphql(schemas.clone(), |parts: &axum::http::request::Parts| {
        let session = authenticate(&parts.headers);
        async move { session }
    })
    .merge(rusuna_server::routes::graphql_ws(
        schemas,
        |parts: &axum::http::request::Parts, payload: serde_json::Value| {
            let session = authenticate_connection(&parts.headers, &payload);
            async move { session }
        },
    )),
);
```

`rusuna_server::routes::graphql(HashMap<String, dynamic::Schema>, session)` is a `POST` route. The
session function receives the request head and returns `Result<rusuna::Session,
axum::response::Response>`; an error response is sent as is. The route executes the
request on the schema of the session's role with the session in the request data, and
answers `access-denied` for a role without a schema. Request parsing and the response
are [async-graphql-axum](https://docs.rs/async-graphql-axum/7.2.1/async_graphql_axum/).

`rusuna_server::routes::graphql_ws(HashMap<String, dynamic::Schema>, session)` is a `GET` route that
upgrades to a WebSocket and speaks the
[`graphql-transport-ws`](https://github.com/enisdenjo/graphql-ws/blob/master/PROTOCOL.md)
protocol through async-graphql-axum. The client's first message must be `connection_init`.
The session function receives the upgrade request's head and that message's payload and returns
`Result<rusuna::Session, String>`; the session is fixed for the connection, so
authentication can read either the upgrade headers or the payload. The connection runs
every operation on the schema of the session's role with the session in the connection
data. Another first message closes the connection with code 4400; an error or a role
without a schema closes it with code 4403 and the message. An upgrade request that doesn't
offer `graphql-transport-ws`, such as one that offers only the older `graphql-ws`
subprotocol, is answered with status 400.

`rusuna_server::routes::graphql_ws_with(schemas, session, WsOptions)` adds limits to the
connections, and `graphql_and_ws(schemas, session, ws_session, WsOptions)` returns one
route that serves both `POST` and the upgrade:

```rust
let options = rusuna_server::routes::WsOptions::default()
    .max_subscriptions(50)
    .revalidate(std::time::Duration::from_secs(60), |parts, session| {
        let valid = still_valid(&parts.headers, session);
        async move { if valid { Ok(()) } else { Err("the session has expired".to_string()) } }
    });
```

`max_subscriptions` bounds the subscriptions a connection holds at a time; another one
fails with the code `limit-exceeded`. `revalidate` checks the session every interval and
closes the connection with code 4403 when the check returns an error. An interval below 10
milliseconds, including zero, counts as 10 milliseconds. The check receives
the head of the upgrade request and the session, so put what it needs, such as the
expiration of a token, into the session or look it up by the session's variables.

### Requests that aren't supported

The `POST` route takes one GraphQL request as a JSON object. An array of requests (batching)
is an error; send several root fields in one operation. `GET` serves the WebSocket upgrade
only: use [REST endpoints](rest-endpoints.md) for queries a cache or a browser fetches by
URL.

## Authentication and other duties of the caller

rusuna doesn't authenticate. The session function of each route turns the request into a
`rusuna::Session`, and everything rusuna permits follows from the role and variables it
returns. For an admin secret and a bearer token:

```rust
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

fn authenticate(headers: &HeaderMap) -> Result<rusuna::Session, Response> {
    let denied = || StatusCode::UNAUTHORIZED.into_response();
    if let Some(secret) = headers.get("x-admin-secret") {
        return if constant_time_eq(secret.as_bytes(), admin_secret()) {
            Ok(rusuna::Session::new("admin"))
        } else {
            Err(denied())
        };
    }
    let Some(token) = headers.get("authorization").and_then(|v| v.to_str().ok()?.strip_prefix("Bearer ")) else {
        return Ok(rusuna::Session::new("anonymous"));
    };
    let claims = verify(token).map_err(|_| denied())?;
    rusuna::Session::from_json("user", &json!({"user_id": claims.user_id})).map_err(|_| denied())
}
```

`verify` stands for a JWT library of your choice: check the signature with a fixed
algorithm, the issuer, the audience and the expiration. Take the role from verified claims
or a fixed mapping, never from a header the client controls, and never let a client choose
`admin`. Compare secrets in constant time.

| `rusuna-server` provides | The caller owns |
|---|---|
| Row, column and operation permissions of the role in the session | Authentication and the choice of the role and session variables |
| `Options`, `WsOptions`, `RestSource` and `SoapSource` limits | Request rate limits, the size limit of request bodies, TLS and CORS |
| `statement_timeout` for query and mutation root fields | The size of the pool, its acquire timeout and connection settings |
| Fixed messages for database and remote errors | Logs, metrics and tracing of requests |
| `revalidate` for open WebSocket connections | The decision that a session has expired or was revoked |
