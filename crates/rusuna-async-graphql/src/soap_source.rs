use super::*;
use bytes::Bytes;
use rusuna_http_client::http::{HeaderMap, HeaderValue, header::CONTENT_TYPE};
use std::time::Duration;

mod xml;

pub(super) use xml::Envelope;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SoapVersion {
    #[default]
    V1_1,
    V1_2,
}

impl SoapVersion {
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

    pub fn retry(mut self, times: usize, delay: Duration) -> Self {
        self.transport = self.transport.retry(times, delay);
        self
    }

    pub fn max_retry_delay(mut self, max_retry_delay: Duration) -> Self {
        self.transport = self.transport.max_retry_delay(max_retry_delay);
        self
    }

    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.transport = self.transport.poll_interval(interval);
        self
    }

    pub fn expose_error_body(mut self, expose: bool) -> Self {
        self.transport = self.transport.expose_error_body(expose);
        self
    }

    pub(super) fn request_body(
        &self,
        headers: &mut HeaderMap,
        field: &rusuna::SoapField,
        render: impl Fn(&rusuna::Template) -> async_graphql::Result<Option<String>>,
    ) -> async_graphql::Result<Bytes> {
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
        let prefix = if field.qualified { "m:" } else { "" };
        let namespace = xml::escape(&field.namespace)?;
        let envelope = self.version.namespace();
        let operation = &field.operation;
        let mut body = format!(
            "<soap:Envelope xmlns:soap=\"{envelope}\"><soap:Body><m:{operation} xmlns:m=\"{namespace}\">"
        );
        for (name, template) in &field.body {
            if let Some(value) = render(template)? {
                let value = xml::escape(&value)?;
                write!(body, "<{prefix}{name}>{value}</{prefix}{name}>").unwrap();
            }
        }
        write!(body, "</m:{operation}></soap:Body></soap:Envelope>").unwrap();
        Ok(body.into())
    }

    pub(super) fn response(
        &self,
        envelope: &Envelope,
        field: &rusuna::SoapField,
        output: &Type,
        mapping: Option<&rusuna::XmlMapping>,
        catalog: &rusuna::RestCatalog,
    ) -> async_graphql::Result<Json> {
        envelope.project(
            field,
            output,
            mapping,
            catalog,
            self.ignore_namespaces,
            self.transport.exposes_error_body(),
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
