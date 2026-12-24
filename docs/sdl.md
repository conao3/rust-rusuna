# Mapping SDL

```graphql
scalar DateTime

type Author @table(name: "author", schema: "public") {
  id: Int!
  name: String!
}
type Comment @table(name: "comment") {
  id: Int!
  body: String!
}
type Article @table(name: "article") {
  id: Int!
  title: String!
  publishedAt: DateTime! @column(name: "published_at")
  author: Author! @relation(columns: ["author_id"], references: ["id"])
  comments: [Comment!]! @relation(columns: ["id"], references: ["article_id"])
  commentsAggregate: Comment_aggregate! @aggregate(target: "Comment") @relation(columns: ["id"], references: ["article_id"])
}
type Query {
  articles: [Article!]! @list
  articleStats: Article_aggregate! @aggregate(target: "Article")
}
```

`@table(name: String!, schema: String, read_only: Boolean)` maps a row type to a SQL
table, view or materialized view; `schema` defaults to `public`. `read_only: true` (default
false) removes the type's mutation roots and their input types for every role, `admin`
included; a write permission on such a type is an error (see [Read permissions](permissions.md) and [Mutations](mutations.md)). Scalar fields use their own names as SQL columns, or
`@column(name: String!)`. `@relation(columns: [String!]!, references: [String!]!)` uses
SQL column names, including columns hidden from GraphQL. A list type selects an array
relationship; a named row type selects an object relationship. Both key lists must be
nonempty, distinct and equally long.

`@list` declares a list root. `@aggregate(target: String!)` requires the generated
non-list type `<target>_aggregate` and can be combined with `@relation` on row fields.
The generated aggregate types are referenced but not declared in the mapping SDL.
A `schema { query: Root }` definition selects a custom query root type.

`Schema::expanded_sdl(role)` returns deterministic SDL with `where`, `order_by`, `limit`
and `offset` arguments on list and aggregate fields. Object relationships have no
arguments. The output includes `<Type>_bool_exp`, `<Type>_order_by`, scalar comparison
inputs, `order_by`, and aggregate output types. The `Subscription` root repeats the
fields of the query root. This same expanded type graph validates query values and
aggregate operators. `tests/fixtures/schema.graphql` and
`tests/fixtures/schema.expanded.graphql` are checked for equality by `make check`.

Supported table scalars are `Int` (signed 32-bit GraphQL input), `Float`, `String`, `Boolean`,
`ID` and the declared string-valued `DateTime`. The database is responsible for validating
DateTime syntax and SQL column compatibility. REST and SOAP definitions may also declare
`enum` types, `input` objects and `scalar JSON`. Table types need at least one scalar
column. The row field names `_and`, `_or` and `_not` are reserved for filter operators.
The generated root types `Mutation` and `Subscription` can't share a name with a
declared type. Interfaces, unions, extensions, custom scalar coercion and custom
directives are outside this mapping format.

Queries support variables and defaults, aliases, named and inline fragments,
`@skip` and `@include`, Hasura v2 filters and ordering (single object or list), pagination,
aggregates and row `__typename`. Repeated compatible fields are merged in first-appearance
order. Conflicting fields, fragment cycles and introspection produce errors. A subscription
operation selects exactly one root field of the query root and compiles to the statement of
the same query. `__typename` on the query root and generated aggregate containers is
unsupported. A row selection emptied by conditional directives is rejected by the Lean
selection rules; a skipped root emits no statement.

Documents and variables are bounded to 1 MiB, document nesting to 128 levels and fragment
expansion to 100,000 visited selections, before the core's tighter selection limits.
The parser is [async-graphql-parser](https://docs.rs/async-graphql-parser/7.2.1/async_graphql_parser/)
7.2.1 with async-graphql-value 7.2.1. `Schema::roles()` lists `admin` and every role
named by a table read or write permission, a REST or SOAP type `@permission`, or a `@rest`
or `@soap` field's `roles` list.

## Views and materialized views

A view or a materialized view is mapped like a table, and reads it the same way:
relationships in both directions, filters, ordering, aggregates, read permissions and
subscriptions. rusuna doesn't read the database catalog, so it doesn't know that a
relation is a view; declare `read_only: true` for one that isn't updatable, which every
materialized view is. A simple view that PostgreSQL can update may stay writable.

```graphql
type author_stats @table(name: "author_stats", read_only: true) @primary_key(columns: ["author_id"])
  @permission(role: "user", columns: ["author_id", "articles"], where: {}) {
  author_id: Int!
  articles: Int!
  author: author! @relation(columns: ["author_id"], references: ["id"])
}
```

- A view has no primary key in PostgreSQL. Without `@primary_key` it has no `<t>_by_pk`
  root; with one, it has the `<t>_by_pk` query and subscription root, which reads the row
  whose declared columns equal the arguments. The declaration is the caller's promise that
  these columns are unique.
- A read-only type has no `insert_<t>`, `update_<t>`, `delete_<t>` or `_by_pk` mutation
  roots and none of their input types (`<t>_insert_input`, `<t>_on_conflict`, …).
  `Schema::compile_mutation` on it returns `Error::ReadOnly`.
- A subscription to a materialized view sends a new result after `REFRESH MATERIALIZED
  VIEW` changes it; changes of its base tables don't reach it before.

The lower-level API sets `Table::read_only` (`Table::new(…).read_only()`).

## Native queries

A type declared with `@native_query` reads its rows from a SELECT statement written in the
SDL, like Hasura's native queries:

```graphql
type article_search @native_query(
  sql: "SELECT a.id, a.author_id, a.title FROM article AS a WHERE a.id >= {{min_id}} AND a.title LIKE {{pattern}}",
  arguments: {min_id: "Int!", pattern: "String"})
  @permission(role: "user", columns: ["id", "title"], where: {author_id: {_eq: "$user_id"}}) {
  id: Int!
  author_id: Int!
  title: String!
  author: author! @relation(columns: ["author_id"], references: ["id"])
}
type author_stats @native_query(sql: "SELECT author_id, count(*)::int AS articles FROM article GROUP BY author_id") {
  author_id: Int!
  articles: Int!
}
type Query {
  article_search: [article_search!]! @list
  article_search_aggregate: article_search_aggregate! @aggregate(target: "article_search")
}
```

```graphql
{ article_search(min_id: 3, pattern: "title%", where: {id: {_lt: 10}}, order_by: {id: desc}, limit: 5) { id title author { name } } }
```

- `@native_query(sql: String!, arguments: {name: "Scalar" | "Scalar!", …})` replaces
  `@table`; the type takes no `@primary_key`. Columns map to the statement's result columns.
  The type is read-only: it has no mutation roots, and write permissions on it are errors.
- `{{name}}` in the statement stands for the argument `name`. Each occurrence becomes a
  statement parameter `$n`, in the order of the occurrences; no value is written into the SQL
  text. PostgreSQL infers the type of each parameter from its context; write a cast
  (`{{since}}::timestamptz`) where the context doesn't decide it.
- The list and aggregate root fields of the type take the declared arguments before `where`,
  `order_by`, `limit` and `offset`; a non-null argument is required and an omitted nullable one
  is `null`. Argument names are GraphQL names other than `where`, `order_by`, `limit` and
  `offset`.
- The statement is embedded as `FROM (<statement>) AS "s"`, so filters, ordering, pagination,
  aggregates, relationships, read permissions (row conditions, columns and `limit`),
  subscriptions, the async-graphql schema and REST endpoints work as on a table.
- Relationships from a native query type to tables and to other native query types work in
  every direction rusuna supports for tables. A relationship to a native query type, and a
  relationship predicate in `where` or in a permission, need a type without arguments:
  arguments are given on root fields only, and the SDL rejects a relationship to a type with
  arguments.
- The statement is trusted input of the schema author, like the rest of the SDL. rusuna doesn't
  parse it beyond its quotes: it must be one statement without `;`, `$`, comments or
  backslashes, with `{{` only outside quoted text, so that the subscription multiplexer can
  read the placeholders of the compiled statement.

The lower-level API builds such a type with `Table::statement(name, sql, arguments)`, which
sets `Table::body` to `Body::Statement { parts, arguments }` (`Schema::new` checks a hand-built
`Body::Statement` by the same rules); a `Selection` passes the root
arguments with `Selection::argument(name, value)` in the declared order.

## Functions

A PostgreSQL function that returns `SETOF` a table's rows or `TABLE(...)` becomes a root field
with arguments, like Hasura's custom SQL functions on the query side:

```sql
CREATE FUNCTION search_articles(search text, since_id int) RETURNS SETOF article
  LANGUAGE sql STABLE AS $$ SELECT * FROM article WHERE title LIKE search AND id >= since_id $$;
CREATE FUNCTION author_totals(min_articles int) RETURNS TABLE(author_id int, articles int)
  LANGUAGE sql STABLE AS $$ SELECT author_id, count(*)::int FROM article GROUP BY author_id HAVING count(*) >= min_articles $$;
```

```graphql
type author_totals @function(name: "author_totals", arguments: {min_articles: "Int!"}) {
  author_id: Int!
  articles: Int!
  author: author! @relation(columns: ["author_id"], references: ["id"])
}
type Query {
  search_articles: [article!]! @list @function(name: "search_articles", arguments: {search: "String!", since_id: "Int"})
  search_articles_aggregate: article_aggregate! @aggregate(target: "article") @function(name: "search_articles", arguments: {search: "String!", since_id: "Int"})
  author_totals: [author_totals!]! @list
}
```

- `@function(name: String!, schema: String, arguments: {…})` on a root field with `@list` or
  `@aggregate` reads the rows of a `@table` type from the function: `SETOF <table>`. The rows
  keep the type's relationships and read permissions (row condition, columns and `limit`),
  and a role sees the root field when it may read the type.
- `@function(…)` on a type, in place of `@table`, declares the row type of a function that
  returns `TABLE(...)`; its fields map to the result columns. Such a type is read-only, like
  a native query type, and takes its own `@permission`.
- `schema` defaults to `public`. The function name is quoted as an identifier. The
  arguments are passed by name in their declared order, `"public"."search_articles"("search"
  => $1, "since_id" => $2)`; the names must be the function's parameter names. An omitted
  nullable argument is passed as `null`, so PostgreSQL parameter defaults don't apply.
- Root fields take the arguments as native query roots do. Relationships to a function type
  and relationship predicates on it need a function without arguments.

Outside this feature: volatile functions as mutation roots, computed fields (functions of a
row exposed as fields of its type), function permissions separate from the permissions of
the returned type, and session arguments.

The lower-level API sets `RootField::body(Body::Function { schema, name, arguments })` for a
`SETOF` function and builds a `TABLE(...)` type with `Table::function(name, schema, function,
arguments)`.
