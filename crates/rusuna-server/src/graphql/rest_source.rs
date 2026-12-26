#![cfg_attr(not(all(feature = "rest", feature = "soap")), allow(dead_code))]

use super::soap_source::{self, Envelope};
use super::*;
use crate::http_client::{Client, Limits};
use async_graphql::extensions::{NextResolve, NextSubscribe, ResolveInfo};
use async_graphql::parser::types::InputObjectType;
use async_graphql::{PathSegment, QueryPathNode};
use async_graphql_value::Value as InputSyntax;
use bytes::Bytes;
use futures_util::{StreamExt, stream::BoxStream};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header::CONTENT_TYPE};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use rusuna::{BodyTemplate, RestField, RestMethod, RestResponseField, Template, TemplatePart};
use std::sync::{
    Mutex as SyncMutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, SystemTime};
use std::{borrow::Cow, collections::HashMap};
use tokio::sync::{OnceCell, Semaphore};

mod batch;
mod filter;
mod paginate;
mod relation;
mod soap;
mod subscription;
#[cfg(feature = "postgres")]
mod table;

pub(super) use subscription::field as subscription_field;
#[cfg(feature = "postgres")]
pub(super) use table::prepare as prepare_table;

const DEFAULT_MAX_FAN_OUT: usize = 100;
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

#[derive(Clone)]
pub struct RestSource {
    pub(super) name: String,
    pub(super) url: Uri,
    fixed_headers: HeaderMap,
    session_headers: BTreeMap<String, (HeaderName, Template)>,
    forward: Vec<HeaderName>,
    pub(super) limits: Limits,
    permits: Arc<Semaphore>,
    pub(super) max_fan_out: usize,
    retry: (usize, Duration),
    max_retry_delay: Duration,
    poll_interval: Duration,
    polls: subscription::Polls,
    expose_error_body: bool,
    client: Client,
}

impl RestSource {
    pub fn new(name: impl Into<String>, url: &str) -> Result<Self, Error> {
        Self::endpoint(name.into(), url, false)
    }

    pub(super) fn endpoint(name: String, url: &str, soap: bool) -> Result<Self, Error> {
        let uri: Uri = url
            .parse()
            .map_err(|_| source_error(&name, "invalid base URL"))?;
        if name.is_empty()
            || !matches!(uri.scheme_str(), Some("http" | "https"))
            || uri.host().is_none_or(str::is_empty)
            || (!soap && uri.query().is_some())
            || url.contains('#')
            || uri
                .authority()
                .is_some_and(|authority| authority.as_str().contains('@'))
        {
            return Err(source_error(
                &name,
                "expected a name and an HTTP(S) base URL",
            ));
        }
        Ok(Self {
            name,
            url: uri,
            fixed_headers: HeaderMap::new(),
            session_headers: BTreeMap::new(),
            forward: Vec::new(),
            limits: Limits {
                timeout: REMOTE_TIMEOUT,
                max_body_bytes: 16 * 1024 * 1024,
            },
            permits: Arc::new(Semaphore::new(8)),
            max_fan_out: DEFAULT_MAX_FAN_OUT,
            retry: (0, Duration::ZERO),
            max_retry_delay: Duration::from_secs(60),
            poll_interval: Duration::from_secs(1),
            polls: subscription::Polls::default(),
            expose_error_body: false,
            client: Client::new(),
        })
    }

    #[cfg(feature = "events")]
    pub fn webhook(&self, path: &str) -> Result<crate::events::Webhook, Error> {
        let invalid = || source_error(&self.name, "invalid webhook path");
        if path.contains('#') {
            return Err(invalid());
        }
        let url = format!(
            "{}/{}",
            self.url.to_string().trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let webhook = crate::events::Webhook::new(&url).map_err(|_| invalid())?;
        Ok(self
            .fixed_headers
            .iter()
            .fold(webhook, |webhook, (name, value)| {
                webhook.header_value(name.clone(), value.clone())
            }))
    }

    fn header_name(&self, name: &str) -> Result<HeaderName, Error> {
        HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| source_error(&self.name, "invalid header name"))
    }

    pub fn header(mut self, name: &str, value: &str) -> Result<Self, Error> {
        let name = self.header_name(name)?;
        let mut value = HeaderValue::from_bytes(value.as_bytes())
            .map_err(|_| source_error(&self.name, "invalid fixed header value"))?;
        value.set_sensitive(true);
        self.fixed_headers.insert(name, value);
        Ok(self)
    }

    pub fn session_header(mut self, name: &str, template: &str) -> Result<Self, Error> {
        let name = self.header_name(name)?;
        let invalid = |message| source_error(&self.name, message);
        HeaderValue::from_bytes(template.as_bytes())
            .map_err(|_| invalid("invalid session header template"))?;
        let template = Template::parse(template).map_err(invalid)?;
        if template
            .0
            .iter()
            .any(|part| matches!(part, TemplatePart::Field(_)))
        {
            return Err(invalid(
                "session header templates use only session variables",
            ));
        }
        self.session_headers
            .insert(name.to_string(), (name, template));
        Ok(self)
    }

    pub fn forward_header(mut self, name: &str) -> Result<Self, Error> {
        let name = self.header_name(name)?;
        if remote::UNFORWARDED_HEADERS.contains(&name.as_str()) {
            return Err(source_error(
                &self.name,
                "headers of the client connection cannot be forwarded",
            ));
        }
        if !self.forward.contains(&name) {
            self.forward.push(name);
        }
        Ok(self)
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.limits.timeout = timeout;
        self
    }

    pub fn max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.limits.max_body_bytes = max_body_bytes;
        self
    }

    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.permits = Arc::new(Semaphore::new(concurrency.clamp(1, Semaphore::MAX_PERMITS)));
        self
    }

    /// The largest number of requests one table field without `batch` sends for one
    /// operation, one request per distinct tuple of parent columns. Defaults to 100. An
    /// operation that needs more fails for that field with `validation-failed`.
    pub fn max_fan_out(mut self, max_fan_out: usize) -> Self {
        self.max_fan_out = max_fan_out;
        self
    }

    pub fn retry(mut self, times: usize, delay: Duration) -> Self {
        self.retry = (times, delay);
        self
    }

    pub fn max_retry_delay(mut self, max_retry_delay: Duration) -> Self {
        self.max_retry_delay = max_retry_delay;
        self
    }

    /// Polls the source of a subscription every `interval`. Defaults to one second.
    /// An interval below 10 milliseconds, including zero, counts as 10 milliseconds.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(MIN_POLL_INTERVAL);
        self
    }

    pub fn expose_error_body(mut self, expose: bool) -> Self {
        self.expose_error_body = expose;
        self
    }

    pub(super) fn exposes_error_body(&self) -> bool {
        self.expose_error_body
    }

    fn headers(
        &self,
        session: &rusuna::Session,
        client: Option<&ClientHeaders>,
    ) -> Result<HeaderMap, async_graphql::Error> {
        let mut headers = self.fixed_headers.clone();
        for (name, template) in self.session_headers.values() {
            if headers.contains_key(name) {
                continue;
            }
            let value = render(template, |_| Ok(Json::Null), session, Render::Header)?;
            let mut value = HeaderValue::from_bytes(value[0].as_bytes())
                .map_err(|_| invalid("invalid session header value"))?;
            value.set_sensitive(true);
            headers.insert(name.clone(), value);
        }
        if let Some(client) = client {
            for name in &self.forward {
                if !headers.contains_key(name) {
                    for value in client.0.get_all(name) {
                        headers.append(name.clone(), value.clone());
                    }
                }
            }
        }
        Ok(headers)
    }

    fn uri(
        &self,
        field: &RestField,
        value: impl Fn(&str) -> Result<Json, async_graphql::Error>,
        session: &rusuna::Session,
        batch_keys: &[&Json],
    ) -> Result<Uri, async_graphql::Error> {
        let mut path = self.url.path().trim_end_matches('/').to_string();
        for segment in &field.path {
            path.push('/');
            path.push_str(&render(segment, &value, session, Render::Path)?[0]);
        }
        let mut query = '?';
        for (name, template) in &field.query {
            let mut append = |values: Vec<String>| {
                for value in values {
                    path.push(query);
                    query = '&';
                    path.push_str(&utf8_percent_encode(name, ENCODE).to_string());
                    path.push('=');
                    path.push_str(&utf8_percent_encode(&value, ENCODE).to_string());
                }
            };
            if field
                .batch
                .as_ref()
                .is_some_and(|batch| &batch.query == name)
            {
                for key in batch_keys {
                    append(render(
                        template,
                        |_| Ok((*key).clone()),
                        session,
                        Render::Query,
                    )?);
                }
            } else {
                append(render(template, &value, session, Render::Query)?);
            }
        }
        let mut parts = self.url.clone().into_parts();
        parts.path_and_query = Some(
            path.parse()
                .map_err(|_| invalid("invalid REST request path"))?,
        );
        Uri::from_parts(parts).map_err(|_| invalid("invalid REST request URL"))
    }

    async fn request(
        &self,
        method: Method,
        uri: &Uri,
        headers: &HeaderMap,
        body: Option<Vec<u8>>,
    ) -> Upstream {
        self.request_with(
            method,
            uri,
            headers,
            body.map(Bytes::from),
            RequestKind::Rest,
        )
        .await
    }

    async fn request_with(
        &self,
        method: Method,
        uri: &Uri,
        headers: &HeaderMap,
        body: Option<Bytes>,
        kind: RequestKind<'_>,
    ) -> Upstream {
        use crate::http_client::Error as HttpError;
        let soap = matches!(kind, RequestKind::Soap { .. });
        let password = match kind {
            RequestKind::Soap { request, .. } => request.password(),
            RequestKind::Rest => None,
        };
        let (times, delay) =
            if matches!(kind, RequestKind::Soap { retry: true, .. }) || method == Method::GET {
                self.retry
            } else {
                (0, Duration::ZERO)
            };
        let mut retries = 0;
        loop {
            let permit = self
                .permits
                .acquire()
                .await
                .expect("REST source semaphore is open");
            let body = match kind {
                RequestKind::Soap { request, .. } => match request.envelope() {
                    Ok(xml) => Some(Bytes::from(xml)),
                    Err(error) => return Upstream::InvalidSoap(error),
                },
                RequestKind::Rest => body.clone(),
            };
            let response = self
                .client
                .request(method.clone(), uri, headers, body, self.limits)
                .await;
            drop(permit);
            let mut envelope = if soap {
                response.as_ref().ok().map(|response| {
                    Envelope::parse(
                        &response.body,
                        &response.headers,
                        self.limits.max_body_bytes,
                    )
                })
            } else {
                None
            };
            if let Some(Ok(fault)) =
                envelope.take_if(|result| result.as_ref().is_ok_and(Envelope::is_fault))
            {
                return Upstream::Soap(fault, Arc::new(response.unwrap().headers));
            }
            let retryable = match &response {
                Ok(response) => matches!(response.status.as_u16(), 429 | 502 | 503 | 504),
                Err(error) => matches!(error, HttpError::Connection(_)),
            };
            if retryable && retries < times {
                let retry_after = response
                    .as_ref()
                    .ok()
                    .filter(|response| matches!(response.status.as_u16(), 429 | 503))
                    .and_then(|response| {
                        paginate::retry_delay(&response.headers, SystemTime::now())
                    });
                if retry_after.is_none_or(|delay| delay <= self.max_retry_delay) {
                    retries += 1;
                    tokio::time::sleep(retry_after.unwrap_or(delay)).await;
                    continue;
                }
            }
            return match response {
                Err(HttpError::Timeout) => Upstream::Failed("timeout"),
                Err(HttpError::TooLarge(_)) => Upstream::Failed("too-large"),
                Err(HttpError::InvalidHeader) => Upstream::InvalidHeader,
                Err(_) => Upstream::Failed("connection"),
                Ok(response) if !response.status.is_success() => Upstream::Http {
                    status: response.status,
                    body: {
                        let mut body = match password {
                            Some(password) => soap_source::redact_password(
                                &String::from_utf8_lossy(&response.body),
                                password,
                            ),
                            None => {
                                let prefix = &response.body[..response.body.len().min(1024)];
                                String::from_utf8_lossy(prefix).into_owned()
                            }
                        };
                        if body.len() > 1024 {
                            body.truncate(body.floor_char_boundary(1024));
                        }
                        body
                    },
                },
                Ok(response) if soap => match envelope.unwrap() {
                    Ok(envelope) => Upstream::Soap(envelope, Arc::new(response.headers)),
                    Err("empty") => Upstream::Empty,
                    Err(reason) => Upstream::Failed(reason),
                },
                Ok(response)
                    if response.status == StatusCode::NO_CONTENT || response.body.is_empty() =>
                {
                    Upstream::Empty
                }
                Ok(response) if is_json(&response.headers) => {
                    serde_json::from_slice(&response.body)
                        .map(|value| Upstream::Json {
                            value,
                            headers: Arc::new(response.headers),
                        })
                        .unwrap_or(Upstream::Failed("unexpected-response"))
                }
                Ok(_) => Upstream::Failed("unexpected-response"),
            };
        }
    }
}

#[derive(Clone, Copy)]
enum RequestKind<'a> {
    Rest,
    Soap {
        request: &'a soap_source::Request,
        retry: bool,
    },
}

fn source_error(name: &str, message: &str) -> Error {
    Error::Rest {
        name: name.into(),
        message: message.into(),
    }
}

fn soap_source_error(name: &str, message: &str) -> Error {
    Error::Soap {
        name: name.into(),
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> async_graphql::Error {
    coded(message, "validation-failed")
}

#[derive(Clone, Copy)]
enum Render {
    Path,
    Query,
    Header,
    Xml,
}

fn render(
    template: &Template,
    field: impl Fn(&str) -> Result<Json, async_graphql::Error>,
    session: &rusuna::Session,
    mode: Render,
) -> Result<Vec<String>, async_graphql::Error> {
    let mut pieces = Vec::new();
    let mut list = None;
    let mut has_null = false;
    for part in &template.0 {
        let value = match part {
            TemplatePart::Literal(text) => {
                pieces.push(text.clone());
                continue;
            }
            TemplatePart::Field(name) => field(name)?,
            TemplatePart::Session(name) => session_value(session, name)?,
        };
        let text = match (mode, value) {
            (Render::Path, value) => {
                if value.is_null() || value.is_array() || value.is_object() {
                    return Err(invalid("a REST path marker requires a single value"));
                }
                let text = as_text(value);
                if matches!(text.as_str(), "" | "." | "..")
                    || text.contains('/')
                    || text.contains('\\')
                {
                    return Err(invalid("invalid REST path segment"));
                }
                utf8_percent_encode(&text, ENCODE).to_string()
            }
            (Render::Header, value) => header_text(value)?,
            (Render::Xml, Json::Null) if template.0.len() == 1 => {
                return Ok(Vec::new());
            }
            (Render::Xml, Json::Null) => String::new(),
            (Render::Query, Json::Null) => {
                has_null = true;
                String::new()
            }
            (Render::Query, Json::Array(values)) => {
                if list.replace((pieces.len(), values)).is_some() {
                    return Err(invalid("a REST query template can repeat one list"));
                }
                String::new()
            }
            (_, value) => as_text(value),
        };
        pieces.push(text);
    }
    if has_null {
        return Ok(Vec::new());
    }
    if let Some((index, values)) = list {
        let prefix = pieces[..index].concat();
        let suffix = pieces[index + 1..].concat();
        Ok(values
            .into_iter()
            .filter(|value| !value.is_null())
            .map(|value| format!("{prefix}{}{suffix}", as_text(value)))
            .collect())
    } else {
        Ok(vec![pieces.concat()])
    }
}

fn session_value(session: &rusuna::Session, name: &str) -> Result<Json, async_graphql::Error> {
    match session.variables.get(name) {
        Some(rusuna::Value::Null) => Ok(Json::Null),
        Some(rusuna::Value::Text(value)) => Ok(Json::String(value.clone())),
        Some(rusuna::Value::Int(value)) => Ok(Json::from(*value)),
        Some(rusuna::Value::Float(value)) if value.is_finite() => Ok(Json::from(*value)),
        Some(rusuna::Value::Bool(value)) => Ok(Json::from(*value)),
        Some(_) => Err(invalid("invalid REST session value")),
        None => Err(invalid(format!("missing session variable `{name}`"))),
    }
}

fn header_text(value: Json) -> async_graphql::Result<String> {
    if value.is_null() {
        return Err(invalid("a session header value is null"));
    }
    Ok(as_text(value))
}

pub(super) fn session_header_value(
    session: &rusuna::Session,
    name: &str,
) -> async_graphql::Result<String> {
    header_text(session_value(session, name)?)
}

fn input_key(field: &InputValueDefinition) -> &str {
    field
        .directives
        .iter()
        .find(|directive| directive.node.name.node == "column")
        .and_then(|directive| directive.node.get_argument("name"))
        .and_then(|value| match &value.node {
            Value::String(key) => Some(key.as_str()),
            _ => None,
        })
        .unwrap_or(field.name.node.as_str())
}

fn body_value(
    template: &BodyTemplate,
    field: &impl Fn(&str) -> Result<Json, async_graphql::Error>,
    session: &rusuna::Session,
) -> Result<Json, async_graphql::Error> {
    match template {
        BodyTemplate::Literal(value) => Ok(value.clone()),
        BodyTemplate::Field(name) => field(name),
        BodyTemplate::Session(name) => session_value(session, name),
        BodyTemplate::Array(values) => values
            .iter()
            .map(|value| body_value(value, field, session))
            .collect::<Result<_, _>>()
            .map(Json::Array),
        BodyTemplate::Object(values) => body_object(values, field, session).map(Json::Object),
    }
}

fn body_object(
    template: &BTreeMap<String, BodyTemplate>,
    field: &impl Fn(&str) -> Result<Json, async_graphql::Error>,
    session: &rusuna::Session,
) -> Result<serde_json::Map<String, Json>, async_graphql::Error> {
    template
        .iter()
        .map(|(name, value)| Ok((name.clone(), body_value(value, field, session)?)))
        .collect()
}

fn as_text(value: Json) -> String {
    match value {
        Json::String(value) => value,
        value => value.to_string(),
    }
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let media = value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            media == "application/json"
                || media.rsplit_once('/').is_some_and(|(kind, subtype)| {
                    !kind.is_empty() && subtype.len() > 5 && subtype.ends_with("+json")
                })
        })
}

type TableCall = ((String, String), Vec<Json>);

#[derive(Clone, PartialEq, Eq, Hash)]
struct Call {
    limits: Limits,
    retry: (usize, Duration),
    max_retry_delay: Duration,
    table: Option<TableCall>,
    uri: Uri,
    headers: Vec<(HeaderName, Vec<HeaderValue>)>,
    soap: Option<(String, Arc<soap_source::Request>)>,
}

impl Call {
    fn new(source: &RestSource, uri: Uri, headers: &HeaderMap, table: Option<TableCall>) -> Self {
        let mut keys: Vec<_> = headers.keys().collect();
        keys.sort_unstable_by_key(|name| name.as_str());
        Self {
            limits: source.limits,
            retry: source.retry,
            max_retry_delay: source.max_retry_delay,
            table,
            uri,
            soap: None,
            headers: keys
                .into_iter()
                .map(|name| {
                    (
                        name.clone(),
                        headers.get_all(name).into_iter().cloned().collect(),
                    )
                })
                .collect(),
        }
    }
}

enum Upstream {
    Soap(Envelope, Arc<HeaderMap>),
    Json {
        value: Json,
        headers: Arc<HeaderMap>,
    },
    Empty,
    Http {
        status: StatusCode,
        body: String,
    },
    Failed(&'static str),
    InvalidHeader,
    InvalidSoap(async_graphql::Error),
}

fn unexpected() -> async_graphql::Error {
    unexpected_response(false)
}

fn unexpected_response(soap: bool) -> async_graphql::Error {
    if soap {
        soap_source::failure("unexpected-response")
    } else {
        failure("unexpected-response")
    }
}

fn failure(reason: &'static str) -> async_graphql::Error {
    coded(
        "the REST source response could not be used",
        "rest-source-error",
    )
    .extend_with(|_, e| e.set("reason", reason))
}

fn status_error(status: StatusCode, body: Option<&str>, soap: bool) -> async_graphql::Error {
    let (message, code) = if soap {
        (
            "the SOAP source returned an unsuccessful status",
            "soap-source-error",
        )
    } else {
        (
            "the REST source returned an unsuccessful status",
            "rest-source-error",
        )
    };
    coded(message, code).extend_with(|_, e| {
        let mut http = BTreeMap::from([(Name::new("status"), Value::from(status.as_u16()))]);
        if let Some(body) = body {
            http.insert(Name::new("body"), Value::from(body));
        }
        e.set("http", Value::Object(http.into_iter().collect()));
    })
}

type Calls = HashMap<Call, Arc<OnceCell<Arc<Upstream>>>>;

async fn cached_get(
    state: &RestRequest,
    source: &RestSource,
    uri: Uri,
    headers: &HeaderMap,
    table: Option<TableCall>,
) -> Arc<Upstream> {
    let key = Call::new(source, uri.clone(), headers, table);
    let calls = state.calls.lock().unwrap().clone();
    get(&calls, key, source, headers).await
}

async fn get(
    calls: &Mutex<Calls>,
    key: Call,
    source: &RestSource,
    headers: &HeaderMap,
) -> Arc<Upstream> {
    let request = match &key.soap {
        Some((_, request)) => source.request_with(
            Method::POST,
            &key.uri,
            headers,
            None,
            RequestKind::Soap {
                request,
                retry: true,
            },
        ),
        None => source.request_with(Method::GET, &key.uri, headers, None, RequestKind::Rest),
    };
    cached_call(calls, key.clone(), request).await
}

async fn cached_call(
    calls: &Mutex<Calls>,
    key: Call,
    request: impl Future<Output = Upstream>,
) -> Arc<Upstream> {
    let cached = calls.lock().await.entry(key).or_default().clone();
    cached
        .get_or_init(async || Arc::new(request.await))
        .await
        .clone()
}

struct Reply<'a> {
    body: &'a Json,
    value: &'a Json,
    headers: &'a Arc<HeaderMap>,
}

impl<'a> Reply<'a> {
    fn metadata(&self, wrapped: bool) -> Option<Arc<ResponseMetadata>> {
        wrapped.then(|| {
            Arc::new(ResponseMetadata {
                body: self.value.clone(),
                headers: self.headers.clone(),
            })
        })
    }

    fn output(self, wrapped: bool) -> RestValue<'a> {
        RestValue::new(Cow::Borrowed(self.value), self.metadata(wrapped))
    }
}

struct ResponseMetadata {
    body: Json,
    headers: Arc<HeaderMap>,
}

struct RestValue<'a> {
    value: Cow<'a, Json>,
    metadata: Option<Arc<ResponseMetadata>>,
    soap: bool,
}

impl<'a> RestValue<'a> {
    fn new(value: Cow<'a, Json>, metadata: Option<Arc<ResponseMetadata>>) -> Self {
        let value = if metadata.is_some() && !value.is_object() {
            Cow::Owned(Json::Object(Default::default()))
        } else {
            value
        };
        Self {
            value,
            metadata,
            soap: false,
        }
    }

    fn into_owned(self) -> RestValue<'static> {
        RestValue {
            value: Cow::Owned(self.value.into_owned()),
            metadata: self.metadata,
            soap: self.soap,
        }
    }

    fn borrowed(&self) -> RestValue<'_> {
        RestValue {
            value: Cow::Borrowed(&self.value),
            metadata: self.metadata.clone(),
            soap: self.soap,
        }
    }
}

impl<'a> From<&'a Json> for RestValue<'a> {
    fn from(value: &'a Json) -> Self {
        Self::new(Cow::Borrowed(value), None)
    }
}

impl From<Json> for RestValue<'static> {
    fn from(value: Json) -> Self {
        Self::new(Cow::Owned(value), None)
    }
}

fn header_value(
    headers: &HeaderMap,
    name: &str,
    ty: &str,
    soap: bool,
) -> async_graphql::Result<Json> {
    let unexpected = || unexpected_response(soap);
    let Some(value) = headers.get(name) else {
        return Ok(Json::Null);
    };
    let text = std::str::from_utf8(value.as_bytes()).map_err(|_| unexpected())?;
    match ty {
        "String" => Some(Json::from(text)),
        "Int" => text.parse::<i32>().ok().map(Json::from),
        "Float" => text
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Json::Number),
        "Boolean" => text.parse::<bool>().ok().map(Json::from),
        _ => unreachable!(),
    }
    .ok_or_else(unexpected)
}

fn response_json<'a>(
    source: &RestSource,
    field: &RestField,
    response: &'a Upstream,
    allow_not_found: bool,
) -> async_graphql::Result<Option<Reply<'a>>> {
    match response {
        Upstream::Empty => Ok(None),
        Upstream::Http {
            status: StatusCode::NOT_FOUND,
            ..
        } if allow_not_found && field.not_found_null => Ok(None),
        Upstream::Http { status, body } => Err(status_error(
            *status,
            source.expose_error_body.then_some(body.as_str()),
            false,
        )),
        Upstream::Failed(reason) => Err(failure(reason)),
        Upstream::InvalidHeader => Err(invalid("invalid REST request header")),
        Upstream::Soap(..) | Upstream::InvalidSoap(_) => unreachable!(),
        Upstream::Json {
            value: body,
            headers,
        } => {
            let value = field
                .result
                .iter()
                .try_fold(body, |value, key| value.get(key).ok_or_else(unexpected))?;
            Ok(Some(Reply {
                body,
                value,
                headers,
            }))
        }
    }
}

fn empty_value(ty: &Type, soap: bool) -> async_graphql::Result<Option<FieldValue<'static>>> {
    if ty.nullable {
        Ok(None)
    } else if matches!(&ty.base, BaseType::Named(name) if name == "Boolean") {
        Ok(Some(FieldValue::value(true)))
    } else {
        Err(unexpected_response(soap))
    }
}

#[derive(Default)]
struct RestRequest {
    calls: SyncMutex<Arc<Mutex<Calls>>>,
    prepared: SyncMutex<HashMap<String, batch::Outcome>>,
    null_paths: SyncMutex<BTreeSet<String>>,
    provided_variables: BTreeSet<Name>,
    subscribed: Arc<AtomicBool>,
    errors: SyncMutex<Vec<ServerError>>,
}

impl RestRequest {
    fn null_at(&self, path: String) {
        self.null_paths.lock().unwrap().insert(path);
    }

    fn is_null(&self, path: &str) -> bool {
        self.null_paths.lock().unwrap().contains(path)
    }
}

pub(super) struct RestExecution;

impl ExtensionFactory for RestExecution {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(RestExtension::default())
    }
}

#[derive(Default)]
struct RestExtension {
    subscribed: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Extension for RestExtension {
    fn subscribe<'s>(
        &self,
        ctx: &ExtensionContext<'_>,
        stream: BoxStream<'s, Response>,
        next: NextSubscribe<'_>,
    ) -> BoxStream<'s, Response> {
        let subscribed = self.subscribed.clone();
        let mut previous = None;
        next.run(ctx, stream)
            .filter(move |response| {
                let subscribed = subscribed.load(Ordering::Relaxed);
                let changed = !subscribed
                    || !response.errors.is_empty()
                    || previous.as_ref() != Some(&response.data);
                if changed && subscribed {
                    previous = Some(response.data.clone());
                }
                std::future::ready(changed)
            })
            .boxed()
    }

    async fn prepare_request(
        &self,
        ctx: &ExtensionContext<'_>,
        request: Request,
        next: NextPrepareRequest<'_>,
    ) -> ServerResult<Request> {
        let state = RestRequest {
            provided_variables: request.variables.keys().cloned().collect(),
            subscribed: self.subscribed.clone(),
            ..RestRequest::default()
        };
        next.run(ctx, request.data(state)).await
    }

    async fn resolve(
        &self,
        ctx: &ExtensionContext<'_>,
        info: ResolveInfo<'_>,
        next: NextResolve<'_>,
    ) -> ServerResult<Option<Value>> {
        let Some(state) = ctx.data_opt::<RestRequest>() else {
            return next.run(ctx, info).await;
        };
        let path = *info.path_node;
        let key = path.to_string();
        let required = info.return_type.ends_with('!');
        let value = if state.is_null(&key) {
            Ok(None)
        } else {
            next.run(ctx, info).await
        };
        if state.is_null(&key) {
            if required {
                state.null_at(path_key(path.parent));
            }
            return Ok(Some(Value::Null));
        }
        value
    }

    async fn execute(
        &self,
        ctx: &ExtensionContext<'_>,
        name: Option<&str>,
        next: NextExecute<'_>,
    ) -> Response {
        let mut response = next.run(ctx, name).await;
        if let Some(state) = ctx.data_opt::<RestRequest>() {
            if state.is_null("") {
                response.data = Value::Null;
            }
            if self.subscribed.load(Ordering::Relaxed) {
                response.errors.append(&mut state.errors.lock().unwrap());
            }
        }
        response
    }
}

fn path_key(path: Option<&QueryPathNode<'_>>) -> String {
    path.map(ToString::to_string).unwrap_or_default()
}

#[derive(Default)]
pub(super) struct RestRuntime {
    sources: BTreeMap<String, RestSource>,
    soap_sources: BTreeMap<String, SoapSource>,
    inputs: BTreeMap<String, InputObjectType>,
    enums: BTreeMap<String, BTreeSet<String>>,
    remote_relations: BTreeMap<(String, String), remote::Relation>,
    #[cfg(feature = "postgres")]
    multiplexed: relation::MultiplexedCache,
}

struct RestRow {
    value: Json,
    metadata: Option<Arc<ResponseMetadata>>,
    relations: Arc<relation::Outcomes>,
    soap: bool,
}

impl RestRow {
    fn column(&self, field: &str, key: &str) -> &Json {
        column_value(&self.value, field, key, self.soap).unwrap_or(&Json::Null)
    }
}

fn response_key<'a>(field: &'a str, key: &'a str, soap: bool) -> &'a str {
    if soap { field } else { key }
}

fn column_value<'a>(row: &'a Json, field: &str, key: &str, soap: bool) -> Option<&'a Json> {
    row.get(response_key(field, key, soap))
}

impl RestRuntime {
    pub(super) fn new(
        schema: &rusuna::Schema,
        sources: Vec<RestSource>,
        soap_sources: Vec<SoapSource>,
        types: &BTreeMap<String, TypeKind>,
        remote_relations: BTreeMap<(String, String), remote::Relation>,
    ) -> Result<Self, Error> {
        let mut runtime = Self {
            remote_relations,
            ..Self::default()
        };
        for source in sources {
            let name = source.name.clone();
            if runtime.sources.insert(name.clone(), source).is_some() {
                return Err(source_error(&name, "source name is repeated"));
            }
        }
        for source in soap_sources {
            let name = source.transport.name.clone();
            if runtime.soap_sources.insert(name.clone(), source).is_some() {
                return Err(soap_source_error(&name, "source name is repeated"));
            }
        }
        for (key, field) in &schema.rest_catalog().fields {
            if let Some(soap) = schema.rest_catalog().soap_field(key) {
                let source = runtime.soap_sources.get(&field.source).ok_or_else(|| {
                    soap_source_error(
                        &field.source,
                        "source is referenced in SDL and needs Builder::soap",
                    )
                })?;
                if source.addressing && soap.action.trim().is_empty() {
                    return Err(soap_source_error(
                        &field.source,
                        &format!(
                            "WS-Addressing requires a non-empty @soap action on {}.{}",
                            key.0, key.1
                        ),
                    ));
                }
            } else if !runtime.sources.contains_key(&field.source) {
                return Err(source_error(
                    &field.source,
                    "source is referenced in SDL and needs Builder::rest",
                ));
            }
        }
        if schema.rest_catalog().fields.is_empty() {
            return Ok(runtime);
        }
        runtime.enums.clone_from(&schema.rest_catalog().enums);
        for (name, kind) in types {
            if let TypeKind::InputObject(input) = kind {
                runtime.inputs.insert(name.clone(), input.clone());
            }
        }
        Ok(runtime)
    }

    pub(super) fn field(
        shared: &Arc<Shared>,
        owner: &str,
        definition: &FieldDefinition,
    ) -> Option<Field> {
        let catalog = shared.schema.rest_catalog();
        let name = definition.name.node.to_string();
        let field_key = (owner.into(), name.clone());
        let call = catalog.fields.get(&field_key);
        let key = catalog.objects.get(owner).and_then(|keys| keys.get(&name));
        #[cfg(feature = "postgres")]
        let relation = catalog
            .relations
            .get(&(owner.into(), name.clone()))
            .map(|relation| relation.list);
        let remote_shape = shared
            .rest
            .remote_relations
            .get(&(owner.into(), name.clone()))
            .map(remote::Relation::shape);
        let related_shape = remote_shape;
        #[cfg(feature = "postgres")]
        let related_shape = relation.map(|_| Shape::Object).or(related_shape);
        let response = catalog
            .response_fields
            .get(owner)
            .and_then(|fields| fields.get(&name));
        if call.is_none() && key.is_none() && related_shape.is_none() && response.is_none() {
            return filter::aggregate_field(shared, owner, definition);
        }
        let prepared =
            call.is_some_and(|call| call.table_columns.is_some() || call.batch.is_some());
        let soap = catalog.soap_field(&field_key).is_some();
        let mutation = call.is_some_and(|call| {
            if soap {
                owner == shared.mutation
            } else {
                call.method != RestMethod::Get
            }
        });
        let shared = shared.clone();
        let owner = owner.to_string();
        let spec = Arc::new(definition.clone());
        let key = key.cloned();
        let response = response.cloned();
        let mut field = Field::new(name, type_ref(&definition.ty.node), move |ctx| {
            let shared = shared.clone();
            let spec = spec.clone();
            let key = key.clone();
            let response = response.clone();
            let owner = owner.clone();
            FieldFuture::new(async move {
                let state = ctx.data::<RestRequest>()?;
                if let Some(shape) = related_shape {
                    let row = ctx.parent_value.try_downcast_ref::<RestRow>()?;
                    let path = path_key(ctx.path_node.as_ref());
                    return match row.relations.get(&path) {
                        Some(Ok(value)) => {
                            if remote_shape.is_some() {
                                remote_nulls(&ctx, state, path, &spec.ty.node, value);
                            }
                            Ok(borrowed(value, shape))
                        }
                        Some(Err(error)) => {
                            report(&ctx, error.clone(), &[]);
                            state.null_at(path);
                            Ok(None)
                        }
                        #[cfg(feature = "postgres")]
                        None if relation == Some(true) => {
                            Ok(Some(FieldValue::list([] as [FieldValue<'_>; 0])))
                        }
                        None => Ok(None),
                    };
                }
                if let Some(key) = key {
                    let row = ctx.parent_value.try_downcast_ref::<RestRow>()?;
                    let mut value = RestValue::from(row.column(spec.name.node.as_str(), &key.key));
                    value.soap = row.soap;
                    return Ok(shared.rest.output(
                        &shared,
                        &ctx,
                        state,
                        &spec.ty.node,
                        value,
                        row.relations.clone(),
                    ));
                }
                let result = match response {
                    Some(response) => {
                        let row = ctx.parent_value.try_downcast_ref::<RestRow>()?;
                        let metadata = || {
                            row.metadata
                                .as_deref()
                                .ok_or_else(|| unexpected_response(row.soap))
                        };
                        match response {
                            RestResponseField::SoapHeader { .. } => {
                                let mut value = RestValue::from(
                                    row.column(spec.name.node.as_str(), spec.name.node.as_str()),
                                );
                                value.soap = true;
                                Ok(shared.rest.output(
                                    &shared,
                                    &ctx,
                                    state,
                                    &spec.ty.node,
                                    value,
                                    row.relations.clone(),
                                ))
                            }
                            RestResponseField::Body => {
                                shared
                                    .rest
                                    .complete(
                                        &shared,
                                        &ctx,
                                        &spec.ty.node,
                                        (&metadata()?.body).into(),
                                        None,
                                    )
                                    .await
                            }
                            RestResponseField::Header(name) => header_value(
                                &metadata()?.headers,
                                &name,
                                named(&spec.ty.node),
                                row.soap,
                            )
                            .map(|value| {
                                shared.rest.output(
                                    &shared,
                                    &ctx,
                                    state,
                                    &spec.ty.node,
                                    value.into(),
                                    row.relations.clone(),
                                )
                            }),
                        }
                    }
                    None if prepared => {
                        let outcome = state
                            .prepared
                            .lock()
                            .unwrap()
                            .get(&path_key(ctx.path_node.as_ref()))
                            .cloned()
                            .unwrap_or_else(|| Err(unexpected_response(soap)));
                        match outcome {
                            Ok(Some(value)) => {
                                async {
                                    let call = &shared.schema.rest_catalog().fields
                                        [&(owner, spec.name.node.to_string())];
                                    let plan = filter::Plan::new(
                                        &shared,
                                        &ctx,
                                        call,
                                        session(&shared.role, &ctx)?,
                                        soap,
                                    )?;
                                    shared
                                        .rest
                                        .complete_call(&shared, &ctx, plan, value.borrowed(), None)
                                        .await
                                }
                                .await
                            }
                            Ok(None) => empty_value(&spec.ty.node, soap),
                            Err(error) => Err(error),
                        }
                    }
                    None if mutation => {
                        ctx.data::<Arc<Slot>>()?
                            .resolve(&ctx, async |slot| {
                                shared
                                    .rest
                                    .call(&shared, &owner, &spec, &ctx, state, Some(slot))
                                    .await
                            })
                            .await
                    }
                    None => {
                        shared
                            .rest
                            .call(&shared, &owner, &spec, &ctx, state, None)
                            .await
                    }
                };
                match result {
                    Ok(value) => Ok(value),
                    Err(error) => {
                        report(&ctx, error, &[]);
                        state.null_at(path_key(ctx.path_node.as_ref()));
                        Ok(None)
                    }
                }
            })
        });
        for argument in &definition.arguments {
            field = field.argument(input_value(
                &argument.node,
                type_ref(&argument.node.ty.node),
            ));
        }
        Some(field)
    }

    async fn call(
        &self,
        shared: &Shared,
        owner: &str,
        definition: &FieldDefinition,
        ctx: &ResolverContext<'_>,
        state: &RestRequest,
        transaction_state: Option<&mut State>,
    ) -> async_graphql::Result<Option<FieldValue<'static>>> {
        let catalog = shared.schema.rest_catalog();
        let field_key = (owner.into(), definition.name.node.to_string());
        let field = &catalog.fields[&field_key];
        let session = session(&shared.role, ctx)?;
        let soap = self.soap_execution(catalog, &field_key);
        let plan = filter::Plan::new(shared, ctx, field, session, soap.is_some())?;
        let find_argument = |name: &str| {
            definition
                .arguments
                .iter()
                .find(|arg| arg.node.name.node == name)
        };
        let value = |name: &str| {
            let argument = find_argument(name);
            if soap.is_some()
                && let Some(argument) = argument
            {
                return Ok(self
                    .argument_value(ctx, state, &argument.node, true)?
                    .unwrap_or(Json::Null));
            }
            if let Some(column) = catalog.objects.get(owner).and_then(|keys| keys.get(name)) {
                let value = ctx
                    .parent_value
                    .downcast_ref::<RestRow>()
                    .map(|parent| parent.column(name, &column.key))
                    .unwrap_or(&Json::Null);
                if value.is_null() {
                    return Ok(Json::Null);
                }
                let unexpected = || {
                    unexpected_response(
                        ctx.parent_value
                            .downcast_ref::<RestRow>()
                            .is_some_and(|row| row.soap),
                    )
                };
                return self
                    .scalar(named(&column.ty), value)
                    .ok_or_else(unexpected)?
                    .into_json()
                    .map_err(|_| unexpected());
            }
            let argument = argument.unwrap();
            Ok(self
                .argument_value(ctx, state, &argument.node, false)?
                .unwrap_or(Json::Null))
        };
        if let Some(soap) = &soap {
            let argument = |name: &str| {
                self.argument_value(ctx, state, &find_argument(name).unwrap().node, true)
            };
            let render = |template: &Template| {
                Ok(render(template, value, session, Render::Xml)?
                    .into_iter()
                    .next())
            };
            let headers = soap.headers(session, ctx.data_opt::<ClientHeaders>())?;
            let value = if owner == shared.mutation {
                let (call, headers) = soap.request(headers, session, argument, render, None)?;
                let request = &call.soap.unwrap().1;
                let response = soap
                    .transport()
                    .request_with(
                        Method::POST,
                        &call.uri,
                        &headers,
                        None,
                        RequestKind::Soap {
                            request,
                            retry: false,
                        },
                    )
                    .await;
                soap.response(&response, &field.output, None)?.value
            } else {
                soap.fetch(state, &headers, session, argument, render)
                    .await?
            };
            return match value {
                Some(value) => {
                    self.complete_call(shared, ctx, plan, value, transaction_state)
                        .await
                }
                None => empty_value(&definition.ty.node, true),
            };
        }
        let source = &self.sources[&field.source];
        let uri = source.uri(field, value, session, &[])?;
        let mut headers = source.headers(session, ctx.data_opt::<ClientHeaders>())?;
        let upstream;
        let cached;
        let wrapped = catalog.response_fields.contains_key(named(&field.output));
        let value = if field.paginate.is_some() {
            paginate::fetch(state, source, field, uri, &headers, None).await?
        } else if field.method == RestMethod::Get {
            cached = cached_get(state, source, uri, &headers, None).await;
            response_json(source, field, &cached, true)?.map(|reply| reply.output(wrapped))
        } else {
            let body = match &field.body {
                Some(template) => body_object(template, &value, session)?,
                None => definition
                    .arguments
                    .iter()
                    .filter(|arg| {
                        !field.filter
                            || !matches!(
                                arg.node.name.node.as_str(),
                                "where" | "order_by" | "limit" | "offset"
                            )
                    })
                    .filter_map(|argument| {
                        self.argument_value(ctx, state, &argument.node, false)
                            .transpose()
                            .map(|value| {
                                value.map(|value| (input_key(&argument.node).to_owned(), value))
                            })
                    })
                    .collect::<Result<_, _>>()?,
            };
            let body = serde_json::to_vec(&body).map_err(|_| invalid("invalid REST body"))?;
            headers
                .entry(CONTENT_TYPE)
                .or_insert(HeaderValue::from_static("application/json"));
            let method = match field.method {
                RestMethod::Post => Method::POST,
                RestMethod::Put => Method::PUT,
                RestMethod::Patch => Method::PATCH,
                RestMethod::Delete => Method::DELETE,
                RestMethod::Get => unreachable!(),
            };
            upstream = source.request(method, &uri, &headers, Some(body)).await;
            response_json(source, field, &upstream, true)?.map(|reply| reply.output(wrapped))
        };
        let ty = &definition.ty.node;
        match value {
            Some(value) => {
                self.complete_call(shared, ctx, plan, value, transaction_state)
                    .await
            }
            None => empty_value(ty, false),
        }
    }

    async fn complete_call(
        &self,
        shared: &Shared,
        ctx: &ResolverContext<'_>,
        plan: filter::Plan<'_>,
        mut value: RestValue<'_>,
        transaction_state: Option<&mut State>,
    ) -> async_graphql::Result<Option<FieldValue<'static>>> {
        let ty = &plan.field.output;
        if !plan.active() {
            return self
                .complete(shared, ctx, ty, value, transaction_state)
                .await;
        }
        self.validate_response(shared.schema.rest_catalog(), ty, &value.value, value.soap)?;
        let filtered = plan.apply(value.value.into_owned(), ty);
        if filtered.is_null() {
            return Ok(None);
        }
        if plan.field.aggregate {
            return Ok(Some(FieldValue::owned_any(Arc::new(
                filter::AggregateRows {
                    value: filtered,
                    permission_limit: plan.permission_limit,
                    soap: value.soap,
                },
            ))));
        }
        value.value = Cow::Owned(filtered);
        self.complete(shared, ctx, ty, value, transaction_state)
            .await
    }

    fn validate_response(
        &self,
        catalog: &rusuna::RestCatalog,
        ty: &Type,
        value: &Json,
        soap: bool,
    ) -> async_graphql::Result<()> {
        let unexpected = || unexpected_response(soap);
        if value.is_null() {
            return if ty.nullable {
                Ok(())
            } else {
                Err(unexpected())
            };
        }
        match &ty.base {
            BaseType::List(item) => {
                for value in value.as_array().ok_or_else(unexpected)? {
                    self.validate_response(catalog, item, value, soap)?;
                }
            }
            BaseType::Named(name) => {
                if let Some(columns) = catalog.objects.get(name.as_str()) {
                    value.as_object().ok_or_else(unexpected)?;
                    for (name, column) in columns {
                        self.validate_response(
                            catalog,
                            &column.ty,
                            column_value(value, name, &column.key, soap).unwrap_or(&Json::Null),
                            soap,
                        )?;
                    }
                } else if name == "DateTime" {
                    value
                        .as_str()
                        .and_then(filter::date_time)
                        .ok_or_else(unexpected)?;
                } else if name != "JSON" && self.scalar(name, value).is_none() {
                    return Err(unexpected());
                }
            }
        }
        Ok(())
    }

    async fn complete(
        &self,
        shared: &Shared,
        ctx: &ResolverContext<'_>,
        ty: &Type,
        value: RestValue<'_>,
        transaction_state: Option<&mut State>,
    ) -> async_graphql::Result<Option<FieldValue<'static>>> {
        let state = ctx.data::<RestRequest>()?;
        #[cfg(not(feature = "postgres"))]
        let _ = transaction_state;
        let relations = relation::collect(
            shared,
            ctx,
            ty,
            &value,
            #[cfg(feature = "postgres")]
            transaction_state,
        )
        .await?;
        Ok(self.output(shared, ctx, state, ty, value, Arc::new(relations)))
    }

    fn argument_value(
        &self,
        ctx: &ResolverContext<'_>,
        state: &RestRequest,
        argument: &InputValueDefinition,
        soap: bool,
    ) -> async_graphql::Result<Option<Json>> {
        let omitted = |syntax: Option<&InputSyntax>| {
            matches!(syntax, Some(InputSyntax::Variable(name)) if !state.provided_variables.contains(name)
                && ctx.query_env.operation.node.variable_definitions.iter().any(|definition|
                    &definition.node.name.node == name && definition.node.default_value.is_none()))
        };
        let name = argument.name.node.as_str();
        let syntax = ctx.item.node.get_argument(name).map(|value| &value.node);
        let value = (!omitted(syntax))
            .then(|| ctx.args.get(name).map(|value| value.as_value()))
            .flatten()
            .or_else(|| argument.default_value.as_ref().map(|value| &value.node));
        value
            .map(|value| self.argument(&argument.ty.node, value, syntax, &omitted, soap, 0))
            .transpose()
    }

    fn argument(
        &self,
        ty: &Type,
        value: &Value,
        syntax: Option<&InputSyntax>,
        omitted: &impl Fn(Option<&InputSyntax>) -> bool,
        soap: bool,
        depth: usize,
    ) -> Result<Json, async_graphql::Error> {
        if depth > rusuna::MAX_DOCUMENT_DEPTH {
            return Err(invalid("REST argument nesting limit exceeded"));
        }
        if *value == Value::Null {
            return Ok(Json::Null);
        }
        if let BaseType::List(inner) = &ty.base {
            let values = match value {
                Value::List(values) => values.as_slice(),
                value => std::slice::from_ref(value),
            };
            return values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    let item = match syntax {
                        Some(InputSyntax::List(items)) => items.get(index),
                        syntax if index == 0 => syntax,
                        _ => None,
                    };
                    self.argument(inner, value, item, omitted, soap, depth + 1)
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Json::Array);
        }
        if let Some(input) = self.inputs.get(named(ty))
            && let Value::Object(values) = value
        {
            return input
                .fields
                .iter()
                .filter_map(|field| {
                    let field = &field.node;
                    let name = &field.name.node;
                    let syntax = match syntax {
                        Some(InputSyntax::Object(fields)) => fields.get(name),
                        _ => None,
                    };
                    let provided = values.get(name).filter(|_| !omitted(syntax));
                    let value = provided
                        .or_else(|| field.default_value.as_ref().map(|default| &default.node));
                    value.map(|value| {
                        let key = if soap {
                            name.as_str()
                        } else {
                            input_key(field)
                        };
                        self.argument(&field.ty.node, value, syntax, omitted, soap, depth + 1)
                            .map(|value| (key.to_owned(), value))
                    })
                })
                .collect::<Result<serde_json::Map<_, _>, _>>()
                .map(Json::Object);
        }
        value
            .clone()
            .into_json()
            .map_err(|_| invalid("invalid REST argument value"))
    }

    fn scalar(&self, name: &str, value: &Json) -> Option<Value> {
        if let Some(values) = self.enums.get(name) {
            return value
                .as_str()
                .filter(|key| values.contains(*key))
                .map(|key| Value::Enum(Name::new(key)));
        }
        match name {
            "Int" => value
                .as_f64()
                .filter(|num| {
                    num.fract() == 0.0 && *num >= f64::from(i32::MIN) && *num <= f64::from(i32::MAX)
                })
                .map(|num| Value::from(num as i32)),
            "Float" if value.is_number() => Some(scalar_value(value)),
            "String" | "DateTime" => value.as_str().map(Value::from),
            "Boolean" => value.as_bool().map(Value::from),
            "ID" => value.as_str().map(Value::from).or_else(|| {
                let number = value.as_number()?;
                let id = if number.is_i64() || number.is_u64() {
                    number.to_string()
                } else {
                    format!("{:.0}", number.as_f64().filter(|num| num.fract() == 0.0)?)
                };
                Some(Value::from(id))
            }),
            "JSON" => Some(scalar_value(value)),
            _ => None,
        }
    }

    fn output(
        &self,
        shared: &Shared,
        ctx: &ResolverContext<'_>,
        state: &RestRequest,
        ty: &Type,
        value: RestValue<'_>,
        relations: Arc<relation::Outcomes>,
    ) -> Option<FieldValue<'static>> {
        let mut output = Output {
            rest: self,
            catalog: shared.schema.rest_catalog(),
            ctx,
            state,
            indices: Vec::new(),
            relations,
            metadata: value.metadata,
            soap: value.soap,
        };
        match output.convert(ty, &value.value) {
            Ok(value) => value,
            Err(()) => {
                state.null_at(path_key(ctx.path_node.as_ref()));
                None
            }
        }
    }
}

struct Output<'a, 'ctx> {
    rest: &'a RestRuntime,
    catalog: &'a rusuna::RestCatalog,
    ctx: &'a ResolverContext<'ctx>,
    state: &'a RestRequest,
    indices: Vec<usize>,
    relations: Arc<relation::Outcomes>,
    metadata: Option<Arc<ResponseMetadata>>,
    soap: bool,
}

impl Output<'_, '_> {
    fn unexpected(&self) -> async_graphql::Error {
        unexpected_response(self.soap)
    }

    fn convert(&mut self, ty: &Type, value: &Json) -> Result<Option<FieldValue<'static>>, ()> {
        let converted = if value.is_null() {
            if ty.nullable {
                return Ok(None);
            }
            Err(self.unexpected())
        } else {
            match &ty.base {
                BaseType::Named(name) => self.named(name, value),
                BaseType::List(inner) => {
                    if let Some(items) = value.as_array() {
                        let mut values = Vec::with_capacity(items.len());
                        for (index, item) in items.iter().enumerate() {
                            self.indices.push(index);
                            let result = self.convert(inner, item);
                            let value = match result {
                                Ok(Some(value)) => value,
                                Ok(None) => {
                                    let mut path = path_key(self.ctx.path_node.as_ref());
                                    for index in &self.indices {
                                        write!(path, ".{index}").unwrap();
                                    }
                                    self.state.null_at(path);
                                    FieldValue::NULL
                                }
                                Err(()) => {
                                    self.indices.pop();
                                    return if ty.nullable { Ok(None) } else { Err(()) };
                                }
                            };
                            self.indices.pop();
                            values.push(value);
                        }
                        return Ok(Some(FieldValue::list(values)));
                    }
                    Err(self.unexpected())
                }
            }
        };
        match converted {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                report(self.ctx, error, &self.indices);
                if ty.nullable { Ok(None) } else { Err(()) }
            }
        }
    }

    fn named(&self, name: &str, value: &Json) -> Result<FieldValue<'static>, async_graphql::Error> {
        if self.catalog.objects.contains_key(name) {
            return value
                .is_object()
                .then(|| {
                    FieldValue::owned_any(RestRow {
                        value: value.clone(),
                        metadata: self.metadata.clone(),
                        relations: self.relations.clone(),
                        soap: self.soap,
                    })
                })
                .ok_or_else(|| self.unexpected());
        }
        self.rest
            .scalar(name, value)
            .map(FieldValue::value)
            .ok_or_else(|| self.unexpected())
    }
}

fn report(ctx: &ResolverContext<'_>, error: async_graphql::Error, indices: &[usize]) {
    let mut error = ctx.set_error_path(error.into_server_error(ctx.item.pos));
    error
        .path
        .extend(indices.iter().copied().map(PathSegment::Index));
    match ctx.data_opt::<RestRequest>() {
        Some(state) if state.subscribed.load(Ordering::Relaxed) => {
            state.errors.lock().unwrap().push(error);
        }
        _ => ctx.add_error(error),
    }
}

fn remote_nulls(
    ctx: &ResolverContext<'_>,
    state: &RestRequest,
    path: String,
    ty: &Type,
    value: &Json,
) {
    if value.is_null() && !ty.nullable {
        report(
            ctx,
            coded(
                "the remote relationship returned null",
                "remote-schema-error",
            ),
            &[],
        );
        state.null_at(path);
    } else if let BaseType::List(inner) = &ty.base
        && let Some(values) = value.as_array()
    {
        for (index, _) in values
            .iter()
            .enumerate()
            .filter(|(_, value)| value.is_null())
        {
            if !inner.nullable {
                report(
                    ctx,
                    coded(
                        "the remote relationship returned a null list item",
                        "remote-schema-error",
                    ),
                    &[index],
                );
            }
            state.null_at(format!("{path}.{index}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_polling_interval_has_a_lower_bound() {
        for (interval, expected) in [
            (Duration::ZERO, MIN_POLL_INTERVAL),
            (Duration::from_millis(9), MIN_POLL_INTERVAL),
            (Duration::from_millis(11), Duration::from_millis(11)),
        ] {
            let source = RestSource::new("source", "http://localhost")
                .unwrap()
                .poll_interval(interval);
            assert_eq!(source.poll_interval, expected, "{interval:?}");
        }
    }
}
