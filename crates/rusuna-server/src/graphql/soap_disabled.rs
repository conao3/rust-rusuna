#![allow(dead_code)]

use super::*;
use http::HeaderMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Never {}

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

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct Request(Never);

impl Request {
    pub(crate) fn password(&self) -> Option<&str> {
        match self.0 {}
    }

    pub(crate) fn envelope(&self) -> async_graphql::Result<String> {
        match self.0 {}
    }
}

pub(crate) struct Envelope(Never);

impl Envelope {
    pub(crate) fn parse(_: &[u8], _: &HeaderMap, _: usize) -> Result<Self, &'static str> {
        Err("unexpected-response")
    }

    pub(crate) fn is_fault(&self) -> bool {
        match self.0 {}
    }
}

pub(crate) struct Projected {
    pub value: Json,
    pub body: Option<Json>,
    pub cursor: Option<String>,
}

impl From<Json> for Projected {
    fn from(value: Json) -> Self {
        Self {
            value,
            body: None,
            cursor: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SoapSource {
    pub(super) transport: RestSource,
    pub(super) addressing: bool,
    never: Never,
}

impl SoapSource {
    pub(super) fn http_headers(
        &self,
        _: &mut HeaderMap,
        _: &rusuna::SoapField,
    ) -> async_graphql::Result<()> {
        match self.never {}
    }

    pub(super) fn request(
        &self,
        _: &rusuna::SoapField,
        _: &rusuna::RestCatalog,
        _: &rusuna::Session,
        _: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
        _: impl Fn(&rusuna::Template) -> async_graphql::Result<Option<String>>,
        _: Option<RequestOverride<'_>>,
    ) -> async_graphql::Result<Request> {
        match self.never {}
    }

    pub(super) fn response(
        &self,
        _: &Envelope,
        _: Projection<'_>,
    ) -> async_graphql::Result<Projected> {
        match self.never {}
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
    value.replace(password, "[redacted]")
}
