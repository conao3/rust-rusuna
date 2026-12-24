# Remote schemas

A remote schema puts the query and mutation root fields of another GraphQL server on the
role schemas, like Hasura's remote schemas. Clients select them in the same operation as
rusuna's root fields; rusuna forwards each remote root field to its server.

```rust
use rusuna_server::graphql::{Builder, RemoteSchema};

let weather = RemoteSchema::new("weather", "https://weather.example.com/graphql")?
    .header("authorization", &token)?
    .forward_header("x-request-id")?
    .roles(["admin", "user"])
    .introspect()
    .await?;
let parts = Builder::new(schema.clone(), "user").remote(weather.clone()).build()?;
```

```graphql
query { article(limit: 2) { id title } weather(city: "Oslo") { temperature station { name } } }
```

- **Types.** `introspect()` asks the server for its schema with the standard introspection
  query when the application starts, and is the usual way. `sdl(text)` takes the SDL
  instead, so a build needs no network and keeps a fixed copy of the remote schema. The
  remote types reachable from its query and mutation roots join the role schema:
  objects, input objects with their default values, enums, custom scalars, arguments with
  their defaults, and descriptions. Directive definitions are ignored. Interfaces,
  unions and type extensions are an error of `build`. Subscription root fields aren't
  added.
- **Names.** A remote type whose name is already a type of the role schema (or of another
  remote schema), and a remote root field whose name is already a root field, are an
  error of `build`. `type_prefix(p)` renames every remote type except the built-in
  scalars, and `root_field_prefix(p)` every remote root field; the forwarded document uses
  the remote names. Hand-written types registered after `build` aren't checked.
- **Roles.** `roles([...])` lists the roles whose schemas include the remote root fields
  and types; the default is `admin` only. `Builder::remote` on another role's builder adds
  nothing, so the fields are absent from that role's introspection and execution.
- **Forwarding.** A remote root field is sent as a document of that field alone, with
  the field's alias, arguments as variables declared with the remote's argument types,
  and its selection with fragments expanded. An argument written as `null`, or given a
  variable whose value is null, is sent as null. An argument given a variable the request
  omits is left out, so the remote applies its own default. In the selection of a
  `@remote_relation` field, null arguments are left out. Each remote root field of a request is one
  HTTP `POST` (`content-type: application/json`, the fixed headers of `header`, and the
  client request headers named by `forward_header`). The headers that frame the request or
  belong to a connection (`host`, `content-length`, `transfer-encoding`, `connection`,
  `keep-alive`, `te`, `trailer`, `upgrade` and `proxy-connection`) are an error of
  `forward_header`. The client headers come from the
  request data `ClientHeaders`, which the `rusuna_server::routes` routes add. Remote values are read
  from the response like rusuna's own rows, so a remote field below the root issues no
  request. The HTTP client uses hyper 1 with rustls. `timeout` (default
  `REMOTE_TIMEOUT`, 60 seconds) bounds a request.
- **Errors.** When the server answers with `errors`, the root field is null and carries
  the message of the first remote error with `extensions.code` `remote-schema-error` and
  the `message` and `path` of each remote error in `extensions.remote_errors`. An unreachable server, a timeout or an
  answer that isn't a GraphQL response give the same code with a message naming the
  remote schema. The complete remote errors with their `extensions` and the transport error
  of a connection are in `extensions.internal`, which only `admin` and roles with
  `Options::expose_internal_errors` receive. A `rest` endpoint answers such an error with status 502.
- **Mutations.** Remote mutation root fields run in document order with rusuna's, and the
  rule of repeated response keys applies to them. They aren't part of rusuna's
  transaction: a failing remote field rolls back the rusuna writes of the operation and
  stops later root fields, but a remote write that succeeded stays, and a later failure
  can't undo it.

Outside this feature: rusuna sends no session values to the remote server (forward
client headers when it needs them); there are no remote schema permissions that restrict
remote fields or arguments per role beyond the role list; and remote subscriptions
aren't forwarded. REST response objects can also select remote data through
`@remote_relation`.
