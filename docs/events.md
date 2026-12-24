# Event triggers and cron triggers

`rusuna_server::events` calls your code when rows change and at the times of cron expressions.
A PostgreSQL row trigger records each change in a table; a worker inside your process
delivers the recorded events to async Rust handlers or webhooks, and retries failed
deliveries.

```rust
use rusuna_server::events::{
    Cause, CronTrigger, Event, EventTrigger, Events, Operation, Retry, Webhook, WorkerOptions,
};
use std::time::Duration;

let events = Events::new()
    .trigger(EventTrigger::new("article_created", "article").operations([Operation::Insert]))
    .trigger(
        EventTrigger::new("article_renamed", "article")
            .operations([Operation::Update])
            .columns(["title"]),
    )
    .cron(CronTrigger::new("nightly_report", "0 3 * * *", serde_json::json!({"kind": "daily"}))?)
    .handler("article_created", Retry::default(), |event: Event| async move {
        if let Cause::Row { new: Some(row), .. } = &event.cause {
            send_welcome_mail(&row["author_id"]).await?;
        }
        Ok(())
    })
    .webhook(
        "article_renamed",
        Retry { max_retries: 5, interval: Duration::from_secs(30), timeout: Duration::from_secs(10) },
        Webhook::new("https://search.example.com/reindex")?.header("authorization", &token)?,
    )
    .handler("nightly_report", Retry::default(), |_event: Event| async move { report().await });

events.migrate(&pool).await?;
let worker = events.worker(pool.clone(), WorkerOptions::default())?;
let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
let worker = tokio::spawn(worker.run(async { let _ = stopped.await; }));
// ... serve requests ...
let _ = stop.send(());
worker.await?;
```

## Declaring triggers and the migration

An `EventTrigger` names a trigger and declares its SQL table (`schema` defaults to
`public`), the operations that record an event (all 3 by default) and, for updates,
the SQL columns an update must change (`columns`; empty means every update). Trigger
names are 1 to 42 ASCII letters, digits, `_` or `-`. Declarations live in Rust, next to
the handlers. The same declaration has a JSON form with the keys `Name`, `Table`,
`Schema`, `Operations` (`"INSERT"`, `"UPDATE"`, `"DELETE"`) and `Columns`, which
`EventTrigger` deserializes with serde and the CLI reads:

```sh
rusuna events generate-migration --triggers file://events.json --output text > migrations/0005_events.sql
```

`rusuna_server::events::migration(&triggers)` (and `Events::migration`) returns the same SQL.
Add it to your own migrations, or apply it with `rusuna_server::events::migrate(&pool,
&triggers)` (`Events::migrate`), which runs it in one transaction under an advisory lock.
The script creates:

- the schema `rusuna` and the tables `rusuna.event_log` and `rusuna.event_invocation`
  (below), with `CREATE … IF NOT EXISTS`;
- the trigger function `rusuna.capture_event()` (`CREATE OR REPLACE FUNCTION`, PL/pgSQL,
  `SECURITY DEFINER` with a fixed `search_path`, owned by the role that applies the
  migration);
- one `AFTER … FOR EACH ROW` trigger `rusuna_event_<name>` per declaration
  (`CREATE OR REPLACE TRIGGER`), for example

```sql
CREATE OR REPLACE TRIGGER "rusuna_event_article_renamed" AFTER UPDATE OF "title" ON "public"."article" FOR EACH ROW EXECUTE FUNCTION rusuna.capture_event('article_renamed', 'title');
```

It uses only standard PostgreSQL: no extension and no superuser, so it runs on Amazon RDS
and Aurora. It requires PostgreSQL 14 or later (`CREATE OR REPLACE TRIGGER`;
`gen_random_uuid()` is built in from 13). The script has no transaction statements, so a
migration tool can wrap it in its own.

Privileges: the role that applies the migration needs `CREATE` on the database (for the
schema `rusuna`) and must own the tables that get triggers. The roles that write your
tables need no privilege on `rusuna`, since the function runs as its owner. The worker's
role needs

```sql
GRANT USAGE ON SCHEMA rusuna TO worker_role;
GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA rusuna TO worker_role;
```

(`INSERT` and `DELETE` for cron occurrences, `schedule`, `cleanup` and `cleanup_failed`).

The script is idempotent: applying it again changes nothing, and applying it with changed
declarations replaces the trigger of each declared name on its table. It drops the index
`rusuna.event_log_pending` if there is one: the claims use `event_log_due` on
`(trigger_name, coalesce(next_attempt_at, created_at))` of the pending events, so events
scheduled for later and events of names no worker delivers don't slow them down. Building
the index blocks writes to `rusuna.event_log`; on a large table, first create it with
`CREATE INDEX CONCURRENTLY` under the same name. The script doesn't drop triggers. When you remove a declaration or move it to another table, drop the old trigger
in your migration: `DROP TRIGGER IF EXISTS "rusuna_event_<name>" ON <table>;`. The table
layout belongs to this version of the crate.

The function writes `to_jsonb(OLD)` and `to_jsonb(NEW)`, keyed by SQL column names, and
sends `NOTIFY rusuna_events`. It runs in the transaction of the change, so every
`INSERT`, `UPDATE`, `DELETE` and `COPY` records its event, whether it came through rusuna,
another client or `psql`, and a rolled-back change records nothing. As with every
ordinary row trigger, `TRUNCATE` records nothing, and a session with
`session_replication_role = replica` (logical replication apply, some bulk loads)
records nothing. An update trigger with columns fires when the update
lists one of the columns (`UPDATE OF`) and one of their values changes (`IS DISTINCT FROM`
on the JSON values); a column changed only by another `BEFORE` trigger doesn't count.

## The event table

`rusuna.event_log` has one row per event:

| Column | Meaning |
|---|---|
| `id uuid` | `gen_random_uuid()`. |
| `kind text` | `row`, `cron` or `scheduled`. |
| `trigger_name text` | The trigger name; deliveries are looked up by it. |
| `schema_name`, `table_name text` | The changed table (row events). |
| `operation text` | `INSERT`, `UPDATE` or `DELETE` (row events). |
| `old`, `new jsonb` | The row before and after the change; null for an insert's `old` and a delete's `new`. |
| `payload jsonb` | The payload of a cron or scheduled event. |
| `scheduled_at timestamptz` | The occurrence of a cron event, the due time of a scheduled event. |
| `created_at timestamptz` | When the event was recorded (`now()` of the recording transaction). |
| `status text` | `pending`, `delivered` or `failed`. |
| `tries integer` | Attempts started. |
| `claim_token bigint` | Monotonic fencing token incremented on each claim and preserved across `redeliver`. |
| `next_attempt_at timestamptz` | When the next attempt is due; null means at once. |
| `locked_until timestamptz` | The lease of the current claim. |
| `completed_at timestamptz` | When the event became `delivered` or `failed`. |

`rusuna.event_invocation` keeps one row per recorded attempt: `event_id`, `attempt`,
`succeeded`, the HTTP `status` of a webhook, the `error` text (a handler's error, the first
1000 characters of a webhook's response, a timeout or a panic), `started_at` and
`finished_at`. Rows are deleted with their event.

## Delivery

`Events::handler(name, retry, f)` delivers the events of `name` to an async function
`Fn(Event) -> impl Future<Output = Result<(), HandlerError>>`. `Events::webhook(name,
retry, webhook)` sends them as an HTTP `POST` with `content-type: application/json` and the
headers of the `Webhook`; a 2xx status is a success. A name has one delivery. The client is
hyper 1 with rustls (the aws-lc-rs provider and the webpki root certificates), so it builds
with a C toolchain and without OpenSSL.

Enable both `graphql` and `events` to create an event destination with `source.webhook("/events")?`. Pass the returned
`Webhook` to `Events::webhook`. The path is appended to the source's base URL,
and the webhook inherits only the fixed headers configured with `source.header`.

`Event` has the event's `id`, `trigger`, `cause` (`Cause::Row { schema, table, op, old,
new }`, `Cause::Cron { scheduled_at }` or `Cause::Scheduled { scheduled_at }`), `payload`,
`created_at`, `attempt` (from 1) and `max_retries`. `Event::body()` is the JSON a webhook
receives. For a row event it has the shape of a Hasura v2 event trigger payload:

```json
{
  "id": "6c1f…",
  "created_at": "2026-01-01T00:00:00.000000Z",
  "trigger": {"name": "article_created"},
  "table": {"schema": "public", "name": "article"},
  "event": {"op": "INSERT", "data": {"old": null, "new": {"id": 100, "title": "Ships and software"}}},
  "delivery_info": {"max_retries": 0, "current_retry": 0}
}
```

A cron or scheduled event sends `{"id", "name", "scheduled_time", "payload"}`.

`Retry` sets per name the retries after the first attempt (`max_retries`, default 0), the
time between a failed attempt and the next one (`interval`, default 10 seconds) and the
time an attempt may take (`timeout`, default 60 seconds). An error, a handler panic, a
non-2xx status, a connection error or the timeout fails the attempt; at the timeout the
handler's future is dropped. An event whose attempts reach `max_retries + 1` without a
success stays in the table as `failed` and isn't tried again.
`rusuna_server::events::redeliver(executor, id)` makes a failed event pending again with its
attempts counted from zero.

**Delivery is at least once.** A handler or webhook can receive an event again: when the
worker stops after the delivery succeeded but before it recorded the result, or when an
attempt outlives its lease. Write handlers to be idempotent, for example keyed by
`Event::id`. Events are delivered concurrently and in no guaranteed order.

## The worker

`Events::worker(pool, options)` checks the definitions and returns a `Worker`;
`worker.run(shutdown)` is the future to spawn. Each poll records due cron occurrences, then
claims up to `concurrency` pending events of the names this worker delivers, oldest first:

```sql
… SELECT … FROM rusuna.event_log … WHERE status = 'pending' AND (next_attempt_at IS NULL OR next_attempt_at <= $now)
  AND (locked_until IS NULL OR locked_until <= $now) ORDER BY created_at, id LIMIT $n FOR UPDATE OF e SKIP LOCKED
```

and in the same statement increments `tries` and `claim_token` and sets `locked_until` to now plus the name's
`timeout` plus `WorkerOptions::lease_margin` (default 30 seconds). Deliveries run outside
that transaction, so no connection or lock is held while a handler runs. The result is
recorded only if `claim_token` still equals the claimed token and the event is pending, so a
claim that another worker has since taken over, even across `redeliver`, can't overwrite the newer result.

- **Several workers.** Workers in one process or in many claim different rows:
  `SKIP LOCKED` skips the rows another claim is taking, and a claimed row has a lease.
- **A worker that stops in the middle.** Aborting the worker's task drops its deliveries
  in progress; a crashed process loses them too. Their events stay pending with a lease.
  The interrupted attempt counts toward `max_retries + 1`: when the lease expires, another
  worker claims the event again if retries remain, or marks it `failed` if `tries` has
  exceeded `max_retries`.
- **Waiting.** A worker polls every `poll_interval` (default one second). With `listen`
  (default true) it also `LISTEN`s on `rusuna_events` and polls at once when the trigger
  function notifies. The listener (sqlx `PgListener`) keeps one connection of the pool for
  the worker's lifetime; size the pool for it. Polling alone is enough for correctness,
  including behind poolers that don't support `LISTEN`. When a poll fills
  every free slot, the worker polls again as soon as a delivery finishes.
- **Shutdown.** When the `shutdown` future completes, the worker stops claiming and
  waits for its deliveries in progress, at most their timeouts, to record their results.
- **Clock.** `Worker::clock(Arc<dyn Clock>)` replaces the system clock. The clock decides
  which events are due, the leases, the retry times and the cron occurrences, so tests
  move time without waiting. Events recorded by triggers have a null `next_attempt_at`,
  so they are due under any clock. A lease set by one worker is compared with the clock of
  the worker that claims next, so the clocks of hosts that share a database must agree
  within `lease_margin`.
- **Counters.** `Worker::monitor()` returns a handle whose `stats()` reports polls,
  claimed events, delivered and failed attempts, and database errors. A database error
  doesn't stop the worker; it tries again at the next poll.

`rusuna_server::events::cleanup(executor, before)` deletes delivered events completed before
`before`, with their invocations, and keeps the latest occurrence of each cron trigger.
`rusuna_server::events::cleanup_failed(executor, before)` does the same for failed events,
which `redeliver` can't recover afterwards. Run them on a schedule of your own, for example
from a cron trigger. Pending events stay.

## Cron triggers and scheduled events

`CronTrigger::new(name, expression, payload)` takes a five-field expression (minute,
hour, day of month, month, day of week), evaluated in UTC with
[croner](https://docs.rs/croner/5.1.0/croner/) 5.1.0. A seconds field and a year field
are rejected. A cron trigger needs a handler or webhook of the same name.

On each poll a worker inserts the occurrences that are due since its last poll as
`kind = 'cron'` events with `INSERT … ON CONFLICT (trigger_name, scheduled_at) WHERE kind
= 'cron' DO NOTHING`. A unique index on the trigger name and the occurrence time makes the
first insert win, so an occurrence becomes one event however many workers run, and
it is delivered like every other event.

Missed occurrences: a starting worker reads the latest recorded occurrence of each cron
trigger. If there is one, it records the occurrences after it that aren't older than the
trigger's `tolerance` (default six hours, `CronTrigger::tolerance`), at most 1000 per poll;
older ones are skipped. A cron trigger with no recorded occurrence starts with the next
occurrence after the worker starts. `cleanup` keeps the latest occurrence for this reason.

`rusuna_server::events::schedule(executor, name, at, payload)` records a one-off event of `name`
due at `at` and returns its id. Pass a transaction to record it only if the transaction
commits. It is delivered to the handler or webhook of `name`.

## Differences from Hasura

- Triggers and deliveries are declared in Rust (or JSON for the CLI), not in metadata, and
  their SQL is a migration you apply.
- The payload has no `event.session_variables` and no `trace_context`: the trigger
  function doesn't read a session from the database. There is no `MANUAL` operation.
- Failures are retried at a fixed interval; a webhook's `Retry-After` header isn't read.
- A worker runs in your process; there is no separate event delivery service.
- Cron triggers are declared in code, and their payload shape is rusuna's own.

Outside this crate: a console for events, request and response transforms, per-trigger
column selections for the payload, and dropping triggers of removed declarations.
