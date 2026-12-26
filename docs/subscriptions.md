# Subscriptions

```rust
let subscriptions = rusuna_server::postgres::Subscriptions::new(
    pool.clone(),
    rusuna_server::postgres::SubscriptionOptions { interval: Duration::from_secs(1), batch_size: 100 },
);
let graphql = rusuna_server::graphql::Builder::new(schema.clone(), "user")
    .build()?
    .schema()
    .data(pool.clone())
    .data(subscriptions.clone())
    .finish()?;
```

To poll a REST query field, see [REST subscriptions](rest-sources.md#rest-subscriptions).

A PostgreSQL subscription root field has the name, arguments and selection of the query root field
of the same name (`<t>`, `<t>_aggregate`, `<t>_by_pk`). Subscribing sends the field's
current result, then a new result whenever it changes, like a Hasura v2 live query. The
statement is the one the query compiles to, so the role's read permissions (row
conditions and columns) apply to the subscription as they apply to the query, and the
permission theorems hold for it unchanged.

`rusuna_server::postgres::Subscriptions` polls the statements. Subscriptions with the same role and
the same SQL text form a group: `compile_erase` proves that inputs differing only in
values (variables and session values) compile to the same text, so these are the
subscriptions that differ in values only. Every `interval` (default 1 second) each
group runs one statement for up to `batch_size` (default 100) subscriptions, and sends a
subscription its result when it differs from the last result sent to it (JSON
equality). Subscribing runs the group's statement for the new subscription alone: its
result is the first result, sent at once, and an invalid value or a failing statement
fails that subscription without joining the group. The interval counts from the end of a
run, and one below 10 milliseconds counts as 10 milliseconds. When the statement of a batch fails, each subscription of the batch runs alone, so a
database error reaches only the subscriptions whose own statement fails; the group keeps
polling and sends a later success again. A group exists while it has subscriptions:
`complete`, a closed connection or dropping a `rusuna_server::postgres::Subscription` leaves the group,
and the last one leaving stops its runs. `Subscriptions::stats()` reports the groups,
subscriptions, runs and the statements of runs. `Subscriptions::new` panics when
`batch_size` is zero; `Subscriptions::try_new` returns the error. `WsOptions` limits the
subscriptions of a WebSocket connection and checks its session again
(see [axum routes](server.md#axum-routes)).

The statement of a group is `rusuna_server::postgres::Multiplexed`. It reads one `jsonb[]` parameter,
the parameters of each subscription as one JSON array, and runs the compiled statement
once per array in a `LEFT JOIN LATERAL` subquery. For the role `user` of
`tests/fixtures/permissions.graphql` and
`subscription($min: Int!) { article(where: {id: {_gte: $min}}, order_by: {id: asc}) { id title } }`:

```sql
SELECT "__rusuna_subscription"."id", "__rusuna_result"."value" FROM unnest($1::jsonb[]) WITH ORDINALITY AS "__rusuna_subscription"("args", "id") LEFT JOIN LATERAL (WITH "r0" AS ( SELECT "s".* FROM "public"."article" AS "s" WHERE true AND ( ( true AND ( "s"."id" >= (("__rusuna_subscription"."args"->>0)::int4) ) AND ( "s"."author_id" = (("__rusuna_subscription"."args"->>1)::int4) ) ) ) ORDER BY "s"."id" ASC NULLS LAST ) SELECT coalesce(json_agg( row_to_json((SELECT "%" FROM (SELECT "t0"."id" AS "id" , "t0"."title" AS "title" ) AS "%")) ORDER BY "t0"."id" ASC NULLS LAST ), '[]') FROM "r0" AS "t0") AS "__rusuna_result"("value") ON true ORDER BY "__rusuna_subscription"."id"
```

with one array per subscription, `["2","3"]` for `$min = 2` and `user_id = 3`. Each
placeholder `$k` of the compiled statement becomes element `k - 1` of the array, cast to
the type PostgreSQL infers for `$k` when `Multiplexed::prepare` prepares the compiled
statement. The values are written as text in the form `rusuna_server::postgres::fetch` would send:
integers and floats in decimal (`float4` values rounded to `f32` first), date and time
values as the microsecond `fetch` binds, in ISO 8601 with years past 9999 written in
full and `BC` for years before 1. The types are those `fetch` binds; another inferred type
makes `prepare` fail. The rewrite copies single-quoted literals and double-quoted identifiers
unchanged and requires the placeholders outside them to be exactly `$1` to `$n` in order,
which `placeholders_numbered` proves for every compiled statement.

On the benchmark data (`bench/seed.sql`), the statement of
`article(where: {title: {_like: $t}}, order_by: {id: asc}) { id title comments { body } author { name } }`
for 100 subscriptions with different `user_id` values executed in 98 to 107 ms
(`EXPLAIN ANALYZE`, 7 runs each under `plan_cache_mode = auto` and `force_generic_plan`).
The 100 single statements under a generic plan took 112 ms in total by `psql`'s `\timing`,
round trips on a Unix socket included. A per-row argument in the lateral subquery uses the
index on `article.author_id` as a parameter would.

Differences from Hasura v2 live queries:

- Hasura groups the subscriptions with equal variables and session values into cohorts and
  runs the statement once per cohort; rusuna runs it once per subscription, and compares
  results per subscription.
- Hasura compares hashes of the results; rusuna compares the JSON values it keeps for each
  subscription.
- The `subscription_root` of Hasura also has `<t>_stream` fields (streaming subscriptions);
  rusuna has none.
- Hasura sends the first result from the next poll; rusuna runs the statement for the new
  subscription when it subscribes.

Lists without `order_by` follow PostgreSQL's row order, which can differ between runs
and then sends a result with the same rows in another order.
