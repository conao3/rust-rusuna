# Read permissions

```graphql
type Article @table(name: "article")
  @permission(role: "user", columns: ["id", "title"],
              where: {author_id: {_eq: "$user_id"}}, allow_aggregations: true, limit: 20) {
  id: Int!
  title: String!
  author_id: Int!
}
type Query {
  articles: [Article!]! @list
  articleStats: Article_aggregate! @aggregate(target: "Article")
}
```

`@permission(role: String!, columns: [String!]!, where: <Type>_bool_exp!,
allow_aggregations: Boolean, limit: Int)` is repeatable, once per role per table. Column names are
GraphQL field names; an empty list grants no scalar columns. `allow_aggregations`
defaults to false. Filters use the same grammar as query filters, including relationships.
A scalar string `"$name"` reads a session variable; `"$$price"` is the literal `"$price"`.
Names after `$` contain letters, digits or underscores. `_is_null` takes a literal
Boolean, since it selects SQL syntax rather than a bound value. Membership lists can contain
individual session references; a session variable can't hold a list.

`limit` (a non-negative integer, 0 included) bounds the rows the role reads, as in Hasura
v2.51.6:

- A list root and an array relationship read at most `limit` rows: the query's own `limit`
  when it is smaller, `limit` otherwise. The query's `offset` applies before the bound.
- An aggregate root or aggregate relationship computes `aggregate` over the rows the query
  selects, with the query's `limit` and `offset` only. Its `nodes` list the first `limit` of
  those rows in the query's order.
- The `<t>_by_pk` root, object relationships, relationship predicates in `where` (`EXISTS`)
  and the top-level `returning` rows of a mutation aren't bounded. Array relationships and
  aggregate `nodes` inside `returning` are.

Which rows remain without `order_by` is up to PostgreSQL, as in Hasura.

```rust
let session = Session::new("user").variable("user_id", rusuna::Value::Int(3));
let fields = schema.compile("{ articles { id title } }", &json!({}), None, &session)?;
```

The caller constructs the role and session from its authentication result. rusuna doesn't
authenticate a request. `Session::from_json(role, &object)` accepts scalar JSON
values; missing referenced variables, null comparisons and nonfinite numbers are errors.
The text API also checks session types against the permission's scalar fields.
`admin` is reserved and unrestricted; it requires no permission definitions. Declaring
an `admin` permission in SDL is an error. Every other role sees only granted tables and
columns, including filters, ordering and aggregate operands. Hidden roots and relationships
produce the same unknown-field errors as absent fields. Join keys and columns used by
the permission itself need not be selectable. Object relationships become nullable in
that role's expanded SDL because their target row can be hidden.

Each user table scan receives its permission as a conjunct: roots, object and array
relationships, aggregates and `EXISTS`. User predicates are traversed in document order;
a scan's permission values follow its user predicate values, before child selections.
Both literal and session permission values become parameters through `Tok.param`.

A relationship inside a permission has an additional restriction. Hasura evaluates that
predicate without applying the target table's permission. To preserve its
result while ensuring every scan contains its role condition, rusuna requires the nested
predicate to already equal that condition or contain it as an immediate `_and` child.
For example, if Article requires `author_id = $user_id`, a Comment permission of
`{article: {author_id: {_eq: "$user_id"}}}` is supported. A different predicate on
Article that omits the condition is rejected with `InvalidPermission`, even if it would
imply it. This check uses the resolved expression after session binding; it
never searches the SQL text or expands permission cycles.

The lower-level API uses `Table.permissions: Vec<Permission>` and
`Permission { role, filter: Filter<Operand>, columns, allow_aggregations, limit }`, where
`Operand` is `Literal(Value)` or `Session(String)`. Permission filters have the same
32-edge, 1000-child and 1000-membership limits as query filters. Write permissions are
`Table::write_permissions` (see [Mutations](mutations.md)).

## Tables, REST and SOAP

`@permission` has the same form on a `@table` type and on a REST or SOAP response type,
with these differences:

| | `@table` | REST and SOAP response types |
|---|---|---|
| Condition | `where` | `where`; `filter` is an alias, and a directive takes one of them |
| Session variable | `"$name"` | `"$name"`, or `"X-Hasura-Name"` matched without regard to case |
| Session type check | against the compared field | against the compared field |
| `allow_aggregations` | declared | always allowed |
| Where it applies | every scan of the table, in SQL | the objects an `@rest` or `@soap` field returns, in memory |

An object embedded in the response of another object isn't filtered on its own. A schema in
which an object without `@permission` embeds a type that has one is therefore rejected when
it is loaded; declare `@permission` on the embedding type and list the embedded field in its
`columns` for the roles that may read it.
