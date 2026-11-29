use super::*;
use futures_util::future::join_all;
use rusuna::RestBatch;

pub(super) type Outcome = async_graphql::Result<Option<Arc<RestValue<'static>>>>;

pub(super) struct Execution<'a> {
    pub(super) state: &'a RestRequest,
    pub(super) field: &'a RestField,
    pub(super) source: &'a RestSource,
    pub(super) session: &'a rusuna::Session,
    pub(super) headers: &'a HeaderMap,
    pub(super) wrapped: bool,
}

impl Execution<'_> {
    pub(super) async fn run(
        &self,
        batch: &RestBatch,
        soap: Option<&soap::Execution<'_>>,
        keys: Vec<&Json>,
    ) -> Vec<Outcome> {
        let unexpected = || unexpected_response(soap.is_some());
        let mut unique = Vec::new();
        let mut positions = HashMap::new();
        let indices: Vec<_> = keys
            .into_iter()
            .map(|key| {
                if soap.is_some() {
                    if key.is_null() {
                        return Ok(None);
                    }
                    let key_text = scalar_key(key).ok_or_else(unexpected)?;
                    Ok(Some(*positions.entry(key_text).or_insert_with(|| {
                        unique.push(key);
                        unique.len() - 1
                    })))
                } else {
                    unique.push(key);
                    Ok(Some(unique.len() - 1))
                }
            })
            .collect();
        let results: Vec<_> = join_all(unique.chunks(batch.max_size).map(async |chunk| {
            self.fetch(batch, soap, chunk)
                .await
                .unwrap_or_else(|error| vec![Err(error); chunk.len()])
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
        indices
            .into_iter()
            .map(|index| match index {
                Ok(Some(index)) => results[index].clone(),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            })
            .collect()
    }

    async fn fetch(
        &self,
        batch: &RestBatch,
        soap: Option<&soap::Execution<'_>>,
        keys: &[&Json],
    ) -> async_graphql::Result<Vec<Outcome>> {
        let rest_response;
        let value = if let Some(soap) = soap {
            let (call, headers) = soap.request(
                self.headers.clone(),
                self.session,
                |_| unreachable!(),
                |template| {
                    Ok(
                        render(template, |_| unreachable!(), self.session, Render::Xml)?
                            .into_iter()
                            .next(),
                    )
                },
                Some(soap_source::RequestOverride {
                    element: &batch.query,
                    values: keys,
                }),
            )?;
            let calls = self.state.calls.lock().unwrap().clone();
            let response = get(&calls, call, self.source, &headers).await;
            let list = Type {
                base: BaseType::List(Box::new(self.field.output.clone())),
                nullable: self.field.output.nullable,
            };
            soap.response(&response, &list, None)?
                .value
                .filter(|value| !value.value.is_null())
        } else {
            let uri = self
                .source
                .uri(self.field, |_| unreachable!(), self.session, keys)?;
            rest_response = self
                .source
                .request(Method::GET, &uri, self.headers, None)
                .await;
            response_json(self.source, self.field, &rest_response, true)?.map(|reply| RestValue {
                value: Cow::Borrowed(reply.value),
                metadata: reply.metadata(self.wrapped),
                soap: false,
            })
        };
        let Some(value) = value else {
            return Ok(vec![Ok(None); keys.len()]);
        };
        let unexpected = || unexpected_response(soap.is_some());
        let mut values = HashMap::new();
        for (index, item) in value
            .value
            .as_array()
            .ok_or_else(unexpected)?
            .iter()
            .enumerate()
        {
            let key = item
                .get(&batch.key)
                .and_then(scalar_key)
                .ok_or_else(unexpected)?;
            match values.entry(key) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let metadata = match &value.metadata {
                        Some(metadata) if value.soap => Some(Arc::new(ResponseMetadata {
                            body: metadata.body.get(index).ok_or_else(unexpected)?.clone(),
                            headers: metadata.headers.clone(),
                        })),
                        metadata => metadata.clone(),
                    };
                    let mut row = RestValue::new(Cow::Owned(item.clone()), metadata);
                    row.soap = value.soap;
                    entry.insert(Arc::new(row));
                }
                std::collections::hash_map::Entry::Occupied(entry)
                    if entry.get().value.as_ref() == item => {}
                _ => return Err(unexpected()),
            }
        }
        Ok(keys
            .iter()
            .map(|key| {
                let Some(key) = scalar_key(key) else {
                    return Ok(Some(Arc::new(RestValue::from(Json::Null))));
                };
                match values.get(&key) {
                    Some(value) => Ok(Some(value.clone())),
                    None if self.field.not_found_null
                        || (soap.is_some() && self.field.output.nullable) =>
                    {
                        Ok(None)
                    }
                    None => Err(unexpected()),
                }
            })
            .collect())
    }
}

fn scalar_key(value: &Json) -> Option<String> {
    match value {
        Json::String(value) => Some(value.clone()),
        Json::Number(value) => Some(value.to_string()),
        Json::Bool(value) => Some(value.to_string()),
        _ => None,
    }
}
