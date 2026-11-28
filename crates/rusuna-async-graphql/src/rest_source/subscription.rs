use super::*;
use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared as SharedFuture},
};
use std::sync::Weak;
use tokio::time::Instant;

#[derive(PartialEq, Eq, Hash)]
struct Key {
    call: Call,
    arguments: BTreeMap<String, Json>,
    interval: Duration,
}

type Groups = SyncMutex<HashMap<Arc<Key>, Weak<Group>>>;

#[derive(Clone, Default)]
pub(super) struct Polls(Arc<Groups>);

impl Polls {
    fn group(&self, source: &RestSource, key: Key, headers: HeaderMap) -> Arc<Group> {
        let mut groups = self.0.lock().unwrap();
        if let Some(group) = groups.get(&key).and_then(Weak::upgrade) {
            return group;
        }
        let key = Arc::new(key);
        let group = Arc::new(Group {
            groups: self.0.clone(),
            key: key.clone(),
            source: source.clone(),
            headers,
            current: SyncMutex::default(),
        });
        groups.insert(key, Arc::downgrade(&group));
        group
    }
}

struct Poll {
    calls: Arc<Mutex<Calls>>,
    completed: SharedFuture<BoxFuture<'static, Instant>>,
}

struct Group {
    groups: Arc<Groups>,
    key: Arc<Key>,
    source: RestSource,
    headers: HeaderMap,
    current: SyncMutex<Option<Arc<Poll>>>,
}

impl Drop for Group {
    fn drop(&mut self) {
        let mut groups = self.groups.lock().unwrap();
        if groups
            .get(&self.key)
            .is_some_and(|group| std::ptr::eq(group.as_ptr(), self))
        {
            groups.remove(&self.key);
        }
    }
}

impl Group {
    fn start_poll(&self) -> Arc<Poll> {
        let calls = Arc::new(Mutex::default());
        let completed = {
            let calls = calls.clone();
            let key = self.key.clone();
            let source = self.source.clone();
            let headers = self.headers.clone();
            async move {
                get(&calls, key.call.clone(), &source, &key.call.uri, &headers).await;
                Instant::now()
            }
            .boxed()
            .shared()
        };
        Arc::new(Poll { calls, completed })
    }

    async fn next(&self, previous: Option<&Arc<Poll>>) -> Arc<Poll> {
        loop {
            let poll = {
                let mut current = self.current.lock().unwrap();
                if current
                    .as_ref()
                    .and_then(|poll| poll.completed.peek())
                    .is_some_and(|completed| completed.elapsed() >= self.key.interval)
                {
                    *current = None;
                }
                current.get_or_insert_with(|| self.start_poll()).clone()
            };
            let completed = poll.completed.clone().await;
            if previous.is_none_or(|previous| !Arc::ptr_eq(previous, &poll)) {
                return poll;
            }
            tokio::time::sleep(self.key.interval.saturating_sub(completed.elapsed())).await;
        }
    }
}

pub(crate) fn field(
    shared: &Arc<Shared>,
    definition: &FieldDefinition,
) -> Option<SubscriptionField> {
    let name = definition.name.node.to_string();
    let field = shared
        .schema
        .rest_catalog()
        .fields
        .get(&(shared.query.clone(), name.clone()))?;
    if !field.subscribe {
        return None;
    }
    let shared = shared.clone();
    let spec = Arc::new(definition.clone());
    let mut resolver = SubscriptionField::new(name, type_ref(&definition.ty.node), move |ctx| {
        let shared = shared.clone();
        let spec = spec.clone();
        SubscriptionFieldFuture::new(async move { subscribe(shared, spec, ctx) })
    });
    for argument in &definition.arguments {
        resolver = resolver.argument(input_value(
            &argument.node,
            type_ref(&argument.node.ty.node),
        ));
    }
    Some(resolver)
}

fn validate(
    shared: &Shared,
    definition: &FieldDefinition,
    ctx: &ResolverContext<'_>,
) -> async_graphql::Result<()> {
    if ctx.query_env.operation.node.selection_set.node.items.len() != 1 {
        return Err(coded(
            "a subscription must select one root field",
            "validation-failed",
        ));
    }
    let mut selections = vec![(named(&definition.ty.node), ctx.ctx.field())];
    #[cfg(feature = "postgres")]
    let catalog = shared.schema.rest_catalog();
    while let Some((owner, parent)) = selections.pop() {
        for field in parent.selection_set() {
            let key = (owner.into(), field.name().into());
            #[cfg(feature = "postgres")]
            if catalog.relations.contains_key(&key) {
                return Err(coded(
                    "subscriptions cannot select REST-to-table relationships",
                    "validation-failed",
                ));
            }
            if let Some(child) = shared.catalog.children.get(&key) {
                selections.push((child, field));
            }
        }
    }
    Ok(())
}

fn subscribe<'a>(
    shared: Arc<Shared>,
    definition: Arc<FieldDefinition>,
    ctx: ResolverContext<'a>,
) -> async_graphql::Result<impl Stream<Item = async_graphql::Result<FieldValue<'a>>> + 'a> {
    validate(&shared, &definition, &ctx)?;
    let state = ctx.ctx.data::<RestRequest>()?;
    let session = session(&shared.role, &ctx)?;
    let field = &shared.schema.rest_catalog().fields
        [&(shared.query.clone(), definition.name.node.to_string())];
    let source = &shared.rest.sources[&field.source];
    filter::Plan::new(&shared, &ctx, field, session)?;
    let arguments = definition
        .arguments
        .iter()
        .filter_map(|argument| {
            let name = argument.node.name.node.to_string();
            shared
                .rest
                .argument_value(&ctx, state, &argument.node, false)
                .map(|value| value.map(|value| (name, value)))
                .transpose()
        })
        .collect::<async_graphql::Result<BTreeMap<_, _>>>()?;
    let uri = source.uri(
        field,
        |name| Ok(arguments.get(name).cloned().unwrap_or(Json::Null)),
        session,
        &[],
    )?;
    let uri = paginate::first_uri(field, &uri)?;
    let headers = source.headers(session, ctx.data_opt::<ClientHeaders>())?;
    let group = source.polls.group(
        source,
        Key {
            call: Call::new(source, uri, &headers, None),
            arguments,
            interval: source.poll_interval,
        },
        headers,
    );
    state.subscribed.store(true, Ordering::Relaxed);
    Ok(futures_util::stream::unfold(
        (ctx, None),
        move |(ctx, previous)| {
            let shared = shared.clone();
            let definition = definition.clone();
            let group = group.clone();
            async move {
                let poll = group.next(previous.as_ref()).await;
                *state.calls.lock().unwrap() = poll.calls.clone();
                state.null_paths.lock().unwrap().clear();
                let value = match shared
                    .rest
                    .call(&shared, &shared.query, &definition, &ctx, state, None)
                    .await
                {
                    Ok(Some(value)) => value,
                    result => {
                        if let Err(error) = result {
                            report(&ctx, error, &[]);
                        }
                        state.null_at(path_key(ctx.path_node.as_ref()));
                        FieldValue::NULL
                    }
                };
                Some((Ok(value), (ctx, Some(poll))))
            }
        },
    ))
}
