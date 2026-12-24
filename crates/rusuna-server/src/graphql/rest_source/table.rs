use super::batch::{Execution, Outcome};
use super::*;
use futures_util::future::join_all;
type FieldKey = (String, String);

#[derive(Default)]
pub(super) struct Plan<'a>(BTreeMap<FieldKey, Parents<'a>>);

#[derive(Default)]
struct Parents<'a> {
    positions: HashMap<String, usize>,
    rows: Vec<Parent<'a>>,
}

struct Parent<'a> {
    row: &'a Json,
    paths: BTreeSet<String>,
}

pub(crate) async fn prepare(
    shared: &Shared,
    ctx: &ResolverContext<'_>,
    ty: &Type,
    value: &Json,
    session: &rusuna::Session,
) -> async_graphql::Result<()> {
    let mut plan = Plan::default();
    plan.add(
        &shared.catalog,
        named(ty),
        &path_key(ctx.path_node.as_ref()),
        value,
        std::slice::from_ref(&ctx.ctx.field()),
    );
    plan.run(shared, ctx, session).await
}

impl<'a> Plan<'a> {
    pub(super) fn add(
        &mut self,
        catalog: &Catalog,
        owner: &str,
        path: &str,
        value: &'a Json,
        selections: &[SelectionField<'_>],
    ) {
        match value {
            Json::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    self.add(
                        catalog,
                        owner,
                        &format!("{path}.{index}"),
                        value,
                        selections,
                    );
                }
            }
            Json::Object(row) => {
                for selection in selections.iter().flat_map(SelectionField::selection_set) {
                    let key = (owner.to_string(), selection.name().to_string());
                    let alias = selection.alias().unwrap_or(selection.name());
                    if let Some(projection) = catalog.extras.get(&key) {
                        if projection.rest {
                            let parents = self.0.entry(key).or_default();
                            let index =
                                *parents.positions.entry(path.into()).or_insert_with(|| {
                                    parents.rows.push(Parent {
                                        row: value,
                                        paths: BTreeSet::new(),
                                    });
                                    parents.rows.len() - 1
                                });
                            parents.rows[index].paths.insert(format!("{path}.{alias}"));
                        }
                    } else if let Some(child) = catalog.children.get(&key)
                        && let Some(value) = row.get(alias)
                    {
                        self.add(
                            catalog,
                            child,
                            &format!("{path}.{alias}"),
                            value,
                            &[selection],
                        );
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) async fn run(
        self,
        shared: &Shared,
        ctx: &ResolverContext<'_>,
        session: &rusuna::Session,
    ) -> async_graphql::Result<()> {
        if self.0.is_empty() {
            return Ok(());
        }
        let state = ctx.data::<RestRequest>()?;
        let headers = ctx.data_opt::<ClientHeaders>();
        let results = join_all(self.0.into_iter().map(async |(key, parents)| {
            let catalog = shared.schema.rest_catalog();
            let field = &catalog.fields[&key];
            let soap = shared.rest.soap_execution(catalog, &key);
            let source = match &soap {
                Some(soap) => soap.transport(),
                None => &shared.rest.sources[&field.source],
            };
            let columns = field.table_columns.as_deref().unwrap();
            let tuples: Vec<_> = parents
                .rows
                .iter()
                .map(|parent| {
                    columns
                        .iter()
                        .map(|column| &parent.row[format!("{HIDDEN_PREFIX}{column}")])
                        .collect::<Vec<_>>()
                })
                .collect();
            let outcomes = match source.headers(session, headers) {
                Err(error) => vec![Err(error); tuples.len()],
                Ok(headers) => {
                    let execution = Execution {
                        state,
                        field,
                        source,
                        session,
                        headers: &headers,
                        wrapped: shared
                            .schema
                            .rest_catalog()
                            .response_fields
                            .contains_key(named(&field.output)),
                    };
                    match &field.batch {
                        Some(batch) => {
                            execution
                                .run(
                                    batch,
                                    soap.as_ref(),
                                    tuples.iter().map(|tuple| tuple[0]).collect(),
                                )
                                .await
                        }
                        None => fetch(&execution, soap.as_ref(), &key, columns, &tuples).await,
                    }
                }
            };
            parents.rows.into_iter().zip(outcomes)
        }))
        .await;
        let mut outcomes = state.prepared.lock().unwrap();
        for (parent, outcome) in results.into_iter().flatten() {
            for path in parent.paths {
                outcomes.insert(path, outcome.clone());
            }
        }
        Ok(())
    }
}

async fn fetch(
    execution: &Execution<'_>,
    soap: Option<&soap::Execution<'_>>,
    key: &FieldKey,
    columns: &[String],
    tuples: &[Vec<&Json>],
) -> Vec<Outcome> {
    let Execution {
        state,
        field,
        source,
        session,
        headers,
        wrapped,
    } = *execution;
    let mut positions = HashMap::new();
    let mut unique = Vec::new();
    let indices: Vec<_> = tuples
        .iter()
        .map(|tuple| {
            *positions.entry(tuple).or_insert_with(|| {
                unique.push(tuple);
                unique.len() - 1
            })
        })
        .collect();
    if unique.len() > source.max_fan_out {
        let error = invalid(format!(
            "{}.{} needs {} requests, more than the {} its source allows for one operation; select fewer rows or declare batch",
            key.0,
            key.1,
            unique.len(),
            source.max_fan_out
        ));
        return vec![Err(error); tuples.len()];
    }
    let results = join_all(unique.into_iter().map(async |tuple| {
        let value = |name: &str| {
            let index = columns.iter().position(|column| column == name).unwrap();
            Ok(tuple[index].clone())
        };
        let result = if let Some(soap) = soap {
            soap.fetch(
                state,
                headers,
                session,
                |_| unreachable!(),
                |template| {
                    Ok(render(template, value, session, Render::Xml)?
                        .into_iter()
                        .next())
                },
            )
            .await?
        } else {
            let uri = source.uri(field, value, session, &[])?;
            let key = Some((
                key.clone(),
                tuple.iter().map(|&value| value.clone()).collect(),
            ));
            if field.paginate.is_some() {
                paginate::fetch(state, source, field, uri, headers, key).await?
            } else {
                let response = cached_get(state, source, uri, headers, key).await;
                response_json(source, field, &response, true)?
                    .map(|reply| reply.output(wrapped).into_owned())
            }
        };
        Ok(result.map(Arc::new))
    }))
    .await;
    indices
        .into_iter()
        .map(|index| results[index].clone())
        .collect()
}
