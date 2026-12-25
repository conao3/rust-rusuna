//! Builds an async-graphql dynamic schema from a [`rusuna::Schema`] for one role.
//!
//! [`Builder`] produces [`Parts`]: the types, input types and root fields of the role,
//! which share one schema with hand-written dynamic fields. The resolvers read a
//! [`rusuna::Session`] from the request or connection data. With the default `postgres`
//! feature, SQL root fields use a `sqlx::PgPool` and a `crate::postgres::Subscriptions`
//! from the schema data.

use async_graphql::dynamic::{
    Enum, Field, FieldFuture, FieldValue, InputObject, InputValue, Object, ResolverContext, Scalar,
    SchemaBuilder, Subscription, SubscriptionField, SubscriptionFieldFuture, TypeRef,
};
use async_graphql::extensions::{
    Extension, ExtensionContext, ExtensionFactory, NextExecute, NextPrepareRequest,
};
use async_graphql::parser::types::{
    BaseType, DocumentOperations, FieldDefinition, InputValueDefinition, Type, TypeKind,
    TypeSystemDefinition,
};
use async_graphql::{
    Data, ErrorExtensions, Name, Request, Response, SelectionField, ServerError, ServerResult,
    Value,
};
use futures_util::Stream;
use serde_json::Value as Json;
#[cfg(feature = "postgres")]
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

mod remote;
mod rest_source;
#[cfg(not(feature = "soap"))]
#[path = "soap_disabled.rs"]
mod soap_source;
#[cfg(feature = "soap")]
mod soap_source;

pub use remote::{ClientHeaders, REMOTE_TIMEOUT, RemoteSchema};
#[cfg(feature = "rest")]
pub use rest_source::RestSource;
#[cfg(not(feature = "rest"))]
use rest_source::RestSource;
#[cfg(not(feature = "soap"))]
use soap_source::SoapSource;
#[cfg(feature = "soap")]
pub use soap_source::{PasswordType, SoapSource, SoapVersion};

#[cfg(feature = "postgres")]
pub const HIDDEN_PREFIX: &str = "__rusuna_";

const BUILTIN_SCALARS: [&str; 5] = ["Int", "Float", "String", "Boolean", "ID"];
const MAX_ROOT_SPREADS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Schema(rusuna::Error),
    Sdl(String),
    PostgresRequired,
    Field {
        type_name: String,
        field: String,
        message: String,
    },
    /// A remote schema that cannot be added: an invalid definition or SDL, an unsupported
    /// type or a name collision.
    Remote {
        name: String,
        message: String,
    },
    Rest {
        name: String,
        message: String,
    },
    Soap {
        name: String,
        message: String,
    },
    /// The async-graphql schema of a role cannot be finished.
    Build {
        role: String,
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Schema(error) => write!(f, "{error}"),
            Self::Sdl(message) => write!(f, "expanded SDL: {message}"),
            Self::PostgresRequired => {
                write!(f, "schemas with tables require the `postgres` feature")
            }
            Self::Field {
                type_name,
                field,
                message,
            } => write!(f, "{type_name}.{field}: {message}"),
            Self::Remote { name, message } => write!(f, "remote schema {name}: {message}"),
            Self::Rest { name, message } => write!(f, "REST source {name}: {message}"),
            Self::Soap { name, message } => write!(f, "SOAP source {name}: {message}"),
            Self::Build { role, message } => write!(f, "schema of the role {role}: {message}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(feature = "postgres")]
struct Extra {
    type_name: String,
    name: String,
    field: Field,
    requires: Vec<String>,
}

pub struct Builder {
    schema: Arc<rusuna::Schema>,
    role: String,
    #[cfg(feature = "postgres")]
    extras: Vec<Extra>,
    remotes: Vec<RemoteSchema>,
    rest: Vec<RestSource>,
    soap: Vec<SoapSource>,
    options: Options,
}

/// The settings of the schema of one role, set with [`Builder::options`].
///
/// ```
/// let mut options = rusuna_server::graphql::Options::default();
/// options.max_root_fields = Some(20);
/// options.disable_introspection = true;
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Options {
    /// Adds the details of database and remote schema errors to the errors of this role, as
    /// `extensions.internal`.
    ///
    /// An error of the database or of a remote schema reaches the client as a fixed message
    /// for its class and `extensions.code`. The details (the database message with its
    /// SQLSTATE, constraint and table names, the transport error of a remote schema and the
    /// complete errors it answered) can name parts of the database and the network that the
    /// role cannot see, so only the role `admin` receives them unless this is set.
    pub expose_internal_errors: bool,
    /// Rejects introspection queries on the schema [`Parts::schema`] and
    /// [`Parts::register`] build.
    pub disable_introspection: bool,
    /// The largest number of root fields an operation selects. An operation with more is
    /// rejected with `validation-failed` before any root field runs.
    pub max_root_fields: Option<usize>,
    /// The `statement_timeout` of the statement of each SQL root field of a query or a
    /// mutation, rounded up to a millisecond. A query root field then runs in a
    /// transaction of its own. Subscriptions and the statements of REST-to-table
    /// relationships use the settings of the pool's connections.
    pub statement_timeout: Option<Duration>,
    /// Runs the SQL root fields of a query one after another in one `REPEATABLE READ`,
    /// `READ ONLY` transaction, so that they read the same snapshot. A database error in
    /// one root field aborts the transaction, so the SQL root fields after it fail as well.
    /// Without this option the root fields run concurrently on connections of their own.
    pub query_snapshot: bool,
}

/// The largest number of subscriptions one connection holds at a time.
///
/// Put it in the connection data of a WebSocket connection; `routes::WsOptions` does so
/// for `routes::graphql_ws_with`. A subscription root field that would exceed the limit
/// fails with `limit-exceeded`. The count covers the subscriptions that share this value.
#[derive(Debug, Clone)]
pub struct SubscriptionLimit {
    max: usize,
    free: Arc<Semaphore>,
}

impl SubscriptionLimit {
    pub fn new(max: usize) -> Self {
        let max = max.min(Semaphore::MAX_PERMITS);
        Self {
            max,
            free: Arc::new(Semaphore::new(max)),
        }
    }

    /// The number of subscriptions that count toward the limit now.
    pub fn active(&self) -> usize {
        self.max - self.free.available_permits()
    }

    fn acquire(ctx: &ResolverContext<'_>) -> async_graphql::Result<Option<OwnedSemaphorePermit>> {
        let Some(limit) = ctx.data_opt::<Self>() else {
            return Ok(None);
        };
        limit
            .free
            .clone()
            .try_acquire_owned()
            .map(Some)
            .map_err(|_| {
                coded(
                    format!(
                        "the connection holds its limit of {} subscriptions",
                        limit.max
                    ),
                    "limit-exceeded",
                )
            })
    }
}

#[derive(Clone, Copy)]
enum Shape {
    Scalar,
    Object,
}

#[derive(Default)]
struct Catalog {
    children: BTreeMap<(String, String), String>,
    arguments: BTreeMap<(String, String), BTreeMap<String, String>>,
    #[cfg(feature = "postgres")]
    extras: BTreeMap<(String, String), Projection>,
}

#[cfg(feature = "postgres")]
struct Projection {
    columns: Vec<String>,
    rest: bool,
}

struct Shared {
    schema: Arc<rusuna::Schema>,
    role: String,
    query: String,
    mutation: String,
    #[cfg(feature = "postgres")]
    subscription: String,
    catalog: Catalog,
    rest: rest_source::RestRuntime,
    internal_errors: bool,
    options: Options,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Query,
    Mutation,
    #[cfg(feature = "postgres")]
    Subscription,
}

#[derive(Clone)]
struct Root {
    definition: FieldDefinition,
    operation: Operation,
}

pub struct Parts {
    query: Object,
    query_name: String,
    has_query_fields: bool,
    mutation: Option<Object>,
    mutation_name: String,
    subscription: Option<Subscription>,
    subscription_name: String,
    types: Vec<async_graphql::dynamic::Type>,
    roots: BTreeMap<String, Root>,
    shared: Arc<Shared>,
}

impl Builder {
    pub fn new(schema: Arc<rusuna::Schema>, role: impl Into<String>) -> Self {
        Self {
            schema,
            role: role.into(),
            #[cfg(feature = "postgres")]
            extras: Vec::new(),
            remotes: Vec::new(),
            rest: Vec::new(),
            soap: Vec::new(),
            options: Options::default(),
        }
    }

    /// Sets the limits and the error detail of the role's schema.
    pub fn options(mut self, options: Options) -> Self {
        self.options = options;
        self
    }

    /// Adds the query and mutation root fields of a remote schema, when it serves the role.
    pub fn remote(mut self, remote: RemoteSchema) -> Self {
        self.remotes.push(remote);
        self
    }

    /// Adds a REST data source, which the `@rest` fields of the SDL name.
    #[cfg(feature = "rest")]
    pub fn rest(mut self, source: RestSource) -> Self {
        self.rest.push(source);
        self
    }

    /// Adds a SOAP data source, which the `@soap` fields of the SDL name.
    #[cfg(feature = "soap")]
    pub fn soap(mut self, source: SoapSource) -> Self {
        self.soap.push(source);
        self
    }

    #[cfg(feature = "postgres")]
    pub fn field<F>(
        mut self,
        type_name: impl Into<String>,
        name: impl Into<String>,
        ty: impl Into<TypeRef>,
        requires: &[&str],
        resolver: F,
    ) -> Self
    where
        F: for<'a> Fn(ResolverContext<'a>) -> FieldFuture<'a> + Send + Sync + 'static,
    {
        let name = name.into();
        let field = Field::new(name.clone(), ty, resolver);
        self.extras.push(Extra {
            type_name: type_name.into(),
            field,
            name,
            requires: requires.iter().map(|s| s.to_string()).collect(),
        });
        self
    }

    pub fn build(self) -> Result<Parts, Error> {
        #[cfg(not(feature = "postgres"))]
        if self.schema.has_tables() {
            return Err(Error::PostgresRequired);
        }
        let sdl = self
            .schema
            .expanded_sdl(&self.role)
            .map_err(Error::Schema)?;
        let document =
            async_graphql::parser::parse_schema(&sdl).map_err(|e| Error::Sdl(e.to_string()))?;
        let mut query_name = "Query".to_string();
        let mut mutation_name = "Mutation".to_string();
        let mut subscription_name = "Subscription".to_string();
        let mut definitions = BTreeMap::new();
        for definition in document.definitions {
            match definition {
                TypeSystemDefinition::Schema(schema) => {
                    if let Some(query) = &schema.node.query {
                        query_name = query.node.to_string();
                    }
                    if let Some(mutation) = &schema.node.mutation {
                        mutation_name = mutation.node.to_string();
                    }
                    if let Some(subscription) = &schema.node.subscription {
                        subscription_name = subscription.node.to_string();
                    }
                }
                TypeSystemDefinition::Type(ty) => {
                    definitions.insert(ty.node.name.node.to_string(), ty.node.kind);
                }
                TypeSystemDefinition::Directive(_) => {
                    return Err(Error::Sdl("unexpected directive definition".into()));
                }
            }
        }
        let remote_names: BTreeSet<_> = self
            .remotes
            .iter()
            .filter(|remote| remote.serves(&self.role))
            .map(RemoteSchema::name)
            .collect();
        for ((owner, field), relation) in &self.schema.rest_catalog().remote_relations {
            if !remote_names.contains(relation.schema.as_str())
                && let Some(TypeKind::Object(object)) = definitions.get_mut(owner)
            {
                object.fields.retain(|f| f.node.name.node != field.as_str());
            }
        }
        prune(&mut definitions);
        let mut children = BTreeMap::new();
        let mut arguments = BTreeMap::new();
        #[cfg(feature = "postgres")]
        let mut scalars = BTreeSet::new();
        for (name, kind) in &definitions {
            if let TypeKind::Object(object) = kind {
                for field in &object.fields {
                    let field = &field.node;
                    arguments.insert(
                        (name.clone(), field.name.node.to_string()),
                        field
                            .arguments
                            .iter()
                            .map(|a| (a.node.name.node.to_string(), a.node.ty.node.to_string()))
                            .collect::<BTreeMap<_, _>>(),
                    );
                    let ty = named(&field.ty.node);
                    let shape = match definitions.get(ty) {
                        Some(TypeKind::Object(_)) => Shape::Object,
                        _ => Shape::Scalar,
                    };
                    if let Shape::Object = shape {
                        children
                            .insert((name.clone(), field.name.node.to_string()), ty.to_string());
                    } else {
                        #[cfg(feature = "postgres")]
                        scalars.insert((name.clone(), field.name.node.to_string()));
                    }
                }
            }
        }
        let root_names = |root: &str| -> BTreeSet<String> {
            match definitions.get(root) {
                Some(TypeKind::Object(object)) => object
                    .fields
                    .iter()
                    .map(|f| f.node.name.node.to_string())
                    .collect(),
                _ => BTreeSet::new(),
            }
        };
        let mut taken = remote::Taken {
            types: definitions.keys().cloned().collect(),
            query: root_names(&query_name),
            mutation: root_names(&mutation_name),
        };
        let internal_errors = self.options.expose_internal_errors || self.role == "admin";
        let attached = remote::attach(
            self.remotes,
            &self.schema.rest_catalog().remote_relations,
            (&self.role, internal_errors),
            (&query_name, &mutation_name),
            &mut taken,
        )?;
        let rest = rest_source::RestRuntime::new(
            &self.schema,
            self.rest,
            self.soap,
            &definitions,
            attached.relations,
        )?;
        #[cfg(feature = "postgres")]
        let columns = if self.extras.is_empty() {
            BTreeMap::new()
        } else {
            row_columns(&self.schema)?
        };

        #[cfg(feature = "postgres")]
        let mut extras = self
            .schema
            .rest_catalog()
            .fields
            .iter()
            .filter_map(|(key, field)| {
                field.table_columns.as_ref().map(|columns| {
                    (
                        key.clone(),
                        Projection {
                            columns: columns.clone(),
                            rest: true,
                        },
                    )
                })
            })
            .collect::<BTreeMap<_, _>>();
        #[cfg(feature = "postgres")]
        let mut extra_fields: BTreeMap<String, Vec<Field>> = BTreeMap::new();
        #[cfg(feature = "postgres")]
        for extra in self.extras {
            let Some(declared) = columns.get(&extra.type_name) else {
                return Err(Error::Field {
                    type_name: extra.type_name,
                    field: extra.name,
                    message: "no row type has this name".into(),
                });
            };
            if let Some(unknown) = extra.requires.iter().find(|c| !declared.contains(*c)) {
                return Err(Error::Field {
                    type_name: extra.type_name.clone(),
                    field: extra.name.clone(),
                    message: format!("the row type has no scalar field {unknown}"),
                });
            }
            let Some(TypeKind::Object(object)) = definitions.get(&extra.type_name) else {
                continue;
            };
            if object.fields.iter().any(|f| f.node.name.node == extra.name) {
                return Err(Error::Field {
                    type_name: extra.type_name,
                    field: extra.name,
                    message: "the type already has a field with this name".into(),
                });
            }
            if let Some(long) = extra
                .requires
                .iter()
                .find(|c| HIDDEN_PREFIX.len() + c.len() > 63)
            {
                return Err(Error::Field {
                    type_name: extra.type_name.clone(),
                    field: extra.name.clone(),
                    message: format!("the required column name {long} is longer than 54 bytes"),
                });
            }
            if !extra
                .requires
                .iter()
                .all(|c| scalars.contains(&(extra.type_name.clone(), c.clone())))
            {
                continue;
            }
            extras.insert(
                (extra.type_name.clone(), extra.name.clone()),
                Projection {
                    columns: extra.requires,
                    rest: false,
                },
            );
            extra_fields
                .entry(extra.type_name)
                .or_default()
                .push(extra.field);
        }
        let shared = Arc::new(Shared {
            schema: self.schema,
            rest,
            internal_errors,
            options: self.options,
            role: self.role,
            query: query_name.clone(),
            mutation: mutation_name.clone(),
            #[cfg(feature = "postgres")]
            subscription: subscription_name.clone(),
            catalog: Catalog {
                children,
                arguments,
                #[cfg(feature = "postgres")]
                extras,
            },
        });
        let mut query = Object::new(&query_name);
        let mut mutation = Object::new(&mutation_name);
        let mut has_query_fields = false;
        let mut has_mutation = false;
        let mut subscription = Subscription::new(&subscription_name);
        let mut has_subscription = false;
        let mut types = Vec::new();
        let mut roots = BTreeMap::new();
        for (name, kind) in definitions {
            match kind {
                TypeKind::Object(object) if name == subscription_name => {
                    for field in object.fields {
                        let definition = field.node;
                        let field = rest_source::subscription_field(&shared, &definition);
                        #[cfg(feature = "postgres")]
                        let field = field.or_else(|| {
                            Some(subscription_field(
                                &shared,
                                &Root {
                                    definition,
                                    operation: Operation::Subscription,
                                },
                            ))
                        });
                        subscription = subscription.field(field.ok_or(Error::PostgresRequired)?);
                        has_subscription = true;
                    }
                }
                TypeKind::Object(object) if name == query_name || name == mutation_name => {
                    let is_mutation = name == mutation_name;
                    for field in object.fields {
                        let root = Root {
                            definition: field.node,
                            operation: if is_mutation {
                                Operation::Mutation
                            } else {
                                Operation::Query
                            },
                        };
                        let resolver = root_field(&shared, &root).ok_or(Error::PostgresRequired)?;
                        if is_mutation {
                            has_mutation = true;
                            mutation = mutation.field(resolver);
                        } else {
                            has_query_fields = true;
                            query = query.field(resolver);
                            roots.insert(root.definition.name.node.to_string(), root);
                        }
                    }
                }
                TypeKind::Object(object) => {
                    let mut out = Object::new(&name);
                    for field in object.fields {
                        let field = field.node;
                        if let Some(rest) = rest_source::RestRuntime::field(&shared, &name, &field)
                        {
                            out = out.field(rest);
                            continue;
                        }
                        let shape = if shared
                            .catalog
                            .children
                            .contains_key(&(name.clone(), field.name.node.to_string()))
                        {
                            Shape::Object
                        } else {
                            Shape::Scalar
                        };
                        let mut child = Field::new(
                            field.name.node.to_string(),
                            type_ref(&field.ty.node),
                            move |ctx| FieldFuture::Value(child_value(&ctx, shape)),
                        );
                        for argument in field.arguments {
                            child = child.argument(InputValue::new(
                                argument.node.name.node.to_string(),
                                type_ref(&argument.node.ty.node),
                            ));
                        }
                        out = out.field(child);
                    }
                    #[cfg(feature = "postgres")]
                    for extra in extra_fields.remove(&name).unwrap_or_default() {
                        out = out.field(extra);
                    }
                    types.push(out.into());
                }
                TypeKind::InputObject(input) => {
                    let mut out = InputObject::new(&name);
                    for field in input.fields {
                        out = out.field(input_value(&field.node, type_ref(&field.node.ty.node)));
                    }
                    types.push(out.into());
                }
                TypeKind::Enum(enumeration) => {
                    types.push(
                        Enum::new(&name)
                            .items(
                                enumeration
                                    .values
                                    .iter()
                                    .map(|v| v.node.value.node.to_string()),
                            )
                            .into(),
                    );
                }
                TypeKind::Scalar if !BUILTIN_SCALARS.contains(&name.as_str()) => {
                    types.push(Scalar::new(&name).into());
                }
                _ => {}
            }
        }
        for field in attached.query {
            has_query_fields = true;
            query = query.field(field);
        }
        for field in attached.mutation {
            has_mutation = true;
            mutation = mutation.field(field);
        }
        types.extend(attached.types);
        Ok(Parts {
            query,
            query_name,
            has_query_fields,
            mutation: has_mutation.then_some(mutation),
            mutation_name,
            subscription: has_subscription.then_some(subscription),
            subscription_name,
            types,
            roots,
            shared,
        })
    }
}

impl Parts {
    pub fn query_name(&self) -> &str {
        &self.query_name
    }

    pub fn mutation_name(&self) -> Option<&str> {
        self.mutation.as_ref().map(|_| self.mutation_name.as_str())
    }

    pub fn subscription_name(&self) -> Option<&str> {
        self.subscription
            .as_ref()
            .map(|_| self.subscription_name.as_str())
    }

    pub fn query_field(mut self, field: Field) -> Self {
        self.has_query_fields = true;
        self.query = self.query.field(field);
        self
    }

    pub fn mutation_field(mut self, field: Field) -> Self {
        self.mutation = Some(
            self.mutation
                .take()
                .unwrap_or_else(|| Object::new(&self.mutation_name))
                .field(field),
        );
        self
    }

    pub fn subscription_field(mut self, field: SubscriptionField) -> Self {
        self.subscription = Some(
            self.subscription
                .take()
                .unwrap_or_else(|| Subscription::new(&self.subscription_name))
                .field(field),
        );
        self
    }

    pub fn root_field(&self, name: &str) -> Option<Field> {
        self.roots
            .get(name)
            .and_then(|root| root_field(&self.shared, root))
    }

    pub fn register(mut self, mut builder: SchemaBuilder) -> SchemaBuilder {
        if !self.has_query_fields {
            self.query = self.query.field(Field::new(
                "_empty",
                TypeRef::named_nn(TypeRef::BOOLEAN),
                |_| FieldFuture::Value(Some(FieldValue::value(true))),
            ));
        }
        builder = builder.register(self.query);
        if let Some(mutation) = self.mutation {
            builder = builder.register(mutation);
        }
        if let Some(subscription) = self.subscription {
            builder = builder.register(subscription);
        }
        for ty in self.types {
            builder = builder.register(ty);
        }
        if !self.shared.schema.rest_catalog().fields.is_empty() {
            builder = builder.extension(rest_source::RestExecution);
        }
        if self.shared.options.disable_introspection {
            builder = builder.disable_introspection();
        }
        builder.extension(Execution {
            internal_errors: self.shared.internal_errors,
            max_root_fields: self.shared.options.max_root_fields,
        })
    }

    pub fn schema(self) -> SchemaBuilder {
        let builder = async_graphql::dynamic::Schema::build(
            &self.query_name,
            self.mutation_name(),
            self.subscription_name(),
        );
        self.register(builder)
    }
}

/// Builds the schema of each role in `roles`, keyed by role, as the routes take them.
///
/// `configure` receives the [`Builder`] of a role and returns its schema builder: add
/// sources, options and hand-written fields to the first and the pool, the subscription
/// engine and other data to the second.
///
/// ```
/// # use std::sync::Arc;
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let schema = Arc::new(rusuna::Schema::from_sdl(
///     r#"type Query { time: String @rest(source: "clock", path: "/now", roles: ["user"]) }"#,
/// )?);
/// let clock = rusuna_server::graphql::RestSource::new("clock", "https://clock.example")?;
/// let roles = ["admin", "user"];
/// let schemas = rusuna_server::graphql::role_schemas(&schema, roles, |builder| {
///     Ok(builder.rest(clock.clone()).build()?.schema())
/// })?;
/// assert_eq!(schemas.len(), 2);
/// # Ok(())
/// # }
/// ```
pub fn role_schemas<I, S, F>(
    schema: &Arc<rusuna::Schema>,
    roles: I,
    mut configure: F,
) -> Result<std::collections::HashMap<String, async_graphql::dynamic::Schema>, Error>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
    F: FnMut(Builder) -> Result<SchemaBuilder, Error>,
{
    roles
        .into_iter()
        .map(|role| {
            let role = role.into();
            let built = configure(Builder::new(schema.clone(), role.clone()))?
                .finish()
                .map_err(|error| Error::Build {
                    role: role.clone(),
                    message: error.to_string(),
                })?;
            Ok((role, built))
        })
        .collect()
}

#[cfg(feature = "postgres")]
pub fn parent_column<'a>(ctx: &ResolverContext<'a>, name: &str) -> async_graphql::Result<&'a Json> {
    let parent: &'a FieldValue<'a> = ctx.parent_value;
    parent
        .downcast_ref::<Json>()
        .and_then(|row| row.get(format!("{HIDDEN_PREFIX}{name}")))
        .ok_or_else(|| {
            async_graphql::Error::new(format!(
                "the parent row has no column {name}; declare it in the field's requirements"
            ))
        })
}

#[cfg(feature = "postgres")]
fn row_columns(schema: &rusuna::Schema) -> Result<BTreeMap<String, BTreeSet<String>>, Error> {
    let sdl = schema.expanded_sdl("admin").map_err(Error::Schema)?;
    let document =
        async_graphql::parser::parse_schema(&sdl).map_err(|e| Error::Sdl(e.to_string()))?;
    let mut types = BTreeMap::new();
    for definition in &document.definitions {
        if let TypeSystemDefinition::Type(ty) = definition {
            types.insert(ty.node.name.node.to_string(), &ty.node.kind);
        }
    }
    Ok(types
        .iter()
        .filter(|(name, _)| types.contains_key(&format!("{name}_bool_exp")))
        .filter_map(|(name, kind)| match kind {
            TypeKind::Object(object) => Some((
                name.clone(),
                object
                    .fields
                    .iter()
                    .filter(|f| {
                        !f.node
                            .directives
                            .iter()
                            .any(|directive| directive.node.name.node == "rest")
                            && !matches!(
                                types.get(named(&f.node.ty.node)),
                                Some(TypeKind::Object(_))
                            )
                    })
                    .map(|f| f.node.name.node.to_string())
                    .collect(),
            )),
            _ => None,
        })
        .collect())
}

fn named(ty: &Type) -> &str {
    match &ty.base {
        BaseType::Named(name) => name.as_str(),
        BaseType::List(inner) => named(inner),
    }
}

fn type_ref(ty: &Type) -> TypeRef {
    let base = match &ty.base {
        BaseType::Named(name) => TypeRef::Named(name.to_string().into()),
        BaseType::List(inner) => TypeRef::List(Box::new(type_ref(inner))),
    };
    if ty.nullable {
        base
    } else {
        TypeRef::NonNull(Box::new(base))
    }
}

fn input_value(definition: &InputValueDefinition, ty: TypeRef) -> InputValue {
    let mut value = InputValue::new(definition.name.node.to_string(), ty);
    if let Some(default) = &definition.default_value {
        value = value.default_value(default.node.clone());
    }
    if let Some(description) = &definition.description {
        value = value.description(description.node.clone());
    }
    value
}

fn prune(definitions: &mut BTreeMap<String, TypeKind>) {
    loop {
        let empty: BTreeSet<String> = definitions
            .iter()
            .filter(|(_, kind)| match kind {
                TypeKind::Object(object) => object.fields.is_empty(),
                TypeKind::InputObject(input) => input.fields.is_empty(),
                _ => false,
            })
            .map(|(name, _)| name.clone())
            .collect();
        if empty.is_empty() {
            return;
        }
        for name in &empty {
            definitions.remove(name);
        }
        for kind in definitions.values_mut() {
            match kind {
                TypeKind::Object(object) => {
                    object.fields.retain(|field| {
                        !empty.contains(named(&field.node.ty.node))
                            && field.node.arguments.iter().all(|argument| {
                                argument.node.ty.node.nullable
                                    || !empty.contains(named(&argument.node.ty.node))
                            })
                    });
                    for field in &mut object.fields {
                        field
                            .node
                            .arguments
                            .retain(|argument| !empty.contains(named(&argument.node.ty.node)));
                    }
                }
                TypeKind::InputObject(input) => {
                    input
                        .fields
                        .retain(|field| !empty.contains(named(&field.node.ty.node)));
                }
                _ => {}
            }
        }
    }
}

fn scalar_value(value: &Json) -> Value {
    match value {
        Json::Null => Value::Null,
        Json::Bool(v) => Value::Boolean(*v),
        Json::Number(v) => Value::Number(v.clone()),
        Json::String(v) => Value::String(v.clone()),
        Json::Array(v) => Value::List(v.iter().map(scalar_value).collect()),
        Json::Object(v) => Value::Object(
            v.iter()
                .map(|(k, v)| (Name::new(k), scalar_value(v)))
                .collect(),
        ),
    }
}

fn borrowed(value: &Json, shape: Shape) -> Option<FieldValue<'_>> {
    match (value, shape) {
        (Json::Null, _) => None,
        (Json::Array(items), Shape::Object) => Some(FieldValue::list(
            items.iter().map(|item| FieldValue::borrowed_any(item)),
        )),
        (value, Shape::Object) => Some(FieldValue::borrowed_any(value)),
        (value, Shape::Scalar) => Some(FieldValue::value(scalar_value(value))),
    }
}

fn owned<'a>(value: Json) -> Option<FieldValue<'a>> {
    match value {
        Json::Null => None,
        Json::Array(items) => Some(FieldValue::list(
            items.into_iter().map(FieldValue::owned_any),
        )),
        value => Some(FieldValue::owned_any(value)),
    }
}

fn child_value<'a>(ctx: &ResolverContext<'a>, shape: Shape) -> Option<FieldValue<'a>> {
    let parent: &'a FieldValue<'a> = ctx.parent_value;
    let field = ctx.ctx.field();
    let key = field.alias().unwrap_or(field.name());
    parent
        .downcast_ref::<Json>()
        .and_then(|row| row.get(key))
        .and_then(|value| borrowed(value, shape))
}

fn coded(message: impl Into<String>, code: &'static str) -> async_graphql::Error {
    async_graphql::Error::new(message).extend_with(|_, e| e.set("code", code))
}

fn internal(error: async_graphql::Error, expose: bool, detail: Value) -> async_graphql::Error {
    if expose {
        error.extend_with(|_, e| e.set("internal", detail))
    } else {
        error
    }
}

#[cfg(feature = "postgres")]
fn execution_error(error: &crate::postgres::Error, expose: bool) -> async_graphql::Error {
    let sqlstate = match error {
        crate::postgres::Error::Database(sqlx::Error::Database(db)) => {
            db.code().map(|code| code.into_owned())
        }
        _ => None,
    };
    let (code, message) = match error {
        crate::postgres::Error::PermissionCheck => (
            "permission-error",
            crate::postgres::PERMISSION_CHECK_MESSAGE,
        ),
        crate::postgres::Error::Parameter { .. } => {
            ("data-exception", "a value of the request is invalid")
        }
        _ => match sqlstate.as_deref().and_then(|code| code.get(..2)) {
            Some("23") => (
                "constraint-violation",
                "the request violates a database constraint",
            ),
            Some("22") => ("data-exception", "a value of the request is invalid"),
            _ => ("unexpected", "the database could not run the request"),
        },
    };
    let mut detail = async_graphql::indexmap::IndexMap::new();
    detail.insert(Name::new("message"), Value::String(error.to_string()));
    if let Some(sqlstate) = sqlstate {
        detail.insert(Name::new("sqlstate"), Value::String(sqlstate));
    }
    internal(coded(message, code), expose, Value::Object(detail))
}

struct Document<'a> {
    catalog: &'a Catalog,
    text: String,
    definitions: Vec<String>,
    variables: serde_json::Map<String, Json>,
    nulls: Nulls<'a>,
    #[cfg(feature = "postgres")]
    has_table_rest: bool,
}

struct Provided(BTreeSet<Name>);

#[derive(Clone, Copy)]
enum Nulls<'a> {
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    Keep,
    Explicit(&'a async_graphql::Context<'a>),
}

type Syntax = async_graphql::parser::types::Field;

fn omitted(ctx: &async_graphql::Context<'_>, syntax: &Syntax, argument: &str) -> bool {
    let Some(async_graphql_value::Value::Variable(name)) =
        syntax.get_argument(argument).map(|value| &value.node)
    else {
        return false;
    };
    ctx.data_opt::<Provided>()
        .is_none_or(|provided| !provided.0.contains(name))
        && ctx
            .query_env
            .operation
            .node
            .variable_definitions
            .iter()
            .any(|definition| {
                &definition.node.name.node == name && definition.node.default_value.is_none()
            })
}

fn syntax_fields<'a>(ctx: &'a async_graphql::Context<'a>, field: &'a Syntax) -> Vec<&'a Syntax> {
    use async_graphql::parser::types::Selection;
    let mut fields = Vec::new();
    let mut pending = vec![field.selection_set.node.items.iter()];
    while let Some(items) = pending.last_mut() {
        match items.next().map(|selection| &selection.node) {
            Some(Selection::Field(field)) => fields.push(&field.node),
            Some(Selection::FragmentSpread(spread)) => {
                if let Some(fragment) = ctx.query_env.fragments.get(&spread.node.fragment_name.node)
                {
                    pending.push(fragment.node.selection_set.node.items.iter());
                }
            }
            Some(Selection::InlineFragment(fragment)) => {
                pending.push(fragment.node.selection_set.node.items.iter());
            }
            None => {
                pending.pop();
            }
        }
    }
    fields
}

impl Document<'_> {
    fn field(
        &mut self,
        parent: &str,
        field: &SelectionField<'_>,
        child: Option<&str>,
        target: Option<&str>,
        syntax: Option<&Syntax>,
    ) -> async_graphql::Result<()> {
        let name = field.name();
        match (field.alias(), target) {
            (Some(alias), Some(target)) => write!(self.text, "{alias}: {target}")?,
            (None, Some(target)) => write!(self.text, "{name}: {target}")?,
            (Some(alias), None) => write!(self.text, "{alias}: {name}")?,
            (None, None) => self.text.push_str(name),
        }
        let mut arguments = field.arguments()?;
        if let Nulls::Explicit(ctx) = self.nulls {
            arguments.retain(|(name, value)| {
                *value != Value::Null
                    || syntax.is_some_and(|syntax| !omitted(ctx, syntax, name.as_str()))
            });
        }
        if !arguments.is_empty() {
            let types = self
                .catalog
                .arguments
                .get(&(parent.to_string(), name.to_string()));
            self.text.push('(');
            for (i, (key, value)) in arguments.into_iter().enumerate() {
                let ty = types
                    .and_then(|types| types.get(key.as_str()))
                    .ok_or_else(|| {
                        async_graphql::Error::new(format!("unknown argument {parent}.{name}.{key}"))
                    })?;
                if i > 0 {
                    self.text.push(' ');
                }
                self.argument(key.as_str(), ty, value.into_json()?)?;
            }
            self.text.push(')');
        }
        if let Some(child) = child {
            self.selection_body(child, std::slice::from_ref(field), syntax)?;
        }
        Ok(())
    }

    fn argument(&mut self, name: &str, ty: &str, value: Json) -> async_graphql::Result<()> {
        let variable = format!("v{}", self.definitions.len());
        write!(self.text, "{name}: ${variable}")?;
        self.definitions.push(format!("${variable}: {ty}"));
        self.variables.insert(variable, value);
        Ok(())
    }

    fn selection_body(
        &mut self,
        parent: &str,
        fields: &[SelectionField<'_>],
        syntax: Option<&Syntax>,
    ) -> async_graphql::Result<()> {
        self.text.push_str(" {");
        let start = self.text.len();
        for field in fields {
            self.selection(parent, field, syntax.filter(|_| fields.len() == 1))?;
        }
        if self.text.len() == start {
            self.text.push_str(" __typename");
        }
        self.text.push_str(" }");
        Ok(())
    }

    fn selection(
        &mut self,
        parent: &str,
        field: &SelectionField<'_>,
        syntax: Option<&Syntax>,
    ) -> async_graphql::Result<()> {
        let syntax = match (self.nulls, syntax) {
            (Nulls::Explicit(ctx), Some(syntax)) => syntax_fields(ctx, syntax),
            _ => Vec::new(),
        };
        for (index, item) in field.selection_set().enumerate() {
            let name = item.name();
            if name == "__typename" {
                continue;
            }
            let key = (parent.to_string(), name.to_string());
            #[cfg(feature = "postgres")]
            if let Some(projection) = self.catalog.extras.get(&key) {
                self.has_table_rest |= projection.rest;
                for column in &projection.columns {
                    write!(self.text, " {HIDDEN_PREFIX}{column}: {column}")?;
                }
                continue;
            }
            let child = self.catalog.children.get(&key).map(String::as_str);
            self.text.push(' ');
            self.field(parent, &item, child, None, syntax.get(index).copied())?;
        }
        Ok(())
    }
    fn finish(self, operation: &str) -> (String, Json) {
        let definitions = if self.definitions.is_empty() {
            String::new()
        } else {
            format!("({})", self.definitions.join(", "))
        };
        (
            format!("{operation}{definitions} {{ {} }}", self.text),
            Json::Object(self.variables),
        )
    }
}

#[cfg(feature = "postgres")]
fn render(
    shared: &Shared,
    root: &Root,
    field: &SelectionField<'_>,
) -> async_graphql::Result<(String, Json, bool)> {
    let (parent, operation) = match root.operation {
        Operation::Query => (shared.query.as_str(), "query"),
        Operation::Mutation => (shared.mutation.as_str(), "mutation"),
        Operation::Subscription => (shared.subscription.as_str(), "subscription"),
    };
    let child = shared
        .catalog
        .children
        .get(&(parent.to_string(), root.definition.name.node.to_string()))
        .map(String::as_str);
    let mut document = Document {
        catalog: &shared.catalog,
        text: String::new(),
        definitions: Vec::new(),
        variables: serde_json::Map::new(),
        nulls: Nulls::Keep,
        has_table_rest: false,
    };
    document.field(parent, field, child, None, None)?;
    let has_table_rest = document.has_table_rest;
    let (text, variables) = document.finish(operation);
    Ok((text, variables, has_table_rest))
}

#[derive(Default)]
struct State {
    #[cfg(feature = "postgres")]
    transaction: Option<Transaction<'static, Postgres>>,
    #[cfg(feature = "postgres")]
    read_only: bool,
    failed: bool,
    keys: BTreeSet<String>,
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
}

impl Slot {
    async fn resolve(
        &self,
        ctx: &ResolverContext<'_>,
        run: impl AsyncFnOnce(&mut State) -> async_graphql::Result<Option<FieldValue<'static>>>,
    ) -> async_graphql::Result<Option<FieldValue<'static>>> {
        let mut state = self.state.lock().await;
        if state.failed {
            return Ok(None);
        }
        let field = ctx.ctx.field();
        let key = field.alias().unwrap_or(field.name()).to_string();
        let result = if state.keys.insert(key.clone()) {
            run(&mut state).await
        } else {
            Err(coded(
                format!("the mutation repeats the root response key {key}"),
                "validation-failed",
            ))
        };
        if result.is_err() {
            state.failed = true;
            #[cfg(feature = "postgres")]
            if let Some(transaction) = state.transaction.take() {
                let _ = transaction.rollback().await;
            }
        }
        result
    }
}

fn session<'a>(
    role: &str,
    ctx: &ResolverContext<'a>,
) -> async_graphql::Result<&'a rusuna::Session> {
    let session = ctx
        .data::<rusuna::Session>()
        .map_err(|_| coded("the request carries no rusuna::Session", "access-denied"))?;
    if session.role != role {
        return Err(coded(
            format!(
                "the session role {} does not match the schema role {role}",
                session.role
            ),
            "access-denied",
        ));
    }
    Ok(session)
}

#[cfg(feature = "postgres")]
async fn subscribe<'a>(
    shared: &Shared,
    root: &Root,
    ctx: &ResolverContext<'a>,
) -> async_graphql::Result<impl Stream<Item = async_graphql::Result<FieldValue<'a>>> + use<'a>> {
    let session = session(&shared.role, ctx)?;
    let (text, variables, has_table_rest) = render(shared, root, &ctx.ctx.field())?;
    if has_table_rest {
        return Err(coded(
            "subscriptions cannot select table-to-REST fields",
            "validation-failed",
        ));
    }
    let permit = SubscriptionLimit::acquire(ctx)?;
    let subscriptions = ctx.data::<crate::postgres::Subscriptions>()?;
    let field = shared
        .schema
        .compile(&text, &variables, None, session)
        .map_err(|e| coded(e.to_string(), "validation-failed"))?
        .into_iter()
        .next()
        .ok_or_else(|| {
            coded(
                "the subscription selects no root field",
                "validation-failed",
            )
        })?;
    let subscription = subscriptions
        .subscribe(&shared.role, &field.compiled)
        .await
        .map_err(|e| execution_error(&e, shared.internal_errors))?;
    let expose = shared.internal_errors;
    Ok(futures_util::stream::unfold(
        (subscription, permit),
        move |(mut subscription, permit)| async move {
            let item = match subscription.next().await? {
                Ok(value) => Ok(owned(value).unwrap_or(FieldValue::NULL)),
                Err(error) => Err(execution_error(&error, expose)),
            };
            Some((item, (subscription, permit)))
        },
    ))
}

#[cfg(feature = "postgres")]
fn subscription_field(shared: &Arc<Shared>, root: &Root) -> SubscriptionField {
    let definition = &root.definition;
    let mut field = SubscriptionField::new(
        definition.name.node.to_string(),
        type_ref(&definition.ty.node),
        {
            let shared = shared.clone();
            let root = root.clone();
            move |ctx| {
                let shared = shared.clone();
                let root = root.clone();
                SubscriptionFieldFuture::new(async move { subscribe(&shared, &root, &ctx).await })
            }
        },
    );
    for argument in &definition.arguments {
        field = field.argument(InputValue::new(
            argument.node.name.node.to_string(),
            type_ref(&argument.node.ty.node),
        ));
    }
    field
}

#[cfg(feature = "postgres")]
async fn begin(
    pool: &PgPool,
    options: &Options,
    snapshot: bool,
) -> Result<Transaction<'static, Postgres>, crate::postgres::Error> {
    let mut transaction = pool.begin().await?;
    if snapshot {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *transaction)
            .await?;
    }
    if let Some(timeout) = options.statement_timeout {
        let millis = timeout.as_nanos().div_ceil(1_000_000).max(1);
        sqlx::query("SELECT set_config('statement_timeout', $1, true)")
            .bind(format!("{millis}ms"))
            .execute(&mut *transaction)
            .await?;
    }
    Ok(transaction)
}

#[cfg(feature = "postgres")]
async fn resolve_root(
    shared: &Shared,
    root: &Root,
    ctx: &ResolverContext<'_>,
) -> async_graphql::Result<Option<FieldValue<'static>>> {
    let session = session(&shared.role, ctx)?;
    let pool = ctx.data::<PgPool>()?;
    if root.operation == Operation::Query {
        let (text, variables, has_table_rest) = render(shared, root, &ctx.ctx.field())?;
        let fields = shared
            .schema
            .compile(&text, &variables, None, session)
            .map_err(|e| coded(e.to_string(), "validation-failed"))?;
        let Some(field) = fields.into_iter().next() else {
            return Ok(None);
        };
        let failed = |e: crate::postgres::Error| execution_error(&e, shared.internal_errors);
        let value = if shared.options.query_snapshot {
            let mut state = ctx.data::<Arc<Slot>>()?.state.lock().await;
            if state.transaction.is_none() {
                state.transaction = Some(begin(pool, &shared.options, true).await.map_err(failed)?);
                state.read_only = true;
            }
            crate::postgres::fetch(state.transaction.as_mut().unwrap(), &field.compiled)
                .await
                .map_err(failed)?
        } else if shared.options.statement_timeout.is_some() {
            let mut transaction = begin(pool, &shared.options, false).await.map_err(failed)?;
            let value = crate::postgres::fetch(&mut transaction, &field.compiled)
                .await
                .map_err(failed)?;
            transaction.commit().await.map_err(|e| failed(e.into()))?;
            value
        } else {
            let mut conn = pool.acquire().await.map_err(|e| failed(e.into()))?;
            crate::postgres::fetch(&mut conn, &field.compiled)
                .await
                .map_err(failed)?
        };
        if has_table_rest {
            rest_source::prepare_table(shared, ctx, &root.definition.ty.node, &value, session)
                .await?;
        }
        return Ok(owned(value));
    }
    ctx.data::<Arc<Slot>>()?
        .resolve(ctx, async |state| {
            let (text, variables, has_table_rest) = render(shared, root, &ctx.ctx.field())?;
            let fields = shared
                .schema
                .compile(&text, &variables, None, session)
                .map_err(|e| coded(e.to_string(), "validation-failed"))?;
            let Some(field) = fields.into_iter().next() else {
                return Ok(None);
            };
            if has_table_rest && !is_last_root(ctx.ctx) {
                return Err(coded(
                    "a mutation selects table-to-REST fields in its last root field only: their requests follow the commit",
                    "validation-failed",
                ));
            }
            if state.transaction.is_none() {
                state.transaction = Some(
                    begin(pool, &shared.options, false)
                        .await
                        .map_err(|e| execution_error(&e, shared.internal_errors))?,
                );
            }
            let transaction = state.transaction.as_mut().unwrap();
            let value = crate::postgres::fetch(transaction, &field.compiled)
                .await
                .map_err(|e| execution_error(&e, shared.internal_errors))?;
            if has_table_rest {
                let failed = !ctx
                    .ctx
                    .query_env
                    .errors
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty();
                if failed {
                    return Err(coded(
                        "the mutation is rolled back: an earlier field failed",
                        "unexpected",
                    ));
                }
                if let Some(transaction) = state.transaction.take() {
                    transaction
                        .commit()
                        .await
                        .map_err(|e| execution_error(&e.into(), shared.internal_errors))?;
                }
                rest_source::prepare_table(shared, ctx, &root.definition.ty.node, &value, session)
                    .await?;
            }
            Ok(owned(value))
        })
        .await
}

#[cfg(feature = "postgres")]
fn included(
    ctx: &async_graphql::Context<'_>,
    directives: &[async_graphql::Positioned<async_graphql::parser::types::Directive>],
) -> bool {
    directives.iter().all(|directive| {
        let skip = match directive.node.name.node.as_str() {
            "skip" => true,
            "include" => false,
            _ => return true,
        };
        let condition = match directive.node.get_argument("if").map(|value| &value.node) {
            Some(async_graphql_value::Value::Boolean(value)) => Some(*value),
            Some(async_graphql_value::Value::Variable(name)) => {
                match ctx.query_env.variables.get(name) {
                    Some(Value::Boolean(value)) => Some(*value),
                    _ => None,
                }
            }
            _ => None,
        };
        condition.is_none_or(|condition| condition != skip)
    })
}

#[cfg(feature = "postgres")]
fn is_last_root(ctx: &async_graphql::Context<'_>) -> bool {
    use async_graphql::parser::types::Selection;
    let mut last = None;
    let mut pending = vec![ctx.query_env.operation.node.selection_set.node.items.iter()];
    while let Some(items) = pending.last_mut() {
        match items.next().map(|selection| &selection.node) {
            Some(Selection::Field(field)) => {
                if included(ctx, &field.node.directives) {
                    last = Some(field.node.response_key().node.as_str());
                }
            }
            Some(Selection::FragmentSpread(spread)) => {
                if included(ctx, &spread.node.directives)
                    && let Some(fragment) =
                        ctx.query_env.fragments.get(&spread.node.fragment_name.node)
                {
                    pending.push(fragment.node.selection_set.node.items.iter());
                }
            }
            Some(Selection::InlineFragment(fragment)) => {
                if included(ctx, &fragment.node.directives) {
                    pending.push(fragment.node.selection_set.node.items.iter());
                }
            }
            None => {
                pending.pop();
            }
        }
    }
    let field = ctx.field();
    last == Some(field.alias().unwrap_or(field.name()))
}

fn root_field(shared: &Arc<Shared>, root: &Root) -> Option<Field> {
    let definition = &root.definition;
    let owner = match root.operation {
        Operation::Query => &shared.query,
        Operation::Mutation => &shared.mutation,
        #[cfg(feature = "postgres")]
        Operation::Subscription => unreachable!(),
    };
    if let Some(rest) = rest_source::RestRuntime::field(shared, owner, definition) {
        return Some(rest);
    }
    #[cfg(feature = "postgres")]
    {
        Some(table_field(shared, root))
    }
    #[cfg(not(feature = "postgres"))]
    {
        None
    }
}

#[cfg(feature = "postgres")]
fn table_field(shared: &Arc<Shared>, root: &Root) -> Field {
    let definition = &root.definition;
    let mut field = Field::new(
        definition.name.node.to_string(),
        type_ref(&definition.ty.node),
        {
            let shared = shared.clone();
            let root = root.clone();
            move |ctx| {
                let shared = shared.clone();
                let root = root.clone();
                FieldFuture::new(async move { resolve_root(&shared, &root, &ctx).await })
            }
        },
    );
    for argument in &definition.arguments {
        field = field.argument(InputValue::new(
            argument.node.name.node.to_string(),
            type_ref(&argument.node.ty.node),
        ));
    }
    field
}

struct Execution {
    internal_errors: bool,
    max_root_fields: Option<usize>,
}

impl ExtensionFactory for Execution {
    fn create(&self) -> Arc<dyn Extension> {
        Arc::new(ExecutionExtension {
            internal_errors: self.internal_errors,
            max_root_fields: self.max_root_fields,
        })
    }
}

struct ExecutionExtension {
    #[cfg_attr(not(feature = "postgres"), allow(dead_code))]
    internal_errors: bool,
    max_root_fields: Option<usize>,
}

fn root_fields(
    document: &async_graphql::parser::types::ExecutableDocument,
    operation: &async_graphql::parser::types::OperationDefinition,
) -> usize {
    use async_graphql::parser::types::Selection;
    let mut count = 0;
    let mut spreads = 0;
    let mut pending = vec![operation.selection_set.node.items.iter()];
    while let Some(items) = pending.last_mut() {
        match items.next().map(|selection| &selection.node) {
            Some(Selection::Field(_)) => count += 1,
            Some(Selection::FragmentSpread(spread)) => {
                spreads += 1;
                if spreads > MAX_ROOT_SPREADS {
                    return usize::MAX;
                }
                if let Some(fragment) = document.fragments.get(&spread.node.fragment_name.node) {
                    pending.push(fragment.node.selection_set.node.items.iter());
                }
            }
            Some(Selection::InlineFragment(fragment)) => {
                pending.push(fragment.node.selection_set.node.items.iter());
            }
            None => {
                pending.pop();
            }
        }
    }
    count
}

#[async_trait::async_trait]
impl Extension for ExecutionExtension {
    async fn prepare_request(
        &self,
        ctx: &ExtensionContext<'_>,
        mut request: Request,
        next: NextPrepareRequest<'_>,
    ) -> ServerResult<Request> {
        let operation_name = request.operation_name.clone();
        let max_root_fields = self.max_root_fields;
        let definitions: Vec<(Name, Option<Value>, bool)> = {
            let document = request.parsed_query()?;
            let operation = match &document.operations {
                DocumentOperations::Single(operation) => Some(operation),
                DocumentOperations::Multiple(operations) => match &operation_name {
                    Some(name) => operations.get(name.as_str()),
                    None if operations.len() == 1 => operations.values().next(),
                    None => None,
                },
            };
            if let (Some(max), Some(operation)) = (max_root_fields, operation)
                && root_fields(document, &operation.node) > max
            {
                return Err(coded(
                    format!("the operation selects more than {max} root fields"),
                    "validation-failed",
                )
                .into_server_error(operation.pos));
            }
            operation
                .map(|operation| {
                    operation
                        .node
                        .variable_definitions
                        .iter()
                        .map(|d| {
                            (
                                d.node.name.node.clone(),
                                d.node.default_value().cloned(),
                                d.node.var_type.node.nullable,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let provided = Provided(request.variables.keys().cloned().collect());
        request = request.data(provided);
        for (name, default, nullable) in definitions {
            if request.variables.contains_key(&name) {
                continue;
            }
            match default {
                Some(value) => {
                    request.variables.insert(name, value);
                }
                None if nullable => {
                    request.variables.insert(name, Value::Null);
                }
                None => {}
            }
        }
        next.run(ctx, request).await
    }

    async fn execute(
        &self,
        ctx: &ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: NextExecute<'_>,
    ) -> Response {
        let slot = Arc::new(Slot::default());
        let mut data = Data::default();
        data.insert(slot.clone());
        let mut response = next.run_with_data(ctx, operation_name, data).await;
        let state = slot.state.lock().await;
        #[cfg(feature = "postgres")]
        let mut state = state;
        #[cfg(feature = "postgres")]
        let transaction = state.transaction.take();
        if state.failed {
            response.data = Value::Null;
        }
        #[cfg(feature = "postgres")]
        if let Some(transaction) = transaction {
            if state.read_only {
                let _ = transaction.rollback().await;
            } else if response.errors.is_empty() {
                if let Err(error) = transaction.commit().await {
                    response.data = Value::Null;
                    response.errors.push(
                        execution_error(&error.into(), self.internal_errors)
                            .into_server_error(Default::default()),
                    );
                }
            } else {
                response.data = Value::Null;
                let _ = transaction.rollback().await;
            }
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn schema_error_exposes_source() {
        let schema_error = rusuna::Schema::from_sdl("type Query {").unwrap_err();
        let error = Error::Schema(schema_error);
        assert!(error.source().is_some());
    }
}
