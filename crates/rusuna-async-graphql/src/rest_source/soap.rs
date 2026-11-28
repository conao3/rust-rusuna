use super::soap_source::{Projected, Projection, RequestOverride};
use super::*;
use rusuna::{RestCatalog, RestPaginationMode, SoapField, XmlMapping};

pub(super) struct Execution<'a> {
    source: &'a SoapSource,
    catalog: &'a RestCatalog,
    pub field: &'a RestField,
    pub soap: &'a SoapField,
    mapping: Option<&'a XmlMapping>,
}

impl RestRuntime {
    pub(super) fn soap_execution<'a>(
        &'a self,
        catalog: &'a RestCatalog,
        key: &(String, String),
    ) -> Option<Execution<'a>> {
        let soap = catalog.soap_field(key)?;
        let field = &catalog.fields[key];
        Some(Execution {
            source: &self.soap_sources[&field.source],
            catalog,
            field,
            soap,
            mapping: catalog.xml_field(key),
        })
    }
}

impl Execution<'_> {
    pub(super) fn transport(&self) -> &RestSource {
        &self.source.transport
    }

    pub(super) fn headers(
        &self,
        session: &rusuna::Session,
        headers: Option<&ClientHeaders>,
    ) -> async_graphql::Result<HeaderMap> {
        self.transport().headers(session, headers)
    }

    pub(super) fn request(
        &self,
        mut headers: HeaderMap,
        session: &rusuna::Session,
        argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
        render: impl Fn(&Template) -> async_graphql::Result<Option<String>>,
        replacement: Option<RequestOverride<'_>>,
    ) -> async_graphql::Result<(Call, HeaderMap)> {
        self.source.http_headers(&mut headers, self.soap)?;
        let request = self.source.request(
            self.soap,
            self.catalog,
            session,
            argument,
            render,
            replacement,
        )?;
        let transport = self.transport();
        let mut call = Call::new(transport, transport.url.clone(), &headers, None);
        call.soap = Some((self.field.source.clone(), Arc::new(request)));
        Ok((call, headers))
    }

    pub(super) fn page_request(
        &self,
        headers: &HeaderMap,
        session: &rusuna::Session,
        argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
        render: impl Fn(&Template) -> async_graphql::Result<Option<String>>,
        position: Option<&str>,
    ) -> async_graphql::Result<(Call, HeaderMap)> {
        let mode = self.field.paginate.as_ref().map(|page| &page.mode);
        let replacement = match (mode, position) {
            (Some(RestPaginationMode::Offset { query, .. }), position) => {
                Some((query.as_str(), Json::from(position.unwrap_or("0"))))
            }
            (Some(RestPaginationMode::Cursor { query, .. }), Some(position)) => {
                Some((query.as_str(), Json::from(position)))
            }
            _ => None,
        };
        let values;
        let replacement = if let Some((element, value)) = &replacement {
            values = [value];
            Some(RequestOverride {
                element,
                values: &values,
            })
        } else {
            None
        };
        self.request(headers.clone(), session, argument, render, replacement)
    }

    pub(super) fn response(
        &self,
        response: &Upstream,
        output: &Type,
        cursor: Option<&[String]>,
    ) -> async_graphql::Result<paginate::Page> {
        let metadata = self
            .catalog
            .response_fields
            .get(named(output))
            .is_some_and(|fields| {
                fields.values().any(|field| {
                    matches!(
                        field,
                        RestResponseField::Body | RestResponseField::Header(_)
                    )
                })
            });
        let (projected, headers) = match response {
            Upstream::Soap(envelope, headers) => {
                let value = self.source.response(
                    envelope,
                    Projection {
                        field: self.soap,
                        output,
                        mapping: self.mapping,
                        catalog: self.catalog,
                        body: metadata,
                        cursor,
                    },
                )?;
                (value, Some(headers))
            }
            Upstream::Failed(reason) => return Err(soap_source::failure(reason)),
            Upstream::InvalidSoap(error) => return Err(error.clone()),
            Upstream::Http { status, body } => {
                return Err(status_error(
                    *status,
                    self.transport()
                        .exposes_error_body()
                        .then_some(body.as_str()),
                    true,
                ));
            }
            Upstream::InvalidHeader => {
                return Err(soap_source::invalid("invalid SOAP request header"));
            }
            Upstream::Empty if self.soap.response_empty => (Json::Null.into(), None),
            Upstream::Empty => return Err(unexpected_response(true)),
            Upstream::Json { .. } => unreachable!(),
        };
        let Projected {
            value,
            body,
            cursor,
        } = projected;
        let metadata = body.zip(headers).map(|(body, headers)| {
            Arc::new(ResponseMetadata {
                body,
                headers: headers.clone(),
            })
        });
        Ok(paginate::Page {
            value: Some(RestValue {
                value: Cow::Owned(value),
                metadata,
                soap: true,
            }),
            cursor,
        })
    }

    pub(super) async fn fetch(
        &self,
        state: &RestRequest,
        headers: &HeaderMap,
        session: &rusuna::Session,
        argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
        render: impl Fn(&Template) -> async_graphql::Result<Option<String>>,
    ) -> async_graphql::Result<Option<RestValue<'static>>> {
        let (request, request_headers) =
            self.page_request(headers, session, &argument, &render, None)?;
        let calls = state.calls.lock().unwrap().clone();
        let load = |request, _| {
            let calls = calls.clone();
            let headers = &request_headers;
            async move {
                let response = get(&calls, request, self.transport(), headers).await;
                let cursor = self
                    .field
                    .paginate
                    .as_ref()
                    .and_then(|page| match &page.mode {
                        RestPaginationMode::Cursor { next, .. } => Some(next.as_slice()),
                        _ => None,
                    });
                self.response(&response, &self.field.output, cursor)
            }
        };
        if self.field.paginate.is_some() {
            paginate::pages(
                self.field,
                request,
                |_, position| {
                    self.page_request(headers, session, &argument, &render, Some(position))
                        .map(|(call, _)| call)
                },
                load,
                true,
            )
            .await
        } else {
            Ok(load(request, true).await?.value)
        }
    }
}
