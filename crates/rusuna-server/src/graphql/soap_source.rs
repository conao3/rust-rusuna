use super::*;
use http::{HeaderMap, HeaderValue, header::CONTENT_TYPE};
use std::fmt;
use std::time::Duration;

mod header;
mod mtom;
mod request;
mod xml;

pub use header::PasswordType;
pub(super) use header::Request;
use header::{FixedHeader, Security, UsernameToken};
pub(super) use xml::{Envelope, Projected};

#[derive(Clone, Copy)]
pub(super) struct RequestOverride<'a> {
    pub element: &'a str,
    pub values: &'a [&'a Json],
}

pub(super) struct Projection<'a> {
    pub field: &'a rusuna::SoapField,
    pub output: &'a Type,
    pub mapping: Option<&'a rusuna::XmlMapping>,
    pub catalog: &'a rusuna::RestCatalog,
    pub body: bool,
    pub cursor: Option<&'a [String]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SoapVersion {
    #[default]
    V1_1,
    V1_2,
}

impl SoapVersion {
    fn encoding(self) -> (&'static str, &'static str) {
        match self {
            Self::V1_1 => ("soapenc", "http://schemas.xmlsoap.org/soap/encoding/"),
            Self::V1_2 => ("enc", "http://www.w3.org/2003/05/soap-encoding"),
        }
    }

    fn namespace(self) -> &'static str {
        match self {
            Self::V1_1 => "http://schemas.xmlsoap.org/soap/envelope/",
            Self::V1_2 => "http://www.w3.org/2003/05/soap-envelope",
        }
    }
}

#[derive(Clone)]
pub struct SoapSource {
    pub(super) transport: RestSource,
    version: SoapVersion,
    ignore_namespaces: bool,
    headers: Vec<FixedHeader>,
    security: Arc<Security>,
    pub(super) addressing: bool,
}

impl fmt::Debug for SoapSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SoapSource")
            .field("version", &self.version)
            .field("addressing", &self.addressing)
            .finish_non_exhaustive()
    }
}

fn soap_error(error: Error) -> Error {
    match error {
        Error::Rest { name, message } => Error::Soap { name, message },
        error => error,
    }
}

impl SoapSource {
    pub fn new(name: impl Into<String>, url: &str) -> Result<Self, Error> {
        Ok(Self {
            transport: RestSource::endpoint(name.into(), url, true).map_err(soap_error)?,
            version: SoapVersion::default(),
            ignore_namespaces: false,
            headers: Vec::new(),
            security: Arc::default(),
            addressing: false,
        })
    }

    pub fn version(mut self, version: SoapVersion) -> Self {
        self.version = version;
        self
    }

    pub fn ignore_namespaces(mut self, ignore: bool) -> Self {
        self.ignore_namespaces = ignore;
        self
    }

    pub fn header(mut self, name: &str, value: &str) -> Result<Self, Error> {
        self.transport = self.transport.header(name, value).map_err(soap_error)?;
        Ok(self)
    }

    pub fn session_header(mut self, name: &str, template: &str) -> Result<Self, Error> {
        self.transport = self
            .transport
            .session_header(name, template)
            .map_err(soap_error)?;
        Ok(self)
    }

    pub fn forward_header(mut self, name: &str) -> Result<Self, Error> {
        self.transport = self.transport.forward_header(name).map_err(soap_error)?;
        Ok(self)
    }

    pub fn soap_header(mut self, xml: &str) -> Result<Self, Error> {
        let header = FixedHeader::parse(xml).ok_or_else(|| Error::Soap {
            name: self.transport.name.clone(),
            message:
                "expected one well-formed SOAP header element with session templates in values"
                    .into(),
        })?;
        self.headers.push(header);
        Ok(self)
    }

    pub fn username_token(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
        password_type: PasswordType,
    ) -> Self {
        Arc::make_mut(&mut self.security).token = Some(UsernameToken {
            username: username.into(),
            password: password.into(),
            password_type,
        });
        self
    }

    pub fn timestamp(mut self, ttl: Duration) -> Self {
        Arc::make_mut(&mut self.security).ttl = Some(ttl);
        self
    }

    pub fn addressing(mut self, enabled: bool) -> Self {
        self.addressing = enabled;
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.transport = self.transport.timeout(timeout);
        self
    }

    pub fn max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.transport = self.transport.max_body_bytes(max_body_bytes);
        self
    }

    pub fn concurrency(mut self, concurrency: usize) -> Self {
        self.transport = self.transport.concurrency(concurrency);
        self
    }

    /// The largest number of requests one table field without `batch` sends for one
    /// operation. Defaults to 100.
    pub fn max_fan_out(mut self, max_fan_out: usize) -> Self {
        self.transport = self.transport.max_fan_out(max_fan_out);
        self
    }

    pub fn retry(mut self, times: usize, delay: Duration) -> Self {
        self.transport = self.transport.retry(times, delay);
        self
    }

    pub fn max_retry_delay(mut self, max_retry_delay: Duration) -> Self {
        self.transport = self.transport.max_retry_delay(max_retry_delay);
        self
    }

    /// Polls the source of a subscription every `interval`. Defaults to one second.
    /// An interval below 10 milliseconds, including zero, counts as 10 milliseconds.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.transport = self.transport.poll_interval(interval);
        self
    }

    pub fn expose_error_body(mut self, expose: bool) -> Self {
        self.transport = self.transport.expose_error_body(expose);
        self
    }

    pub(super) fn http_headers(
        &self,
        headers: &mut HeaderMap,
        field: &rusuna::SoapField,
    ) -> async_graphql::Result<()> {
        let action = || {
            let action = field.action.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{action}\"")
        };
        let content_type = match self.version {
            SoapVersion::V1_1 => {
                headers.insert(
                    "soapaction",
                    HeaderValue::from_str(&action()).map_err(|_| invalid("invalid SOAP action"))?,
                );
                HeaderValue::from_static("text/xml; charset=utf-8")
            }
            SoapVersion::V1_2 => {
                headers.remove("soapaction");
                if field.action.is_empty() {
                    HeaderValue::from_static("application/soap+xml; charset=utf-8")
                } else {
                    HeaderValue::from_str(&format!(
                        "application/soap+xml; charset=utf-8; action={}",
                        action()
                    ))
                    .map_err(|_| invalid("invalid SOAP action"))?
                }
            }
        };
        headers.insert(CONTENT_TYPE, content_type);
        Ok(())
    }

    pub(super) fn request(
        &self,
        field: &rusuna::SoapField,
        catalog: &rusuna::RestCatalog,
        session: &rusuna::Session,
        argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
        render: impl Fn(&rusuna::Template) -> async_graphql::Result<Option<String>>,
        replacement: Option<RequestOverride<'_>>,
    ) -> async_graphql::Result<Request> {
        let mut headers = String::new();
        for header in &self.headers {
            header.write(&mut headers, session)?;
        }
        let addressing = self
            .addressing
            .then(|| Request::addressing(&self.transport.url.to_string(), &field.action))
            .transpose()?;
        Ok(Request {
            version: self.version,
            headers,
            addressing,
            security: self.security.clone(),
            body: request::body(field, self.version, catalog, argument, render, replacement)?,
        })
    }

    pub(super) fn response(
        &self,
        envelope: &Envelope,
        projection: Projection<'_>,
    ) -> async_graphql::Result<Projected> {
        envelope.project(
            projection,
            self.ignore_namespaces,
            self.transport.exposes_error_body(),
            self.security.password(),
            self.transport.limits.max_body_bytes,
        )
    }
}

pub(super) fn invalid(message: &str) -> async_graphql::Error {
    coded(message, "validation-failed")
}

pub(super) fn failure(reason: &'static str) -> async_graphql::Error {
    coded(
        "the SOAP source response could not be used",
        "soap-source-error",
    )
    .extend_with(|_, e| e.set("reason", reason))
}

pub(super) fn redact_password(value: &str, password: &str) -> String {
    let value = match xml::escape(password) {
        Ok(escaped) if escaped != password => value.replace(&escaped, "[redacted]"),
        _ => value.to_owned(),
    };
    value.replace(password, "[redacted]")
}
