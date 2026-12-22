//! The HTTP client of rusuna: hyper 1 with rustls on the aws-lc-rs provider and the webpki root
//! certificates, so it builds with a C toolchain and without OpenSSL.
//!
//! The event worker uses it for webhooks. The GraphQL resolvers use it for remote schemas
//! and REST and SOAP data sources.

use bytes::Bytes;
use http::header::{
    AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HOST, HeaderMap, HeaderName, HeaderValue,
    PROXY_AUTHORIZATION, TRANSFER_ENCODING, USER_AGENT,
};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use std::fmt;
#[cfg(feature = "graphql")]
use std::time::Duration;

#[cfg(feature = "graphql")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Limits {
    pub timeout: Duration,
    pub max_body_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    #[cfg(feature = "graphql")]
    Timeout,
    TooLarge(StatusCode),
    InvalidHeader,
    Connection(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "graphql")]
            Self::Timeout => f.write_str("the HTTP request timed out"),
            Self::TooLarge(_) => f.write_str("the HTTP response exceeded the body limit"),
            Self::InvalidHeader => {
                f.write_str("an HTTP header contains a carriage return or newline")
            }
            Self::Connection(error) => f.write_str(error),
        }
    }
}

pub(crate) fn is_single_value_header(name: &HeaderName) -> bool {
    matches!(
        name,
        &CONTENT_TYPE | &HOST | &AUTHORIZATION | &PROXY_AUTHORIZATION | &USER_AGENT
    )
}

pub(crate) fn json_headers(headers: &HeaderMap) -> HeaderMap {
    let mut request_headers = HeaderMap::new();
    for (name, value) in headers {
        if matches!(name, &CONTENT_LENGTH | &TRANSFER_ENCODING) {
            continue;
        }
        if is_single_value_header(name) {
            request_headers.insert(name.clone(), value.clone());
        } else {
            request_headers.append(name.clone(), value.clone());
        }
    }
    request_headers
        .entry(CONTENT_TYPE)
        .or_insert_with(|| HeaderValue::from_static("application/json"));
    request_headers
}

impl std::error::Error for Error {}

/// The status, headers and body of a response.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

/// A pooled client for `http` and `https` URLs. Clones share the pool.
#[derive(Clone)]
pub struct Client(HyperClient<HttpsConnector<HttpConnector>, Full<Bytes>>);

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        let connector = HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(rustls::crypto::aws_lc_rs::default_provider())
            .expect("the aws-lc-rs provider supports the default protocol versions")
            .https_or_http()
            .enable_http1()
            .build();
        Self(HyperClient::builder(TokioExecutor::new()).build(connector))
    }

    /// Sends `body` as `POST` with `content-type: application/json` (unless `headers` sets
    /// `content-type`) and reads up to `max_body_bytes` of the response.
    pub async fn post_json(
        &self,
        uri: &Uri,
        headers: &HeaderMap,
        body: impl Into<Bytes>,
        max_body_bytes: usize,
    ) -> Result<Response, Error> {
        self.send(
            Method::POST,
            uri,
            json_headers(headers),
            Some(body.into()),
            max_body_bytes,
        )
        .await
    }

    #[cfg(feature = "graphql")]
    pub async fn request(
        &self,
        method: Method,
        uri: &Uri,
        headers: &HeaderMap,
        body: Option<Bytes>,
        limits: Limits,
    ) -> Result<Response, Error> {
        tokio::time::timeout(
            limits.timeout,
            self.send(method, uri, headers.clone(), body, limits.max_body_bytes),
        )
        .await
        .map_err(|_| Error::Timeout)?
    }

    async fn send(
        &self,
        method: Method,
        uri: &Uri,
        headers: HeaderMap,
        body: Option<Bytes>,
        max_body_bytes: usize,
    ) -> Result<Response, Error> {
        if headers.values().any(|value| {
            value
                .as_bytes()
                .iter()
                .any(|byte| matches!(byte, b'\r' | b'\n'))
        }) {
            return Err(Error::InvalidHeader);
        }
        let mut request = Request::new(Full::new(body.unwrap_or_default()));
        *request.method_mut() = method;
        *request.uri_mut() = uri.clone();
        *request.headers_mut() = headers;
        let response = self
            .0
            .request(request)
            .await
            .map_err(|e| Error::Connection(e.to_string()))?;
        let (parts, body) = response.into_parts();
        let body = Limited::new(body, max_body_bytes)
            .collect()
            .await
            .map_err(|error| {
                if error.is::<LengthLimitError>() {
                    Error::TooLarge(parts.status)
                } else {
                    Error::Connection(error.to_string())
                }
            })?
            .to_bytes();
        Ok(Response {
            status: parts.status,
            headers: parts.headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_headers_keeps_one_content_type_and_strips_framing_headers() {
        let mut custom = HeaderMap::new();
        assert_eq!(
            json_headers(&custom)
                .get_all(CONTENT_TYPE)
                .iter()
                .collect::<Vec<_>>(),
            vec![&HeaderValue::from_static("application/json")]
        );

        custom.append(
            CONTENT_TYPE,
            HeaderValue::from_static("application/cloudevents+json"),
        );
        custom.append(AUTHORIZATION, HeaderValue::from_static("Bearer first"));
        custom.append(AUTHORIZATION, HeaderValue::from_static("Bearer second"));
        custom.append(HOST, HeaderValue::from_static("first.example"));
        custom.append(HOST, HeaderValue::from_static("second.example"));
        custom.append(CONTENT_LENGTH, HeaderValue::from_static("9999"));
        custom.append(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        custom.append("x-multi", HeaderValue::from_static("one"));
        custom.append("x-multi", HeaderValue::from_static("two"));

        let built = json_headers(&custom);
        assert_eq!(
            built.get_all(CONTENT_TYPE).iter().collect::<Vec<_>>(),
            vec![&HeaderValue::from_static("application/cloudevents+json")]
        );
        assert_eq!(
            built.get_all(AUTHORIZATION).iter().collect::<Vec<_>>(),
            vec![&HeaderValue::from_static("Bearer second")]
        );
        assert_eq!(
            built.get_all(HOST).iter().collect::<Vec<_>>(),
            vec![&HeaderValue::from_static("second.example")]
        );
        assert!(!built.contains_key(CONTENT_LENGTH));
        assert!(!built.contains_key(TRANSFER_ENCODING));
        assert_eq!(built.get_all("x-multi").iter().count(), 2);
    }
}
