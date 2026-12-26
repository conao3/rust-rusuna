# Changelog

The crates `rusuna` and `rusuna-server` share a version. Before 1.0, a minor version can
change the public API.

## Unreleased

### Breaking changes

- Database errors carry a fixed message per class. The database's message and SQLSTATE are in
  `extensions.internal`, for `admin` and roles with `Options::expose_internal_errors`.
  `extensions.remote_errors` holds the `message` and `path` of each remote error.
- The error enums of `rusuna_server::{graphql, postgres, events}` are `#[non_exhaustive]`.
- `rest` and `soap` are features of `rusuna-server`, enabled by default.
- A mutation selects table fields backed by `@rest` or `@soap` only in its last root field;
  their requests follow the commit.
- A table field backed by `@rest` or `@soap` without `batch` sends at most 100 requests per
  operation. `max_fan_out` changes the bound.
- Loading a schema fails when an object without `@permission` embeds a REST or SOAP type that
  has one, when two fields of a writable table map to one column, and when a write permission
  presets a field twice.
- An explicit null argument is forwarded to a remote schema.
- `forward_header` rejects headers that frame a request or belong to a connection.
- The WebSocket route accepts only the subprotocol `graphql-transport-ws`.
- `schema import-wsdl` reads imports only inside the directory of the WSDL file or
  `--import-root`, and `schema import-openapi` maps `int64` responses to `ID`.

### Added

- `graphql::Options`: limits of root fields, statement time and introspection, and one
  snapshot for the root fields of a query.
- `graphql::role_schemas`, `routes::graphql_and_ws`, `routes::graphql_ws_with` and
  `routes::WsOptions`, with a limit of subscriptions and a repeated session check
  at an interval of at least 10 milliseconds.
- REST and SOAP permissions take `where` and `$name`; `filter` and `X-Hasura-*` are aliases.
  Session values are checked against the type of the compared field.
- `events::cleanup_failed`, `postgres::Subscriptions::try_new` and `Schema::check_session`.
- `query compile-sql` reports `Mutation` for each field.

### Fixed

- `SubscriptionOptions::interval`, `RestSource::poll_interval` and `SoapSource::poll_interval`
  below 10 milliseconds, including zero, count as 10 milliseconds. Zero polled without a pause.
- Mutations on a table with an empty schema name emit an unqualified table name, and an
  insert into a table without mapped columns emits `DEFAULT VALUES`.
- The expanded SDL of a role has no empty REST aggregate types.

### Migration

- Apply the event migration again: the index `event_log_due` replaces `event_log_pending`.
