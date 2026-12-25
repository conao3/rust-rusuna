//! axum routes that serve rusuna async-graphql schemas.
//!
//! [`graphql`] takes one schema per role and a function that builds a
//! [`rusuna::Session`] from the request, and returns a `POST` route. [`graphql_ws`] serves
//! the same schemas over WebSocket with the `graphql-transport-ws` protocol, for
//! subscriptions, queries and mutations. [`rest`] serves named GraphQL documents as REST
//! endpoints on the same schemas.

mod rest;

pub use rest::{Endpoint, EndpointError, MAX_BODY_BYTES, RestMethod, rest};

use crate::graphql::{ClientHeaders, SubscriptionLimit};
use async_graphql::dynamic::Schema;
use async_graphql::{Data, ErrorExtensions, Response as GraphQLBody};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use futures_util::future::BoxFuture;
use futures_util::stream::SplitSink;
use futures_util::{Sink, SinkExt, StreamExt, stream};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_REVALIDATE_INTERVAL: Duration = Duration::from_millis(10);
const MAX_CLOSE_REASON_BYTES: usize = 123;
const WEBSOCKET_PROTOCOL: &str = "graphql-transport-ws";

type Revalidate =
    Arc<dyn Fn(&Parts, &rusuna::Session) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// The settings of the connections of [`graphql_ws_with`].
#[derive(Clone, Default)]
pub struct WsOptions {
    max_subscriptions: Option<usize>,
    revalidate: Option<(Duration, Revalidate)>,
}

impl WsOptions {
    /// The largest number of subscriptions a connection holds at a time. A `subscribe`
    /// message for another subscription is answered with an error of the code
    /// `limit-exceeded`. Queries and mutations on the connection do not count.
    pub fn max_subscriptions(mut self, max: usize) -> Self {
        self.max_subscriptions = Some(max);
        self
    }

    /// Checks the session of each connection again every `interval`.
    /// An interval below 10 milliseconds, including zero, counts as 10 milliseconds.
    ///
    /// The function receives the head of the upgrade request and the connection's session.
    /// An error closes the connection with code 4403 and the error as the reason: return
    /// one when the credentials the session came from have expired or were revoked.
    pub fn revalidate<F, Fut>(mut self, interval: Duration, check: F) -> Self
    where
        F: Fn(&Parts, &rusuna::Session) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        self.revalidate = Some((
            interval.max(MIN_REVALIDATE_INTERVAL),
            Arc::new(move |parts, session| Box::pin(check(parts, session))),
        ));
        self
    }
}

struct SharedSink(Arc<Mutex<SplitSink<WebSocket, Message>>>);

impl Sink<Message> for SharedSink {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let mut sink = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *sink).poll_ready(cx)
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> Result<(), Self::Error> {
        let mut sink = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *sink).start_send(item)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let mut sink = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *sink).poll_flush(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let mut sink = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Pin::new(&mut *sink).poll_close(cx)
    }
}

pub fn graphql<S, F, Fut>(schemas: HashMap<String, Schema>, session: F) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
    F: Fn(&Parts) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<rusuna::Session, Response>> + Send + 'static,
{
    let schemas = Arc::new(schemas);
    post(move |request: Request| {
        let schemas = schemas.clone();
        let session = session.clone();
        async move {
            let (parts, body) = request.into_parts();
            let headers = ClientHeaders(parts.headers.clone());
            let session = match session(&parts).await {
                Ok(session) => session,
                Err(response) => return response,
            };
            let Some(schema) = schemas.get(&session.role) else {
                let error = async_graphql::Error::new(format!(
                    "no schema serves the role {}",
                    session.role
                ))
                .extend_with(|_, e| e.set("code", "access-denied"))
                .into_server_error(Default::default());
                return GraphQLResponse::from(GraphQLBody::from_errors(vec![error]))
                    .into_response();
            };
            let request =
                match GraphQLRequest::<async_graphql_axum::rejection::GraphQLRejection>::from_request(
                    Request::from_parts(parts, body),
                    &(),
                )
                .await
                {
                    Ok(request) => request.into_inner(),
                    Err(rejection) => return rejection.into_response(),
                };
            GraphQLResponse::from(schema.execute(request.data(session).data(headers)).await)
                .into_response()
        }
    })
}

/// A `GET` route that upgrades to a WebSocket and speaks `graphql-transport-ws`.
///
/// The session function receives the upgrade request's head and the payload of the
/// client's `connection_init` message, which must be the first message, and returns the
/// connection's [`rusuna::Session`] or an error message. The connection uses the schema of
/// the session's role for every operation, with the session in the connection data. An
/// error, a role without a schema or another first message closes the connection with code
/// 4403 or 4400. A request that does not offer the subprotocol `graphql-transport-ws`,
/// such as one that offers only the older `graphql-ws`, is answered with status 400.
pub fn graphql_ws<S, F, Fut>(schemas: HashMap<String, Schema>, session: F) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
    F: Fn(&Parts, Json) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<rusuna::Session, String>> + Send + 'static,
{
    graphql_ws_with(schemas, session, WsOptions::default())
}

/// [`graphql_ws`] with a limit of subscriptions per connection and a repeated check of the
/// session.
pub fn graphql_ws_with<S, F, Fut>(
    schemas: HashMap<String, Schema>,
    session: F,
    options: WsOptions,
) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
    F: Fn(&Parts, Json) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<rusuna::Session, String>> + Send + 'static,
{
    let schemas = Arc::new(schemas);
    get(move |request: Request| {
        let schemas = schemas.clone();
        let session = session.clone();
        let options = options.clone();
        async move {
            let (mut parts, _) = request.into_parts();
            let offered = parts
                .headers
                .get_all(SEC_WEBSOCKET_PROTOCOL)
                .iter()
                .filter_map(|value| value.to_str().ok())
                .flat_map(|value| value.split(','))
                .any(|protocol| protocol.trim() == WEBSOCKET_PROTOCOL);
            if !offered {
                return StatusCode::BAD_REQUEST.into_response();
            }
            parts.headers.insert(
                SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(WEBSOCKET_PROTOCOL),
            );
            let protocol = match GraphQLProtocol::from_request_parts(&mut parts, &()).await {
                Ok(protocol) => protocol,
                Err(rejection) => return rejection.into_response(),
            };
            let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
                Ok(upgrade) => upgrade,
                Err(rejection) => return rejection.into_response(),
            };
            upgrade
                .protocols([WEBSOCKET_PROTOCOL])
                .on_upgrade(move |socket| serve(socket, protocol, parts, schemas, session, options))
        }
    })
}

/// One route for a GraphQL path: [`graphql`] for `POST` and [`graphql_ws`] for the
/// WebSocket upgrade of `GET`, on the same schemas.
pub fn graphql_and_ws<S, F, Fut, W, WFut>(
    schemas: HashMap<String, Schema>,
    session: F,
    ws_session: W,
    options: WsOptions,
) -> MethodRouter<S>
where
    S: Clone + Send + Sync + 'static,
    F: Fn(&Parts) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Result<rusuna::Session, Response>> + Send + 'static,
    W: Fn(&Parts, Json) -> WFut + Clone + Send + Sync + 'static,
    WFut: Future<Output = Result<rusuna::Session, String>> + Send + 'static,
{
    graphql(schemas.clone(), session).merge(graphql_ws_with(schemas, ws_session, options))
}

async fn close(mut socket: WebSocket, code: u16, mut reason: String) {
    let end = reason.floor_char_boundary(MAX_CLOSE_REASON_BYTES.min(reason.len()));
    reason.truncate(end);
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}

async fn serve<F, Fut>(
    mut socket: WebSocket,
    protocol: GraphQLProtocol,
    parts: Parts,
    schemas: Arc<HashMap<String, Schema>>,
    session: F,
    options: WsOptions,
) where
    F: Fn(&Parts, Json) -> Fut,
    Fut: Future<Output = Result<rusuna::Session, String>>,
{
    let first = match tokio::time::timeout(INIT_TIMEOUT, async {
        loop {
            match socket.recv().await {
                Some(Ok(message @ (Message::Text(_) | Message::Binary(_)))) => {
                    return Some(message);
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
    })
    .await
    {
        Ok(Some(message)) => message,
        Ok(None) => return,
        Err(_) => return close(socket, 4408, "connection_init timed out".into()).await,
    };
    let init = serde_json::from_slice::<Json>(&first.clone().into_data())
        .ok()
        .filter(|message| message["type"] == "connection_init");
    let Some(init) = init else {
        return close(socket, 4400, "expected connection_init".into()).await;
    };
    let payload = init.get("payload").cloned().unwrap_or(Json::Null);
    let session = match session(&parts, payload).await {
        Ok(session) => session,
        Err(message) => return close(socket, 4403, message).await,
    };
    let Some(schema) = schemas.get(&session.role).cloned() else {
        return close(
            socket,
            4403,
            format!("no schema serves the role {}", session.role),
        )
        .await;
    };
    let headers = ClientHeaders(parts.headers.clone());
    let (sink, rest) = socket.split();
    let sink = Arc::new(Mutex::new(sink));
    let messages = stream::once(async move { Ok(first) }).chain(rest);
    let limit = options.max_subscriptions.map(SubscriptionLimit::new);
    let connection_session = session.clone();
    let connection =
        GraphQLWebSocket::new_with_pair(SharedSink(sink.clone()), messages, schema, protocol)
            .on_connection_init(move |_| async move {
                let mut data = Data::default();
                data.insert(connection_session);
                data.insert(headers);
                if let Some(limit) = limit {
                    data.insert(limit);
                }
                Ok(data)
            })
            .serve();
    let Some((interval, check)) = options.revalidate else {
        return connection.await;
    };
    let expired = async {
        loop {
            tokio::time::sleep(interval).await;
            if let Err(reason) = check(&parts, &session).await {
                return reason;
            }
        }
    };
    let mut reason = tokio::select! {
        () = connection => return,
        reason = expired => reason,
    };
    let end = reason.floor_char_boundary(MAX_CLOSE_REASON_BYTES.min(reason.len()));
    reason.truncate(end);
    let _ = SharedSink(sink)
        .send(Message::Close(Some(CloseFrame {
            code: 4403,
            reason: reason.into(),
        })))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_revalidation_interval_has_a_lower_bound() {
        for (interval, expected) in [
            (Duration::ZERO, MIN_REVALIDATE_INTERVAL),
            (Duration::from_nanos(1), MIN_REVALIDATE_INTERVAL),
            (MIN_REVALIDATE_INTERVAL, MIN_REVALIDATE_INTERVAL),
            (Duration::from_secs(60), Duration::from_secs(60)),
        ] {
            let options = WsOptions::default().revalidate(interval, |_, _| async { Ok(()) });
            assert_eq!(options.revalidate.unwrap().0, expected, "{interval:?}");
        }
    }
}
