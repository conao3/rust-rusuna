//! Server adapters for [`rusuna`]: PostgreSQL execution, async-graphql schema
//! construction, axum HTTP/WebSocket routes and PostgreSQL event triggers.
//!
//! # Features
//!
//! | Feature | Module | Purpose |
//! |---|---|---|
//! | `postgres` | [`postgres`] | sqlx PostgreSQL query, mutation and subscription execution |
//! | `graphql` | [`graphql`] | Dynamic `async-graphql` schema builder with remote, REST and SOAP sources |
//! | `axum` | [`routes`] | `POST`, `graphql-transport-ws` WebSocket and REST endpoint routes |
//! | `events` | [`events`] | Event trigger migrations, cron triggers, webhooks and background worker |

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
