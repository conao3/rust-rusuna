# Values and generated SQL

## Schema and selection values

The lower-level `Schema::new(tables: Vec<Table>, roots: Vec<RootField>)` returns `Result<Schema, Error>` and declares root fields explicitly. `Schema::compile_selection(&Selection, &Session)` invokes the Lean core directly; typed text compilation requires `Schema::from_sdl`.
`RootField::new(field, target, RootKind::List | RootKind::Aggregate)` targets a table's
GraphQL type name. `RootField::body` replaces the rows of the root with a function call
(see Functions). `Table::name` is the row's `__typename`; it is independent of the root
field and SQL table names. Each `Relation` declares its field, target, column mapping and
`Kind::Object`, `Kind::Array` or `Kind::Aggregate`. Declare an aggregate relationship as a
separate field, for example `articles_aggregate`.

A `Selection` has public `alias`, `name`, `filter: Option<Filter>`,
`order_by: Vec<Order>`, `limit: Option<u64>`, `offset: Option<u64>`,
`fields: Vec<Selection>`, `mutation: Option<MutationArguments>`,
`primary_key: Option<(String, Vec<(String, Value)>)>` and `arguments: Vec<(String, Value)>`
(the arguments of a native query or function root, in declared order). Its builders are
`alias`, `filter`, `order_by`, `limit`, `offset`, `field` and `argument`. `filter` sets the entire expression; combine predicates explicitly:

```rust
use rusuna::{Comparison, Filter, Selection, Value};

let query = Selection::new("article")
    .filter(Filter::And(vec![
        Filter::compare("id", Comparison::Gt, Value::Int(2)),
        Filter::Relation {
            field: "author".into(),
            filter: Box::new(Filter::eq("name", Value::Text("Ada".into()))),
        },
    ]))
    .field(Selection::new("id"));
```

The recursive filter variants, in document order, are:

```rust
pub enum Filter {
    Compare { field: String, op: Comparison, value: Value },
    In { field: String, negated: bool, values: Vec<Value> },
    IsNull { field: String, value: bool },
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    Relation { field: String, filter: Box<Filter> },
}
```

`Comparison` is `Eq`, `Neq`, `Gt`, `Gte`, `Lt`, `Lte`, `Like`, `Nlike`, `Ilike` or
`Nilike`. `Direction` is `Asc`, `AscNullsFirst`, `AscNullsLast`, `Desc`,
`DescNullsFirst` or `DescNullsLast`; the defaults are nulls last for ascending and nulls
first for descending.

`Value` is `Int(i64)`, `Float(f64)`, `Text(String)`, `Bool(bool)` or `Null`. Lean stores
float bits as `UInt64`, preserving decidable equality and finite values exactly.
Comparisons reject null, including null membership elements, as in
[Hasura v2](https://hasura.io/docs/2.0/queries/postgres/filters/index/).
Nonfinite floats are rejected. Test nullness with `Filter::IsNull`. The lower-level schema has no column SQL types. SDL compilation checks values and aggregate operators against GraphQL types; callers of `compile_selection` supply compatible values themselves.

Aggregate roots and relationships use ordinary selections for
`aggregate { count sum { column } avg { column } min { column } max { column } }` and
`nodes { fields }`, including aliases and multiple selections of nodes. `count` takes no
arguments. Aggregate containers take the same filter, ordering, limit and offset as
lists; their `aggregate` and `nodes` children take no arguments.

Selections have at most `MAX_FIELDS` (1000) fields. Relations are bounded by `MAX_DEPTH`
(32); aggregate selection wrappers also count toward nesting, with three extra wrapper
levels allowed. Filters have at most `MAX_FILTER_DEPTH` (32) edges from the root,
1000 children per boolean expression and `MAX_IN_VALUES` (1000) membership elements.
Rust bounds recursive conversion before entering Lean, and Lean checks the limits too.
Tests exercise the accepted boundaries on a 2 MiB stack, including 32 relationship
levels plus 32 `EXISTS` levels and a maximum-depth 1000-term permission (65,001 parameters).

## The generated SQL

- One statement per root field. PostgreSQL builds the JSON with `row_to_json` and
  `json_agg`.
- An object relationship and an array relationship with a `limit` or `offset` are read by a
  `LEFT JOIN LATERAL` subquery per parent row.
- An array relationship without a `limit` or `offset` whose parents are read as a set is read once:
  its rows are restricted to the parent rows with `IN`, aggregated by the parent key, and
  joined to the parents.
- A role's permission `limit` becomes the `LIMIT` of a list root or an array relationship,
  which is then read like one with a query `limit`. A bounded `nodes` list takes the first
  rows of the ordered aggregate: `array_to_json((array_agg(… ORDER BY …))[1:n])`.
- A native query is read as `(<statement>) AS "s"`, with each `{{name}}` replaced by a
  parameter.
- A function is read as `"schema"."name"("argument" => $n, …) AS "s"`.
- Comparison values are statement parameters, including each element of `_in` and `_nin`.
  `limit` and `offset` are non-negative integers written into the statement. `_is_null`
  selects `IS NULL` or `IS NOT NULL`. Empty `_in` is false and empty `_nin` is true.
- Every identifier is double-quoted, with the quotes inside it doubled. Row type names
  are single-quoted literals with doubled quotes; use PostgreSQL
  `standard_conforming_strings = on`.
- Relationship predicates become correlated `EXISTS` subqueries, including all columns
  of a composite relationship. Empty `_and` is true and empty `_or` is false.
- Aggregates share the filtered, ordered and paginated row set with `nodes`. Only the
  selected aggregate functions are emitted. Empty sets have count 0, null metrics and
  empty nodes. Unlimited aggregate relationships use the same parent-set restriction
  and grouping as list relationships.

`tests/fixtures/expected/` holds the statements for the queries of
`tests/fixtures/queries/`.
