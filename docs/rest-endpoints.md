# REST endpoints

`rusuna_server::routes::rest` serves named GraphQL documents as REST routes, like Hasura's RESTified
endpoints. Each endpoint binds one query or mutation to a URL pattern and HTTP methods,
and runs it on the same role schemas, sessions, permissions and transactions as the
GraphQL route.

```rust
use rusuna_server::routes::{Endpoint, RestMethod};

let rest = rusuna_server::routes::rest(
    schemas.clone(),
    vec![
        Endpoint::new(
            "article",
            "/api/rest/articles/:id",
            [RestMethod::Get],
            "query Article($id: Int!) { article_by_pk(id: $id) { id title author { name } } }",
        ),
        Endpoint::new(
            "create_article",
            "/api/rest/articles",
            [RestMethod::Post],
            "mutation Create($title: String!) { insert_article_one(object: {title: $title}) { id } }",
        ),
    ],
    |parts: &axum::http::request::Parts| {
        let session = authenticate(&parts.headers);
        async move { session }
    },
)
.await?;
let app = axum::Router::new().route("/api/graphql", graphql_route).merge(rest);
```

`rest(HashMap<String, dynamic::Schema>, Vec<Endpoint>, session)` returns an
`axum::Router` or an `EndpointError { endpoint, message }`. The session function is the
one of `graphql`. `Endpoint::new(name, url, methods, query)` takes a distinct name, a
path whose segments `:name` bind the GraphQL variable `name`, the methods `Get`, `Post`,
`Put`, `Patch` and `Delete`, and a document with exactly one query or mutation operation.
`Endpoint` also deserializes from JSON, so endpoints can live in a file beside the SDL:

```json
[{"Name": "article", "Url": "/api/rest/articles/:id", "Methods": ["GET"],
  "Query": "query Article($id: Int!) { article_by_pk(id: $id) { id title } }"}]
```

**Building.** `rest` validates every document against the schema of every role, without
running a resolver: it executes the document in async-graphql's introspection-only mode,
which validates it and answers each field with null. A role whose schema rejects the
document, for example because a root field or column is hidden from it, can't call the
endpoint. It is an error when no role can, when the document is a subscription or has
other than one operation, when a URL variable isn't a variable of the operation or has a
list type, when two endpoints serve the same method at the same pattern, and when two
patterns differ only in variable names. Variables that the request must supply aren't
required at this point.

**Variables.** A request builds the variables from 3 places; a later one replaces an
earlier one of the same name:

1. the JSON object of the body, for every method except `GET`, passed as is;
2. the query string;
3. the path variables.

Values from the path and the query string are text, converted by the variable's declared
type: `Int` and `Float` read a JSON number, `Boolean` reads `true` or `false`, and a bare
flag (`?published`) is `true`; an empty value of a nullable variable is null; every other
type (`String`, `ID`, `DateTime`, enums) is the text as a string. A list-typed variable
can't come from the path or the query string. A name that isn't a variable of the
operation is an error. Omitted variables take their defaults, and omitted nullable ones
are null, as in the GraphQL route.

**Responses.** A success is status 200 with the `data` object of the GraphQL response as
the body, for example `{"article_by_pk": {"id": 1, "title": "…"}}`. A failure is a JSON
body with `errors` (and `data`), each error with `extensions.code` where one applies:

| Status | When |
|---|---|
| 400 `bad-request` | The body isn't a JSON object, a path or query value doesn't fit its type, or a name isn't a variable. |
| 400 | async-graphql rejects a variable value, `validation-failed`, `data-exception`, `constraint-violation` and `permission-error` (a violated insert or update check). |
| 403 `access-denied` | The session's role has no schema or can't call the endpoint. |
| 404, 405 | axum: no pattern matches, or the pattern has no endpoint for the method. |
| 500 `unexpected` | Another database error. |
| 502 `remote-schema-error` | A remote schema failed or answered with errors. |

Hasura's RESTified endpoints are declared in metadata and use a query collection; rusuna
takes them in Rust or JSON. rusuna rejects an endpoint at build time instead of at the
first request, and its error bodies are GraphQL error lists. Caching (`@cached`) and the
OpenAPI export are outside this crate.
