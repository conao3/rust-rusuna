# Mutations and primary keys

```graphql
type article @table(name: "article") @primary_key(columns: ["id"])
  @permission(role: "user", columns: ["id", "author_id", "title", "score"], where: {})
  @insert_permission(role: "user", columns: ["id", "title", "score"],
    check: {score: {_gte: 0}}, set: {author_id: "$user_id"})
  @update_permission(role: "user", columns: ["title", "score"],
    where: {author_id: {_eq: "$user_id"}}, check: {score: {_gte: 0}})
  @delete_permission(role: "user", where: {author_id: {_eq: "$user_id"}}) {
  id: Int!
  author_id: Int!
  title: String!
  score: Int!
}
type Query { article: [article!]! @list }
```

`@primary_key(columns: [String!]!, constraint: String)` declares scalar GraphQL field
names, including composite keys. `constraint` defaults to the SQL table name followed
by `_pkey`. The declaration must match the database primary key. The generated query
field `<Type>_by_pk` takes each key as a required named argument and returns a row or null.

The generated `Mutation` root exposes the following fields for each table type `t`:

| Field | Arguments | Result |
|---|---|---|
| `insert_<t>` | `objects`, optional `on_conflict` | `affected_rows`, `returning` |
| `insert_<t>_one` | `object`, optional `on_conflict` | row or null |
| `update_<t>` | required `where`, optional `_set`, `_inc` | `affected_rows`, `returning` |
| `update_<t>_by_pk` | required `pk_columns`, optional `_set`, `_inc` | row or null |
| `delete_<t>` | required `where` | `affected_rows`, `returning` |
| `delete_<t>_by_pk` | each primary-key column | row or null |

The `_by_pk` fields require a primary-key declaration. `on_conflict` takes the declared
primary-key `constraint`, required `update_columns` and optional `where`. An empty
`update_columns` list means `DO NOTHING`. Conflict updates apply the update permission,
its presets, its row condition and its post-update check; inserted rows use the insert
check. Omitted insert fields use database defaults, including all of them for an empty object. Explicit null stays null. `_inc`
accepts numeric columns, and a column can't occur in both `_set` and `_inc`.

Write directives are repeatable once per role and operation. Insert requires `columns`
and `check`; update requires `columns`, `where` and `check`; delete requires `where`.
Insert and update accept a `set` object of column presets. Presets use the same scalar
literal and session-reference syntax as read permissions. Preset columns are excluded
from user inputs even when listed in `columns`. The reserved `admin` role is unrestricted.
Each field of a writable type maps to its own SQL column, and a permission presets a field
at most once; `Error::DuplicateColumn` and `Error::DuplicatePreset` report the others.
A `read_only: true` type can map several fields to one column.
An operation without a role permission is absent from that role's schema. Row-returning
single-row operations require select permission; bulk operations can return only
`affected_rows` for a role with write permission alone.

`returning` supports the same row selections, relationships and relationship aggregates
as queries. Its top-level rows have select column restrictions but no select row filter.
Related scans receive their select row conditions. When a relationship returns to the
modified table, it reads the post-operation rows through a CTE combining changed rows
with unaffected snapshot rows. This preserves Hasura's returning semantics within one
statement; an ordinary read of the physical table inside a data-modifying CTE would
observe the pre-operation snapshot.

```graphql
mutation {
  first: insert_article_one(object: {id: 10, title: "Draft", score: 0}) { id }
  second: update_article_by_pk(pk_columns: {id: 10}, _inc: {score: 1}) { id score }
}
```

`Schema::compile` and `rusuna query compile-sql` accept query and mutation documents.
They return one `CompiledField` per root field in document order. **The caller must execute
all fields of a mutation, in order, on one transaction and roll it back if any field
fails.** The `rusuna` crate compiles statements; `rusuna_server::postgres::execute` and the
async-graphql parts open the connection and the transaction.
The lower-level API is `Schema::compile_mutation(&MutationArguments, &[Selection],
&Session)`. `Table::primary_key` and `Table::write_permissions` provide the equivalent
schema declarations for `Schema::new`.

An insert or update permission check is a `WriteCheck.abort` node in the plan. SQL
lowers it to `CAST(CASE WHEN <check> THEN '1' ELSE 'rusuna: permission check failed'
|| left(s.ctid::text, 0) END AS integer)` in `RETURNING`. The empty suffix depends on
the affected row, preventing constant folding from rejecting a zero-row operation
whose permission check is constant false. A violating row fails the whole statement, including
when only `affected_rows` is selected and under a generic prepared plan. Callers can
recognize this failure with `is_permission_check_error(sqlstate, message)`, which checks
`PERMISSION_CHECK_SQLSTATE` (`22P02`) and `PERMISSION_CHECK_MARKER`. A failed statement
leaves PostgreSQL's transaction aborted until rollback. Hasura reports a GraphQL
`permission-error`; rusuna exposes a PostgreSQL error so checking a separate result
column can't be forgotten.

Outside the mutation surface: nested relationship inserts, `update_<t>_many`, jsonb
operators such as `_append`, numeric operators other than `_inc`, and conflict constraints
other than the declared primary key. Conflict updates with primary-key presets are
rejected: the returning snapshot requires stable conflict keys. Ordinary updates can
change primary keys. SQL column types, database constraints, triggers
and defaults belong to the caller's database schema. The returning overlay covers
the explicit target table; it doesn't model trigger or cascade changes to other tables.
The overlay and the self-join that records original tuple identifiers are emitted only when
`returning` reads the modified table again through a relationship. The self-join matches
the declared primary-key columns, so under `READ COMMITTED` an update or delete applies to
a row that a concurrent transaction changed while the statement waited for its lock, and
`returning` observes the changed row once. An update or delete whose `returning` doesn't
read the modified table again follows PostgreSQL's ordinary re-check. Two cases remain:
when the concurrent transaction changes the row's primary key, the statement skips that
row; on a table without a primary-key declaration, the update self-join matches `ctid`
and skips a concurrently changed row, and a delete's returning relationships can still
include the deleted row's pre-change version.
