# Results and speed

`make check` compares, on a small data set, the result of every statement rusuna generates
for `tests/fixtures/queries/` with the result of the statement Hasura v2.51.6 generates
for the same query (`tests/fixtures/hasura/`).

`make bench` loads 10,000 authors, 200,000 articles and 1,000,000 comments and runs, on
one connection, the statement of rusuna, of [viat-gql](https://crates.io/crates/viat-gql)
1.0.1, of Hasura v2.51.6 and a hand-written one in turn, 15 times each. Milliseconds on a
6-core x86-64 Linux machine with PostgreSQL 17.12, median (minimum to maximum):

| Query | rusuna | viat-gql | Hasura | hand-written |
|---|---|---|---|---|
| A: 20 articles, their author and 5 comments each | 0.5 (0.4–2.2) | 0.5 (0.4–1.0) | 0.6 (0.5–1.0) | 0.5 (0.4–0.9) |
| B: 50,000 articles and their author | 137.9 (115.9–185.4) | 196.0 (177.7–259.6) | 136.8 (118.0–154.5) | 172.8 (157.0–246.6) |
| C: 2,000 authors, all their articles and all their comments | 601.5 (509.3–778.6) | 646.8 (579.8–713.5) | 679.3 (602.4–765.3) | 637.2 (551.6–740.0) |

All 3 speed goals pass in this run. Compiling these GraphQL documents, including parsing
and type checking, takes 93 to 158 µs.
All four implementations return equal results on the benchmark data. The differential
test covers 43 admin queries and 19 permission queries, including empty results, nested
aggregates, custom root names, nullable columns, composite relationship predicates and
every supported comparison. Ten rejected role queries are fixtures too. The permission
fixtures use two roles and session IDs 1 and 3, covering roots, object and array
relationships, set and lateral aggregation, and nested `EXISTS`. Each captured Hasura
statement was also compared with its role-bearing HTTP response. The exported metadata
is in `tests/fixtures/permissions/metadata.json`.

With role `user` and `user_id = 3`, the same benchmark measures A at 1.0 ms (0.6–4.4),
B at 0.2 ms (0.2–0.6), and C at 4.2 ms (3.8–6.8), 15 runs each. These smaller result
sets also match Hasura.

The same comparisons run over HTTP in `crates/rusuna-http-tests`: an axum server built
with `rusuna_server::routes`, one async-graphql schema per role and hand-written `viewer` and
`article.wordCount` fields answers all 43 admin queries and 19 permission queries with
the `data` of the Hasura statements, and all 64 mutation fixtures with Hasura's
responses and table states, including 7 permission-check violations with Hasura's message
and code, and the multi-root mutations. Further tests cover a failing third root field
that rolls back the first two, variables with defaults, omitted variables, enum and
`on_conflict` inputs as variables, repeated mutation response keys, fragments and
`@skip`, hidden types and root fields per role, and introspection against the expanded
SDL of 12 role and schema pairs. `crates/rusuna-server/tests/types.rs` binds every supported
parameter type and checks the mutation transaction without async-graphql.

`crates/rusuna-http-tests/tests/views.rs` maps a view and a materialized view
(`tests/fixtures/views.sql` and `views.graphql`): relationships from and to them, nested
and root aggregates and `<t>_by_pk` on the materialized view return the rows of the views;
a role sees only the rows and columns its permissions grant on them; and introspection, the
expanded SDL, a mutation request and `compile_mutation` show that read-only types have no
mutation. A subscription to the view receives the change of a base table, and one to the
materialized view receives the change after `REFRESH MATERIALIZED VIEW`.

`crates/rusuna-http-tests/tests/rest.rs` serves five endpoints over the mutation fixtures.
A `GET` with a path variable, one with query-string values (a number, a bare Boolean flag
and a percent-encoded string), a `POST` with a JSON body and a `PATCH` and `PUT` that mix
the path with the query string or the body each answer the `data` of the same document
sent to the GraphQL route, for `admin` and for `user` with the presets and row conditions
of its permissions; a path variable replaces a body value of the same name. Values that don't
fit their types, unknown names, bodies that aren't JSON objects, missing required
variables and a violated insert check answer 400 and change no row; roles whose schema
rejects the document answer 403. Building the routes runs no resolver, even for a
mutation, and rejects subscriptions, unknown fields, unbound URL variables, documents with
two operations, invalid patterns and conflicting endpoints.

`crates/rusuna-http-tests/tests/remote.rs` serves a weather GraphQL server (axum and an
async-graphql dynamic schema) on `127.0.0.1:0` inside the test, and adds it to the schemas
of `tests/fixtures/permissions.graphql`. One request selects rusuna and remote root fields
with variables, a fragment, an alias and an enum argument; the remote part equals the
server's own answer. A mutation updates a table and the remote server in one operation;
when the remote field fails, the table write is rolled back and later remote fields don't
run, and repeated remote response keys are rejected. Introspection lists the remote
types, descriptions, enum values and input defaults for `admin` and `user` and nothing for
`reviewer`, which can't select the fields. Fixed and forwarded headers reach the server
and other client headers don't; a remote error, an unreachable server and introspecting
it are errors, whose details only roles that may see internal errors receive. Same-named types or root fields, interfaces, unions,
undefined types, invalid SDL and a missing SDL fail `build`; with prefixes, a renamed
input object and enum argument are forwarded under the remote names, one request per
remote root field. Enum values come back from nested and root remote fields, and an
omitted nullable variable leaves the remote argument default in effect. A REST endpoint
over an unreachable remote answers 502. Schemas built from introspection and from SDL
answer queries and introspection alike.

The subscription tests in `crates/rusuna-http-tests/tests/subscriptions.rs` run over
WebSocket. A subscription receives its first result, then the results changed by a
mutation through rusuna and by plain SQL, and nothing after a write that leaves its result
unchanged or that touches rows its role and session can't read. 100 subscriptions with
four `user_id` values and seven variable values form one group; each receives the result
of its own session and variables, and `pg_stat_statements` counts exactly one statement per
run of the group, with the update as the only other statement. `<t>_by_pk` goes from null
to the inserted row and `<t>_aggregate` counts it. 101 subscriptions take two
statements per run; another role or another statement makes another group; `complete`
and a closed connection leave the group, and an empty group stops running. A role without
read permission has no subscription field. The multiplexed statement of each of the 43
admin and 19 permission fixtures, run for several sessions under custom and generic
plans, returns the result of each single statement, and every supported parameter type
keeps its value. A subscription whose statement fails, at subscription or later, gets
the error alone while its group keeps sending the other results.

The event tests in `crates/rusuna-server/tests/events.rs` each create their own database.
Inserts, updates and deletes, each once through a rusuna mutation and once in plain SQL,
reach the handler with the right `old` and `new`; a rolled-back insert records no event;
update columns and operations select the changes that record events. A non-superuser
applies the migration, a role with only `INSERT` on the table records an event without
reading `rusuna`, and a worker with the grants of
[Event triggers](events.md) delivers it. A handler that fails twice
gets its third attempt, each one at least the retry interval after the previous; a webhook
served by an axum server in the test answers 503 twice and 200 once and receives the
payload, the header and `delivery_info` each time. An error, a timeout and a panic each
fail an attempt; after the retry limit the event is `failed` and ten more polls try
nothing, until `redeliver`. Two workers deliver 200 events, each exactly once. A worker
aborted during a delivery leaves the event to another worker, which claims it only after
the lease has expired on an injected clock. Two workers record one event per cron
occurrence on an injected clock; a starting worker records the missed occurrences within
the tolerance and skips older ones; a scheduled event waits for its time and a
rolled-back one isn't recorded. Shutdown waits for a delivery in progress; the migration
applies twice and replaces a changed trigger; `cleanup` keeps the latest cron
occurrence. Time-dependent tests move an injected clock and wait on the poll counters of
`Worker::monitor()`, never on a fixed sleep; the retry test only bounds the interval from
below. `crates/rusuna-cli/tests` compares the generated migration with
`crates/rusuna-cli/tests/fixtures/events.sql`.
