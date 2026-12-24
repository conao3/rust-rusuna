//! Server adapters for [`rusuna`]: PostgreSQL execution, async-graphql schema
//! construction, axum HTTP/WebSocket routes and PostgreSQL event triggers.
//!
//! # Features
//!
//! | Feature | Module | Purpose |
//! |---|---|---|
//! | `postgres` | [`postgres`] | sqlx PostgreSQL query, mutation and subscription execution |
//! | `graphql` | [`graphql`] | Dynamic `async-graphql` schema builder with hand-written fields and remote schemas |
//! | `rest` | [`graphql::RestSource`] | REST data sources for `@rest` fields; enables `graphql` |
//! | `soap` | [`graphql::SoapSource`] | SOAP data sources for `@soap` fields, with the XML and MTOM dependencies; enables `rest` |
//! | `axum` | [`routes`] | `POST`, `graphql-transport-ws` WebSocket and REST endpoint routes |
//! | `events` | [`events`] | Event trigger migrations, cron triggers, webhooks and background worker |
//!
//! The default features are `postgres`, `axum`, `rest` and `soap`.

#[cfg(feature = "events")]
pub mod events;
#[cfg(feature = "graphql")]
pub mod graphql;
#[cfg(any(feature = "graphql", feature = "events"))]
mod http_client;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "axum")]
pub mod routes;
