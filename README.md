<p align="center">
  <img src="docs/assets/banner.png" alt="rusuna: a Hasura-style GraphQL engine as a Rust library" width="880">
</p>

<p align="center"><strong>GraphQL to 1 PostgreSQL statement per root field, inside your Rust process, with a compiler core written in Lean 4</strong></p>

<p align="center">
  <a href="https://github.com/conao3/rust-rusuna/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-rusuna/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-rusuna" alt="License: Apache-2.0"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a>
  <a href="lean-toolchain"><img src="https://img.shields.io/badge/Lean-v4.35.0-blue" alt="Lean v4.35.0"></a>
  <a href="https://github.com/conao3/rust-rusuna/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-rusuna?style=flat" alt="GitHub stars"></a>
</p>

<p align="center">
  <a href="#install">Install</a> |
  <a href="#usage">Usage</a> |
  <a href="docs/sdl.md">Mapping SDL</a> |
  <a href="docs/permissions.md">Permissions</a> |
  <a href="docs/mutations.md">Mutations</a> |
  <a href="docs/subscriptions.md">Subscriptions</a> |
  <a href="docs/events.md">Events</a> |
  <a href="docs/proofs.md">Proofs</a> |
  <a href="docs/results.md">Speed</a> |
  <a href="#development">Development</a> |
  <a href="https://crates.io/crates/rusuna">crates.io</a>
</p>

# rusuna

rusuna is a Hasura-style GraphQL engine you embed as a Rust library. You describe your
tables and relationships in SDL, and rusuna compiles each root field of a GraphQL query or
mutation into 1 PostgreSQL statement that returns the response as a single JSON value. It
runs inside your own process, with no extra server and no database extension. rusuna isn't
a Hasura product and isn't affiliated with Hasura.

The compiler core is written in Lean 4 with machine-checked theorems about the parameters,
identifiers and permission conditions of the statements it emits.
[leanfran](https://github.com/conao3/lean-leanfran) translates it to Rust, so you build
the published crates without Lean.

The name `rusuna` is a coined word echoing Hasura.

## Status

rusuna loads a mapping schema from SDL and compiles GraphQL query, mutation and subscription
documents to SQL. `rusuna-server` executes those statements and runs event triggers and cron triggers.

| Feature | State |
|---|---|
| Lists, relationships, recursive filters, pagination, null ordering, aggregates and row `__typename` | available |
| SDL with directives, typed GraphQL text parsing, expanded SDL and a CLI | available |
| Row and column read permissions per role, with plan invariants | available |
| Row limits of read permissions on lists and aggregate `nodes` | available |
| Insert, update, delete, primary-key roots and write permissions | available |
| Views and materialized views as read-only tables | available |
| Native queries: SELECT statements in SDL as root fields with arguments | available |
| PostgreSQL functions returning `SETOF` a table or `TABLE(...)` as root fields with arguments | available |
| Execution with sqlx, parts for an `async-graphql` schema and `axum` routes | available |
| Subscriptions over WebSocket, polled with one statement per group of subscriptions | available |
| REST endpoints from named GraphQL documents | available |
| Remote schemas: root fields of other GraphQL servers on the same endpoint | available |
| [REST data sources](docs/rest-sources.md): existing HTTP APIs as GraphQL fields, with an OpenAPI importer | available |
| [SOAP data sources](docs/soap-sources.md): SOAP 1.1 and 1.2 services as GraphQL fields, with a WSDL importer | available |
| Event triggers, cron triggers and scheduled events, delivered to Rust handlers and webhooks | available |

The workspace has these crates:

| Crate | Role |
|---|---|
| `rusuna` | The compiler: SDL, GraphQL text and Lean core. No I/O. |
| `rusuna-server` | PostgreSQL execution and subscription polling, async-graphql dynamic schemas, axum routes and event workers. |
| `rusuna-cli` | The `rusuna` command (unpublished). |
| `rusuna-http-tests` | HTTP integration tests (unpublished). |

## Install

```
cargo add rusuna
```

Add the server for PostgreSQL execution and axum routes.

```sh
cargo add rusuna-server
```

The default features cover PostgreSQL, GraphQL over HTTP and WebSocket, and REST and SOAP
data sources; the [rusuna-server README](crates/rusuna-server/README.md) lists the features.
Both packages build with Cargo and a C toolchain.

## Usage

```rust
use rusuna::{Schema, Session};
use serde_json::json;

let schema = Schema::from_sdl(r#"
    type Author @table(name: "author") {
        id: Int!
        name: String!
    }
    type Article @table(name: "article") {
        id: Int!
        title: String!
        author: Author! @relation(columns: ["author_id"], references: ["id"])
    }
    type Query { articles: [Article!]! @list }
"#)?;
let fields = schema.compile(
    "query Articles($limit: Int = 20) { articles(limit: $limit) { id title author { name } } }",
    &json!({}),
    Some("Articles"),
    &Session::new("admin"),
)?;
for field in fields {
    println!("{}: {} {:?}", field.response_key, field.compiled.sql, field.compiled.params);
}
```

`rusuna_server::postgres::execute` runs each `CompiledField.compiled` with a PostgreSQL
client and puts its JSON result under `CompiledField.response_key` in the response's
`data` object. `CompiledField.mutation` is true for mutation roots. Compilation performs no I/O.
`Schema::parse_query(query, &variables, operation_name, role)` returns the expanded
`Vec<Selection>`; `Schema::compile` also calls the Lean compiler for each root.
`variables` is a JSON object; `operation_name: Option<&str>` is required when a document
has multiple operations. `Error::Document { message, line, column }` reports syntax and
type errors with one-based positions. The other `Error` variants report schema and
selection errors.

## Documentation

| Page | Contents |
|---|---|
| [Mapping SDL](docs/sdl.md) | Tables, columns, relationships, aggregates, views, native queries and functions |
| [Read permissions](docs/permissions.md) | Row conditions, columns, row limits, session variables |
| [Mutations](docs/mutations.md) | Primary keys, mutation roots, write permissions |
| [Values and generated SQL](docs/values-and-sql.md) | Value types, limits and the shape of the statements |
| [Server](docs/server.md) | Execution with sqlx, the async-graphql schema, options, axum routes and what the caller owns |
| [Subscriptions](docs/subscriptions.md) | Polling with one statement per group of subscriptions |
| [REST endpoints](docs/rest-endpoints.md) | Named GraphQL documents as HTTP endpoints |
| [Remote schemas](docs/remote-schemas.md) | Root fields of other GraphQL servers |
| [REST data sources](docs/rest-sources.md) | HTTP APIs as GraphQL fields |
| [SOAP data sources](docs/soap-sources.md) | SOAP services as GraphQL fields |
| [Event triggers and cron triggers](docs/events.md) | Row changes, cron occurrences and scheduled events |
| [Example server](docs/example-server.md) | The `blog` example with curl and WebSocket requests |
| [CLI](docs/cli.md) | SDL checks and expansion, SQL output, importers and event migrations |
| [What is proved](docs/proofs.md) | The theorems, the mutation audit and what is outside them |
| [Results and speed](docs/results.md) | Comparison with Hasura v2.51.6 and benchmark results |

[CHANGELOG.md](CHANGELOG.md) lists the changes of each version. Report vulnerabilities as
described in [SECURITY.md](SECURITY.md).

## Development

```
nix develop --command make check
nix build
```

`make check` checks the server feature combinations and runs the HTTP data-source integration tests with only the `axum` and `soap` features requested. It also checks formatting, runs Clippy, checks the Lean proofs (`lake -d .leanfran/rust/workspace build LeanRustEmbed --wfail`), runs leankeel on the extracted Lean modules using `leankeel.toml`, checks that generated files match the source, and runs the workspace tests with a throwaway PostgreSQL 17 cluster.

`make audit` runs the leanassay audit of the theorems. Run it after a change to the Lean
code or its theorems. `make survey` prints the leanassay tables of the functions outside the
audit. `make deny` checks advisories, licenses and sources of the dependencies with
cargo-deny. The `Audit` workflow runs `make audit` and `make deny` every night and on pull
requests that change their inputs. `make bench` runs the measurement of
[Results and speed](docs/results.md), and `make bench-compile` measures loading and compiling
a schema of 500 tables. Enable the optional pre-commit hook with `git config core.hooksPath .githooks`.
Each test that loads its own tables creates its own database in the cluster.

## Publishing

`cargo publish --workspace --locked --dry-run` packages and verifies `rusuna` and
`rusuna-server`. Publish `rusuna` first because `rusuna-server` depends on it at the
workspace version. The `rusuna` package contains `src/` and `.leanfran/rust/cache/`, the Rust
leanfran generated from the `lean!` block. Its build script copies the cached module and
needs neither Lean nor Lake, so a crate that depends on the published `rusuna`
([leanfran](https://crates.io/crates/leanfran) and `leanfran-build` 0.16.0 come from
crates.io) builds with cargo and a C toolchain only. The generated Lean workspace isn't packaged; the cache
key depends on the block and on the crate name, so a changed block needs a regenerated
cache before packaging, which `make check` enforces.

To release, run

```sh
gh workflow run release.yml --ref master -f version_bump=patch
```

The `Release` workflow bumps the workspace version, runs
`cargo publish --workspace --locked --dry-run`, pushes the version commit and the `v<version>` tag,
publishes the 2 crates to crates.io with trusted publishing in the order above, and
creates the GitHub Release. Choose `minor` for a version that adds fields or variants to
the public types, and `major` for a larger bump.

## License

Apache-2.0
