# REST data sources

`@rest` maps a GraphQL query field to a GET request and a mutation root field to a
POST, PUT, PATCH, or DELETE request. The SDL declares the arguments, response types, and roles. Rust configures the `RestSource` base URL and headers.

The default `postgres` feature provides table resolvers, PostgreSQL subscription polling and relationships between tables and REST or SOAP data. Set `default-features = false, features = ["axum", "rest"]` for REST without PostgreSQL, and add `soap` for SOAP. The feature `soap` enables `rest` and adds the XML and MTOM dependencies. This configuration supports `RestSource`, `@rest` fields, REST subscriptions and remote schemas. `Builder::build` returns an error for a schema with tables.

Run the [PokéAPI example](../crates/rusuna-server/examples/pokeapi.graphql).

```sh
cargo run -p rusuna-server --no-default-features --features axum,rest --example pokeapi
```

Send this query to `http://127.0.0.1:3000/graphql`.

```graphql
{
  pokemons(limit: 1) {
    name
    details {
      id
      baseExperience
      species { details { captureRate } }
      types { type { details { name } } }
    }
  }
}
```

`result: ["data", "items"]` selects keys in the JSON response. `@column(name: "json_key")`
renames a key, and `scalar JSON` passes arbitrary JSON through. SDL defaults apply to
field arguments and input objects. Templates use `{{name}}` for a root argument or a
nested field's parent scalar and `{{$name}}` for a session variable. Path values are
encoded as single segments. In query templates, null omits a parameter, a list repeats
its key, and an input object is sent as compact JSON.

Add the configured source with `Builder::rest`. `header` sets a fixed header,
`session_header` renders a session template, and `forward_header` allow-lists a client
header, in descending precedence. `forward_header` rejects the headers that frame a request
or belong to a connection, such as `host` and `content-length`. Calls share a connection pool. Identical GET requests
with the same transport limits and retry settings are deduplicated per GraphQL request. Each source allows eight concurrent calls
by default. The timeout is 60 seconds and the response limit is 16 MiB. Configure retries
with `retry(times, delay)` for GET connection failures and HTTP 429, 502, 503, and 504.
On 429 and 503, a valid `Retry-After` supplies the wait as seconds or an HTTP-date.
The configured `delay` applies when the header is absent or invalid. A wait from the
header that exceeds `max_retry_delay` (60 seconds by default) returns the upstream
HTTP error immediately.

A GET field that returns a list can declare one pagination mode. Rusuna appends the
array at `result` from each page, in page order, before applying GraphQL filters and
aggregates. The `max_pages` setting defaults to 10 and accepts values from 1 through
1000. At that limit, the field returns the pages read so far. An error on a later page
fails the field.

```graphql
type Query {
  repositories: [Repository!]! @rest(source: "api", path: "/repos",
    paginate: {link: true})
  events: [Event!]! @rest(source: "api", path: "/events", result: ["items"],
    paginate: {cursor: {next: ["next_cursor"], query: "cursor"}, max_pages: 20})
  logs: [Log!]! @rest(source: "api", path: "/logs",
    paginate: {offset: {query: "offset", size: 50}, max_pages: 5})
}
```

- `link: true` follows a `Link` with `rel="next"`. Relative URLs resolve against the
  current page. The next URL must use the source's scheme, host, port, and base path.
  A target outside that scope returns `rest-source-error` with reason
  `unexpected-response`.
- `cursor` reads the next value at the listed JSON keys in the response body, then
  replaces the named query parameter. A missing key, null, or empty string ends pagination.
- `offset` starts the named query parameter at zero and increases it by `size` on
  each request. A page with fewer than `size` items ends pagination.

To expose a single HTTP response as an object, declare fields with `@body` and
`@response_header`. The object type must be returned directly by an `@rest` field.

```graphql
type Query {
  invoicePage: InvoicePage @rest(source: "api", path: "/invoices", result: ["items"])
}

type InvoicePage {
  items: [Invoice!]! @body
  total: Int @response_header(name: "x-total-count")
}
```

`@body` reads the entire JSON value selected by `result`. Headers can be read as
`String`, `Int`, `Float`, or `Boolean`. Missing headers resolve to null. A header value
that cannot be converted to its declared type returns `unexpected-response`.

Declare REST mutation fields on `type Mutation`. The `body` directive argument is a JSON
object template. A whole string such as `"{{input}}"` or `"{{$user_id}}"` inserts the typed
argument or session value, including objects and nulls. Other strings are sent verbatim.
With no template, the body contains the supplied field arguments and defaults, including explicit nulls.
Use `@column(name: "wire-key")` on an argument or input field to preserve its original
REST key. A matching key in the `query` template uses the same alias.

Mutation root fields run one at a time in document order. Each REST mutation sends one
request from its resolver, with retries disabled. A failing REST mutation rolls back
PostgreSQL writes from the same operation. PostgreSQL commits after all resolvers finish,
or before the requests of table fields in the last root field's `returning`.
Successful REST calls take effect upstream and survive a later resolver or commit failure.

Add `filter: true` to a root field or a REST-to-REST field returning a list
of objects. Rusuna validates the HTTP response before applying `where`,
`order_by`, `offset`, and `limit` in memory. A filtered root also emits
`<field>_aggregate` with the same arguments, `nodes`, and
`aggregate { count sum avg min max }`. Declared arguments can still configure
the upstream request. The four generated argument names are reserved on
filtered fields.

```graphql
type Query {
  invoices: [Invoice!]!
    @rest(source: "api", path: "/invoices", filter: true, roles: ["user"])
}

type Invoice
  @permission(role: "user", where: {customerId: {_eq: "$user_id"}},
              columns: ["id", "total"], limit: 100) {
  id: ID!
  customerId: Int! @column(name: "customer_id")
  total: Float
}
```

`where` uses the table comparison and boolean operators. It accepts conditions
on embedded object fields. Sorting compares strings and enums in Unicode code
point order, numbers as `f64`, and RFC 3339 `DateTime` values as instants.
`_like` and `_ilike` use PostgreSQL wildcards and backslash escapes.
`_ilike` lowercases Unicode, and ascending sort places nulls last by default.

On a REST response type, `@permission` grants access to the declared role and
exposes only its listed columns. The role's `where` runs before the client's. After client pagination, the permission limit caps lists and aggregate
`nodes`. Aggregate values use every row in the client page. Permissions apply when an
`@rest` field returns the type without `filter: true`. A single object that
fails the role's condition resolves to null. A string `"$name"` reads a session variable,
whose type must fit the compared field; `X-Hasura-*` names, matched without regard to case,
and the argument name `filter` instead of `where` are accepted as aliases. The `admin` role
sees all columns and bypasses the condition and the limit. A type with `@permission` can't be
embedded in an object without one; see
[Tables, REST and SOAP](permissions.md#tables-rest-and-soap).

A REST response object can use `@relation` to look up rows of a `@table` type.

```graphql
type Invoice {
  customerId: Int @column(name: "customer_id")
  customer: customer @relation(columns: ["customerId"], references: ["id"])
  orders: [order!]! @relation(columns: ["customerId"], references: ["customerId"])
}
```

Put the parent scalar fields in `columns` and the matching table fields in `references`.
Both object and list relationships accept `where`, `order_by`, `limit`, and `offset`.
An object returns the first matching row or null. A null key returns null for an object
or an empty list for a list relationship. The table's read permission controls the
relationship's visibility, projected columns, rows, and per-parent row limit. A join key
can refer to a table column the role cannot select.

Provide a `PgPool` in schema data to resolve these relationships. After reading the HTTP
response, rusuna sends one PostgreSQL statement per relationship alias for up to 100
distinct non-null keys at a time. A key with an incompatible value returns
`validation-failed`. PostgreSQL `uuid` keys use GraphQL `String` and `numeric` keys
use GraphQL `Int` or `Float`, according to the SDL.

A REST response object can use `@remote_relation` to call a remote GraphQL query field.

```graphql
type Invoice {
  customerId: ID! @column(name: "customer_id")
  customer: Customer
    @remote_relation(schema: "crm", field: "customer", arguments: {id: "{{customerId}}"})
}
```

Register the `RemoteSchema` named `crm` with `Builder::remote`. Use the original
remote query field name in `field` and the imported return type in the relationship
declaration, including any type prefix. The remote query can return a single value or a
list. An argument template consisting of one marker passes the parent scalar field's
JSON value as a variable of the remote argument's type. Templates with literal text
produce strings. A missing or null parent value is passed as null.

After reading and filtering the REST response, rusuna groups identical argument tuples
for each selected relationship alias. It sends one HTTP request for every batch of up to
100 distinct tuples, with one aliased remote root field per tuple. The relationship is
visible when both the REST response field and the remote query field are visible to the
role. Remote errors use `extensions.code` `remote-schema-error` at the relationship's
response path.

A `@table` type can use `@rest` to fetch a field using its parent row.

```graphql
type Customer @table(name: "customer") {
  id: Int!
  creditScore: CreditScore
    @rest(source: "scoring", path: "/scores/{{id}}", roles: ["user"])
  batchedCreditScore: CreditScore
    @rest(source: "scoring", path: "/scores", query: {id: "{{id}}"},
          batch: {query: "id", key: "id", max_size: 50}, roles: ["user"])
}

type CreditScore {
  id: ID!
  score: Int!
}
```

Use the GraphQL names of the table's scalar columns in parent markers. The role
must be able to select those columns. Rusuna projects the columns internally when
the client selects the field, then sends one GET per distinct tuple of column
values, at most 100 per field and operation. An operation that needs more requests fails for
that field with `validation-failed` before any of them is sent; change the bound with
`RestSource::max_fan_out` or `SoapSource::max_fan_out`, or declare `batch`. The field also
works inside the `returning` of the last root field of a mutation, where the requests follow
the commit. A subscription selecting a
table-to-REST field fails at startup.

With `batch`, place the single parent column marker in the query parameter named
by `batch.query`. Each request takes up to `max_size` parent rows from the SQL
result and repeats that parameter (`?id=1&id=2`). The response, after applying
`result`, must be an array of objects. Each object's `batch.key` value matches the
parent column value. Response order is arbitrary. A missing key returns null
with `not_found: null` and a response error otherwise. Null parent values are omitted
from the query parameters and resolve to null. The source's concurrency limit
applies to individual requests and batches.

`admin` can see every REST field. Other roles see fields that list their role and the
reachable types. `schema expand-sdl` preserves REST directives and `query compile-sql`
returns `Error::RestField` for REST roots. Upstream errors use `rest-source-error` with
an HTTP status or a reason. `not_found: null` maps HTTP 404 to null on nullable fields.
A saved GraphQL operation served by `rusuna_server::routes::rest` returns HTTP 502 for a
`rest-source-error`.

## REST subscriptions

Give a GET query field `subscribe: true` to expose the same field, arguments,
and role permissions on the subscription root. For example:

```graphql
type Query {
  invoices: [Invoice!]! @rest(source: "api", path: "/invoices", filter: true, subscribe: true)
}

type Invoice {
  id: ID!
  total: Float!
}
```

```graphql
subscription {
  invoices(where: {total: {_gt: 0}}) { id total }
}
```

The subscription sends the initial result and polls at `RestSource::poll_interval`
(default 1 second, at least 10 milliseconds). Subscriptions on the same source with matching URLs, headers,
and arguments share the GET request. Each subscriber receives changes to its
selected result after filtering and permissions. REST-to-REST fields and
`@remote_relation` fields resolve on every poll. Selecting a REST-to-table
relationship or a table-to-REST field fails at subscription startup.
