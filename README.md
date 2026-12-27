<p align="center"><img src="docs/assets/banner.png" alt="rusuna: a Hasura-style GraphQL engine as a Rust library" width="880"></p>
<p align="center"><strong>GraphQL to 1 PostgreSQL statement per root field, inside your Rust process, with a compiler core written in Lean 4</strong></p>
<p align="center"><a href="https://crates.io/crates/rusuna"><img src="https://img.shields.io/crates/v/rusuna" alt="crates.io"></a> <a href="https://github.com/conao3/rust-rusuna/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-rusuna/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a> <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-rusuna" alt="License: Apache-2.0"></a> <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-edition%202024-orange" alt="Rust edition 2024"></a> <a href="https://github.com/conao3/rust-rusuna/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-rusuna?style=flat" alt="GitHub stars"></a></p>
<p align="center"><a href="#quick-start">Quick start</a> | <a href="#capabilities">Capabilities</a> | <a href="#documentation">Documentation</a> | <a href="#license">License</a></p>
<h1>rusuna</h1>

Deploying an external GraphQL proxy adds network latency and a separate runtime to operate, while hand-written resolvers invite N+1 queries and inconsistent authorization filters. `rusuna` embeds a Hasura-style GraphQL engine directly in your Rust application, compiling each root field into a single parameterized PostgreSQL statement through a Lean 4 verified compiler core. Pre-generated `.leanfran/rust/cache/` files ship inside the crates, so consumers build with Cargo and a C toolchain with zero Lean installation required.

## Quick start

Add the core library or the HTTP server crate from crates.io (`0.7.0`):

```bash
# Embed the GraphQL-to-SQL compiler and runtime in Rust
cargo add rusuna

# Add the ready-to-run HTTP and subscription server
cargo add rusuna-server
```

### From GraphQL to 1 SQL statement

A nested GraphQL query with relation traversal and filters:

```graphql
query {
  users(where: { active: { _eq: true } }, limit: 10) {
    id
    name
    posts(limit: 5) {
      title
    }
  }
}
```

`rusuna` compiles the entire root field into one parameterized PostgreSQL query that aggregates nested JSON rows inside PostgreSQL and enforces row- and column-level permission predicates in the same statement:

```sql
SELECT coalesce(json_agg(row_data), '[]'::json)
FROM (
  SELECT json_build_object(
    'id', u.id,
    'name', u.name,
    'posts', (
      SELECT coalesce(json_agg(json_build_object('title', p.title)), '[]'::json)
      FROM posts AS p
      WHERE p.user_id = u.id
      LIMIT $2
    )
  ) AS row_data
  FROM users AS u
  WHERE u.active = $1
  LIMIT $3
) AS root_q;
```

## Capabilities

- **One SQL statement per root field**: Compiles nested GraphQL selections, filters, ordering, and limits into a single parameterized PostgreSQL query.
- **Lean 4 verified compiler core**: Proves key compiler invariants in Lean 4 and ships pre-generated `.leanfran/rust/cache/` code for standard Cargo builds.
- **Declarative permissions and mutations**: Enforces role-based row and column rules across queries, inserts, updates, deletes, and live subscriptions.
- **Library, server, and CLI**: Embed `rusuna` inside an existing Rust binary or run `rusuna-server` and the CLI directly.

## Documentation

| Guide | Topic |
| --- | --- |
| [docs/sdl.md](docs/sdl.md) | Schema definition language and table mapping |
| [docs/permissions.md](docs/permissions.md) | Role-based row and column authorization |
| [docs/mutations.md](docs/mutations.md) | Insert, update, and delete mutations |
| [docs/values-and-sql.md](docs/values-and-sql.md) | Scalar types, parameters, and SQL generation |
| [docs/server.md](docs/server.md) | Embedding and configuring `rusuna-server` |
| [docs/subscriptions.md](docs/subscriptions.md) | Real-time GraphQL subscriptions |
| [docs/cli.md](docs/cli.md) | Command-line interface reference |
| [docs/proofs.md](docs/proofs.md) & [PROOFS.md](PROOFS.md) | Lean 4 verification scope and proof index |

## License

Licensed under the [Apache License, Version 2.0](LICENSE). Copyright `conao3`.
