//! Compiles GraphQL documents to one PostgreSQL statement per root field.
//!
//! ```
//! use rusuna::Schema;
//!
//! let schema = Schema::from_sdl(r#"
//!     type Author @table(name: "author") {
//!         id: Int!
//!         name: String!
//!     }
//!     type Query { authors: [Author!]! @list }
//! "#).unwrap();
//! let fields = schema.compile(
//!     "query Authors($limit: Int = 10) { authors(limit: $limit) { id name } }",
//!     &serde_json::json!({}),
//!     Some("Authors"),
//!     &rusuna::Session::new("admin"),
//! ).unwrap();
//! assert_eq!(fields[0].response_key, "authors");
//! assert!(fields[0].compiled.sql.starts_with("WITH"));
//! assert!(fields[0].compiled.params.is_empty());
//! ```

mod compiler;
mod graphql;
mod mutation;
mod statement;
pub use mutation::*;

pub use graphql::rest::{
    BodyTemplate, RestBatch, RestCatalog, RestColumn, RestField, RestMethod, RestPagination,
    RestPaginationMode, RestPermission, RestRelation, RestRemoteRelation, RestResponseField,
    Template, TemplatePart,
};
pub use graphql::soap::{SoapField, SoapNullWhen, XmlInput, XmlMapping, valid_xml_name};
pub use graphql::{CompiledField, MAX_DOCUMENT_BYTES, MAX_DOCUMENT_DEPTH, RestRelationQuery};

use compiler::model;
use std::collections::BTreeMap;
use std::fmt;

/// A value of a query, sent to the database as a statement parameter.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Text(String),
    Bool(bool),
    Float(f64),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Ascending, nulls last.
    Asc,
    /// Descending, nulls first.
    Desc,
    AscNullsFirst,
    AscNullsLast,
    DescNullsFirst,
    DescNullsLast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// At most one related row; the field is an object or null.
    Object,
    /// Any number of related rows; the field is a list.
    Array,
    Aggregate,
}

/// A field backed by a column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub field: String,
    pub column: String,
}

impl Column {
    pub fn new(field: impl Into<String>, column: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            column: column.into(),
        }
    }
}

/// A field backed by the rows of `target` whose `references` columns equal the `columns` of
/// this table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub field: String,
    pub kind: Kind,
    pub target: String,
    pub columns: Vec<String>,
    pub references: Vec<String>,
}

impl Relation {
    pub fn new<C: Into<String>, R: Into<String>>(
        field: impl Into<String>,
        kind: Kind,
        target: impl Into<String>,
        columns: impl IntoIterator<Item = C>,
        references: impl IntoIterator<Item = R>,
    ) -> Self {
        Self {
            field: field.into(),
            kind,
            target: target.into(),
            columns: columns.into_iter().map(Into::into).collect(),
            references: references.into_iter().map(Into::into).collect(),
        }
    }
}

/// A piece of a statement written by the schema author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlPart {
    /// SQL text, emitted as it is.
    Text(String),
    /// The value of the named argument, sent as a statement parameter.
    Argument(String),
}

/// Where the rows of a type come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    /// The SQL table, view or materialized view `schema`.`table`.
    Table,
    /// A statement written by the schema author and read as a subquery. Root fields of the
    /// type take `arguments`, in this order, and each [`SqlPart::Argument`] becomes a
    /// parameter.
    Statement {
        parts: Vec<SqlPart>,
        arguments: Vec<String>,
    },
    /// The rows a PostgreSQL function returns (`SETOF <table>` or `TABLE(...)`), called as
    /// `schema`.`name`(argument => $n, …) with every argument of the root field, in this order.
    Function {
        schema: String,
        name: String,
        arguments: Vec<String>,
    },
}

fn body_model(body: Body) -> model::Body {
    match body {
        Body::Table => model::Body::Relation,
        Body::Statement { parts, arguments } => model::Body::Statement {
            parts: parts
                .into_iter()
                .map(|part| match part {
                    SqlPart::Text(sql) => model::Part::Text { sql },
                    SqlPart::Argument(name) => model::Part::Arg { name },
                })
                .collect(),
            parameters: arguments,
        },
        Body::Function {
            schema,
            name,
            arguments,
        } => model::Body::Function {
            schema,
            name,
            parameters: arguments,
        },
    }
}

fn check_body(owner: &str, body: &Body) -> Result<(), Error> {
    let invalid = |message: String| Error::InvalidStatement {
        table: owner.to_string(),
        message,
    };
    match body {
        Body::Table => Ok(()),
        Body::Statement { parts, arguments } => {
            let sql: String = parts
                .iter()
                .map(|part| match part {
                    SqlPart::Text(text) => text.clone(),
                    SqlPart::Argument(name) => format!("{{{{{name}}}}}"),
                })
                .collect();
            if statement::parse(&sql, arguments).map_err(invalid)? != statement::merged(parts) {
                return Err(invalid("a text part contains `{{`".into()));
            }
            Ok(())
        }
        Body::Function {
            name, arguments, ..
        } => {
            if name.is_empty() {
                return Err(invalid("the function name is empty".into()));
            }
            statement::check_arguments(arguments).map_err(invalid)
        }
    }
}

/// A table exposed under the GraphQL type `name` and targeted by roots and relations.
#[derive(Debug, Clone, PartialEq)]
pub struct Table {
    pub name: String,
    pub schema: String,
    pub table: String,
    pub columns: Vec<Column>,
    pub relations: Vec<Relation>,
    pub permissions: Vec<Permission>,
    pub write_permissions: Vec<WritePermission>,
    pub primary_key: Option<PrimaryKey>,
    /// A table that is only read, such as a view or a materialized view: it has no
    /// mutation roots and no write permissions.
    pub read_only: bool,
    pub body: Body,
}

impl Table {
    pub fn new(
        name: impl Into<String>,
        schema: impl Into<String>,
        table: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            schema: schema.into(),
            table: table.into(),
            columns: Vec::new(),
            relations: Vec::new(),
            permissions: Vec::new(),
            write_permissions: Vec::new(),
            primary_key: None,
            read_only: false,
            body: Body::Table,
        }
    }

    /// A read-only type whose rows are the result of `sql`, a single SELECT statement in which
    /// `{{name}}` stands for the value of the argument `name`. The statement is trusted input
    /// of the schema author; it may not contain `$`, `;`, comments or backslashes, and
    /// `{{` only outside quoted text.
    pub fn statement(
        name: impl Into<String>,
        sql: &str,
        arguments: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, Error> {
        let name = name.into();
        let arguments: Vec<String> = arguments.into_iter().map(Into::into).collect();
        let parts =
            statement::parse(sql, &arguments).map_err(|message| Error::InvalidStatement {
                table: name.clone(),
                message,
            })?;
        let mut table = Self::new(name, "", "").read_only();
        table.body = Body::Statement { parts, arguments };
        Ok(table)
    }

    /// A read-only type whose rows are the result of the PostgreSQL function
    /// `schema`.`function`, a function returning `TABLE(...)` or `SETOF` a row type. Its root
    /// fields take `arguments`, passed by name.
    pub fn function(
        name: impl Into<String>,
        schema: impl Into<String>,
        function: impl Into<String>,
        arguments: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        let mut table = Self::new(name, "", "").read_only();
        table.body = Body::Function {
            schema: schema.into(),
            name: function.into(),
            arguments: arguments.into_iter().map(Into::into).collect(),
        };
        table
    }

    /// Marks the table as read-only.
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    pub fn column(mut self, field: impl Into<String>, column: impl Into<String>) -> Self {
        self.columns.push(Column::new(field, column));
        self
    }

    pub fn relation(mut self, relation: Relation) -> Self {
        self.relations.push(relation);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comparison {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    Like,
    Nlike,
    Ilike,
    Nilike,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Filter<V = Value> {
    Compare {
        field: String,
        op: Comparison,
        value: V,
    },
    In {
        field: String,
        negated: bool,
        values: Vec<V>,
    },
    IsNull {
        field: String,
        value: bool,
    },
    And(Vec<Filter<V>>),
    Or(Vec<Filter<V>>),
    Not(Box<Filter<V>>),
    Relation {
        field: String,
        filter: Box<Filter<V>>,
    },
}

impl<V> Filter<V> {
    pub fn compare(field: impl Into<String>, op: Comparison, value: V) -> Self {
        Self::Compare {
            field: field.into(),
            op,
            value,
        }
    }

    pub fn eq(field: impl Into<String>, value: V) -> Self {
        Self::compare(field, Comparison::Eq, value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operand {
    Literal(Value),
    Session(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Permission {
    pub role: String,
    pub filter: Filter<Operand>,
    pub columns: Vec<String>,
    pub allow_aggregations: bool,
    /// The most rows the role reads from a list root, an array relationship or the `nodes`
    /// of an aggregate. Aggregate values are computed over the rows the query selects.
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub role: String,
    pub variables: BTreeMap<String, Value>,
}

impl Session {
    pub fn new(role: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            variables: BTreeMap::new(),
        }
    }

    pub fn from_json(
        role: impl Into<String>,
        variables: &serde_json::Value,
    ) -> Result<Self, Error> {
        let invalid = || Error::Document {
            message: "session must be a JSON object of scalar values within the input byte limit"
                .into(),
            line: 1,
            column: 1,
        };
        let object = variables.as_object().ok_or_else(invalid)?;
        if object
            .values()
            .any(|value| value.is_array() || value.is_object())
        {
            return Err(invalid());
        }
        if serde_json::to_vec(variables).map_err(|_| invalid())?.len() > MAX_DOCUMENT_BYTES {
            return Err(invalid());
        }
        let mut session = Self::new(role);
        for (name, value) in object {
            let value = match value {
                serde_json::Value::String(v) => Value::Text(v.clone()),
                serde_json::Value::Bool(v) => Value::Bool(*v),
                serde_json::Value::Null => Value::Null,
                serde_json::Value::Number(v) => {
                    if let Some(v) = v.as_i64() {
                        Value::Int(v)
                    } else {
                        Value::Float(v.as_f64().filter(|v| v.is_finite()).ok_or_else(invalid)?)
                    }
                }
                _ => return Err(invalid()),
            };
            session.variables.insert(name.clone(), value);
        }
        Ok(session)
    }

    pub fn variable(mut self, name: impl Into<String>, value: Value) -> Self {
        self.variables.insert(name.into(), value);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub field: String,
    pub direction: Direction,
}

/// A field of a query with its arguments and its own selection.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    pub alias: String,
    pub name: String,
    pub filter: Option<Filter>,
    pub order_by: Vec<Order>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub fields: Vec<Selection>,
    pub mutation: Option<MutationArguments>,
    pub primary_key: Option<(String, Vec<(String, Value)>)>,
    /// The arguments of a root field whose type is read from a statement, in the order the
    /// type declares them.
    pub arguments: Vec<(String, Value)>,
}

impl Selection {
    pub fn new(name: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            alias: name.clone(),
            name,
            filter: None,
            order_by: Vec::new(),
            limit: None,
            offset: None,
            fields: Vec::new(),
            mutation: None,
            primary_key: None,
            arguments: Vec::new(),
        }
    }

    pub fn argument(mut self, name: impl Into<String>, value: Value) -> Self {
        self.arguments.push((name.into(), value));
        self
    }

    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = alias.into();
        self
    }

    pub fn filter(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
    }

    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    pub fn order_by(mut self, field: impl Into<String>, direction: Direction) -> Self {
        self.order_by.push(Order {
            field: field.into(),
            direction,
        });
        self
    }

    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn field(mut self, field: Selection) -> Self {
        self.fields.push(field);
        self
    }
}

/// One SQL statement and its parameters, in the order of `$1`, `$2`, ….
///
/// The statement returns one row with one nullable `json` column: a list, an object or null.
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    pub sql: String,
    pub params: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Document {
        message: String,
        line: usize,
        column: usize,
    },
    /// No table has this name.
    UnknownType {
        name: String,
    },
    SoapField {
        field: String,
    },
    RestField {
        field: String,
    },
    UnknownRoot {
        name: String,
    },
    /// The table has no column or relation with this field name.
    UnknownField {
        table: String,
        field: String,
    },
    /// A column was given arguments or a selection.
    ColumnArguments {
        table: String,
        field: String,
    },
    /// An object relation was given arguments.
    ObjectArguments {
        table: String,
        field: String,
    },
    /// The relation has no columns, or `columns` and `references` differ in length.
    InvalidRelation {
        table: String,
        field: String,
    },
    /// The selection on this table is empty or too large, or an alias is empty, longer than
    /// 63 bytes, repeated or reserved.
    InvalidSelection {
        table: String,
    },
    /// The query or filter exceeds its nesting limit.
    TooDeep,
    InvalidFilter,
    MissingSession {
        name: String,
    },
    InvalidPermission {
        name: String,
    },
    /// The arguments of a root field differ from the ones its type declares, or another field
    /// was given arguments of a statement.
    InvalidArguments {
        table: String,
    },
    /// The statement or function call of a type or root field cannot be read.
    InvalidStatement {
        table: String,
        message: String,
    },
    /// The table is read-only and cannot be the target of a mutation or a write permission.
    ReadOnly {
        table: String,
    },
    /// Two fields of a table that can be written map to the same SQL column.
    DuplicateColumn {
        table: String,
        column: String,
    },
    /// A write permission sets the preset of a field more than once.
    DuplicatePreset {
        table: String,
        field: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Document {
                message,
                line,
                column,
            } => write!(f, "{line}:{column}: {message}"),
            Self::MissingSession { name } => write!(f, "session variable `{name}` is missing"),
            Self::InvalidPermission { name } => {
                write!(f, "permission requirements for `{name}` are not satisfied")
            }
            Self::ReadOnly { table } => write!(f, "`{table}` is read-only"),
            Self::DuplicateColumn { table, column } => write!(
                f,
                "two fields of `{table}` map to the SQL column `{column}`; only a read-only table may repeat a column"
            ),
            Self::DuplicatePreset { table, field } => write!(
                f,
                "a write permission of `{table}` sets the preset of `{field}` more than once"
            ),
            Self::InvalidArguments { table } => {
                write!(
                    f,
                    "the arguments of `{table}` differ from its declared arguments"
                )
            }
            Self::InvalidStatement { table, message } => {
                write!(
                    f,
                    "the statement or function of `{table}` is invalid: {message}"
                )
            }
            Self::SoapField { field } => {
                write!(f, "the SOAP root field `{field}` has no SQL statement")
            }
            Self::RestField { field } => {
                write!(f, "the REST root field `{field}` has no SQL statement")
            }
            Self::UnknownRoot { name } => write!(f, "no root field is named `{name}`"),
            Self::UnknownType { name } => write!(f, "no table is named `{name}`"),
            Self::UnknownField { table, field } => write!(f, "`{table}` has no field `{field}`"),
            Self::ColumnArguments { table, field } => {
                write!(
                    f,
                    "the column `{table}.{field}` takes neither arguments nor a selection"
                )
            }
            Self::ObjectArguments { table, field } => {
                write!(
                    f,
                    "the object relation `{table}.{field}` takes no arguments"
                )
            }
            Self::InvalidRelation { table, field } => {
                write!(
                    f,
                    "the relation `{table}.{field}` needs as many columns as references, and at least one"
                )
            }
            Self::InvalidSelection { table } => write!(
                f,
                "the selection on `{table}` needs 1 to {MAX_FIELDS} fields with distinct aliases of 1 to 63 bytes"
            ),
            Self::InvalidFilter => write!(
                f,
                "the filter contains null, a nonfinite float, or too many entries"
            ),
            Self::TooDeep => write!(
                f,
                "the query or filter exceeds its nesting limit ({MAX_DEPTH} relation levels, {MAX_FILTER_DEPTH} filter edges)"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// The deepest nesting of relations a query may have.
pub const MAX_DEPTH: usize = 32;

/// The largest number of fields one selection may have.
pub const MAX_FIELDS: usize = 1000;
pub const MAX_FILTER_DEPTH: usize = 32;
pub const MAX_IN_VALUES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    List,
    Aggregate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootField {
    pub field: String,
    pub target: String,
    pub kind: RootKind,
    /// Reads the rows of the root from this body instead of the target's, as from a function
    /// that returns `SETOF` the target's rows. The rows keep the target's relationships and
    /// permissions.
    pub body: Option<Body>,
}

impl RootField {
    pub fn new(field: impl Into<String>, target: impl Into<String>, kind: RootKind) -> Self {
        Self {
            field: field.into(),
            target: target.into(),
            kind,
            body: None,
        }
    }

    pub fn body(mut self, body: Body) -> Self {
        self.body = Some(body);
        self
    }
}

/// The tables and relations queries are compiled against.
#[derive(Debug, Clone)]
pub struct Schema {
    model: model::Schema,
    writes: model::WriteCatalog,
    read_only: std::collections::BTreeSet<String>,
    document: Option<graphql::DocumentSchema>,
    role_documents: std::sync::Arc<
        std::sync::RwLock<BTreeMap<String, std::sync::Arc<graphql::DocumentSchema>>>,
    >,
    rest: RestCatalog,
}

impl Schema {
    pub fn new(tables: Vec<Table>, roots: Vec<RootField>) -> Result<Self, Error> {
        for table in &tables {
            check_body(&table.name, &table.body)?;
        }
        for root in &roots {
            if let Some(body) = &root.body {
                check_body(&root.field, body)?;
            }
        }
        let permissions = tables
            .iter()
            .flat_map(|t| t.permissions.iter().map(move |p| (t, p)))
            .map(|(t, p)| {
                Ok(model::Permission {
                    target: t.name.clone(),
                    role: p.role.clone(),
                    conds: permission_filter_model(&p.filter, 0)?,
                    columns: p.columns.clone(),
                    aggregations: p.allow_aggregations,
                    limit: p.limit.map(Into::into),
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if let Some(table) = tables
            .iter()
            .find(|t| t.read_only && !t.write_permissions.is_empty())
        {
            return Err(Error::ReadOnly {
                table: table.name.clone(),
            });
        }
        for table in &tables {
            let mut columns = std::collections::BTreeSet::new();
            if !table.read_only
                && let Some(column) = table
                    .columns
                    .iter()
                    .find(|column| !columns.insert(column.column.as_str()))
            {
                return Err(Error::DuplicateColumn {
                    table: table.name.clone(),
                    column: column.column.clone(),
                });
            }
            for permission in &table.write_permissions {
                let mut fields = std::collections::BTreeSet::new();
                if let Some((field, _)) = permission
                    .presets
                    .iter()
                    .find(|(field, _)| !fields.insert(field.as_str()))
                {
                    return Err(Error::DuplicatePreset {
                        table: table.name.clone(),
                        field: field.clone(),
                    });
                }
            }
        }
        let writes = mutation::catalog(&tables)?;
        Ok(Self {
            writes,
            read_only: tables
                .iter()
                .filter(|t| t.read_only)
                .map(|t| t.name.clone())
                .collect(),
            document: None,
            role_documents: std::sync::Arc::default(),
            rest: RestCatalog::default(),
            model: model::Schema {
                permissions,
                tables: tables.into_iter().map(table_model).collect(),
                roots: roots
                    .into_iter()
                    .map(|root| model::RootField {
                        field: root.field,
                        target: root.target,
                        kind: match root.kind {
                            RootKind::List => model::RootKind::List,
                            RootKind::Aggregate => model::RootKind::Aggregate,
                        },
                        body: root.body.map(body_model),
                    })
                    .collect(),
            },
        })
    }

    pub fn has_tables(&self) -> bool {
        !self.model.tables.is_empty()
    }

    pub fn rest_catalog(&self) -> &RestCatalog {
        &self.rest
    }

    pub fn roles(&self) -> Vec<String> {
        let mut roles: Vec<String> = std::iter::once("admin".to_string())
            .chain(self.model.permissions.iter().map(|p| p.role.clone()))
            .chain(self.writes.permissions.iter().map(|p| p.role.clone()))
            .chain(
                self.rest
                    .permissions
                    .values()
                    .flat_map(|roles| roles.keys().cloned()),
            )
            .chain(
                self.rest
                    .fields
                    .values()
                    .flat_map(|f| f.roles.iter().cloned()),
            )
            .collect();
        roles.sort();
        roles.dedup();
        roles
    }

    /// Compiles the root field `root` into one statement.
    pub fn compile_selection(
        &self,
        root: &Selection,
        session: &Session,
    ) -> Result<Compiled, Error> {
        if let Some(input) = &root.mutation {
            return self.compile_mutation(input, &root.fields, session);
        }
        if let Some((target, values)) = &root.primary_key {
            return mutation::compile_primary(self, target, values, &root.fields, session);
        }
        if let Some(document) = &self.document {
            let key = (document.query.clone(), root.name.clone());
            if self.rest.soap_field(&key).is_some() {
                return Err(Error::SoapField {
                    field: root.name.clone(),
                });
            }
            if self.rest.fields.contains_key(&key) {
                return Err(Error::RestField {
                    field: root.name.clone(),
                });
            }
        }
        let root = selection_model(root, 0)?;
        match model::run(self.model.clone(), session_model(session), root) {
            Ok(compiled) => Ok(Compiled {
                sql: compiled.sql,
                params: compiled.params.into_iter().map(value).collect(),
            }),
            Err(error) => Err(error_from_model(error)),
        }
    }
}

fn table_model(table: Table) -> model::Table {
    model::Table {
        name: table.name,
        schema: table.schema,
        table: table.table,
        columns: table
            .columns
            .into_iter()
            .map(|column| model::Column {
                field: column.field,
                column: column.column,
            })
            .collect(),
        relations: table
            .relations
            .into_iter()
            .map(|relation| model::Relation {
                field: relation.field,
                kind: match relation.kind {
                    Kind::Object => model::Kind::Object,
                    Kind::Array => model::Kind::Array,
                    Kind::Aggregate => model::Kind::Aggregate,
                },
                target: relation.target,
                parent: relation.columns,
                child: relation.references,
            })
            .collect(),
        body: body_model(table.body),
    }
}

fn selection_model(selection: &Selection, depth: usize) -> Result<model::Selection, Error> {
    if depth > MAX_DEPTH + 4 {
        return Err(Error::TooDeep);
    }
    Ok(model::Selection {
        alias: selection.alias.clone(),
        name: selection.name.clone(),
        arguments: selection
            .arguments
            .iter()
            .map(|(name, value)| (name.clone(), value_model(value)))
            .collect(),
        conds: selection
            .filter
            .as_ref()
            .map(|filter| filter_model(filter, 0))
            .transpose()?,
        order: selection
            .order_by
            .iter()
            .map(|order| model::Order {
                field: order.field.clone(),
                direction: match order.direction {
                    Direction::Asc => model::Direction::Asc,
                    Direction::Desc => model::Direction::Desc,
                    Direction::DescNullsLast => model::Direction::DescNullsLast,
                    Direction::DescNullsFirst => model::Direction::DescNullsFirst,
                    Direction::AscNullsLast => model::Direction::AscNullsLast,
                    Direction::AscNullsFirst => model::Direction::AscNullsFirst,
                },
            })
            .collect(),
        limit: selection.limit.map(Into::into),
        offset: selection.offset.map(Into::into),
        children: selection
            .fields
            .iter()
            .map(|field| selection_model(field, depth + 1))
            .collect::<Result<_, _>>()?,
    })
}

fn filter_model(filter: &Filter, depth: usize) -> Result<model::ExpressionStringModelValue, Error> {
    if depth > MAX_FILTER_DEPTH {
        return Err(Error::TooDeep);
    }
    Ok(match filter {
        Filter::Compare { field, op, value } => model::ExpressionStringModelValue::Compare {
            field: field.clone(),
            op: match op {
                Comparison::Eq => model::Comparison::Eq,
                Comparison::Neq => model::Comparison::Neq,
                Comparison::Gt => model::Comparison::Gt,
                Comparison::Gte => model::Comparison::Gte,
                Comparison::Lt => model::Comparison::Lt,
                Comparison::Lte => model::Comparison::Lte,
                Comparison::Like => model::Comparison::Like,
                Comparison::Nlike => model::Comparison::Nlike,
                Comparison::Ilike => model::Comparison::Ilike,
                Comparison::Nilike => model::Comparison::Nilike,
            },
            value: value_model(value),
        },
        Filter::In {
            field,
            negated,
            values,
        } => model::ExpressionStringModelValue::Member {
            field: field.clone(),
            negated: *negated,
            values: values.iter().map(value_model).collect(),
        },
        Filter::IsNull { field, value } => model::ExpressionStringModelValue::IsNull {
            field: field.clone(),
            value: *value,
        },
        Filter::And(filters) => model::ExpressionStringModelValue::And {
            children: filters
                .iter()
                .map(|f| filter_model(f, depth + 1))
                .collect::<Result<_, _>>()?,
        },
        Filter::Or(filters) => model::ExpressionStringModelValue::Or {
            children: filters
                .iter()
                .map(|f| filter_model(f, depth + 1))
                .collect::<Result<_, _>>()?,
        },
        Filter::Not(filter) => model::ExpressionStringModelValue::Not {
            child: Box::new(filter_model(filter, depth + 1)?),
        },
        Filter::Relation { field, filter } => model::ExpressionStringModelValue::Relation {
            reference: field.clone(),
            child: Box::new(filter_model(filter, depth + 1)?),
        },
    })
}

fn permission_filter_model(
    filter: &Filter<Operand>,
    depth: usize,
) -> Result<model::ExpressionStringModelOperand, Error> {
    if depth > MAX_FILTER_DEPTH {
        return Err(Error::TooDeep);
    }
    Ok(match filter {
        Filter::Compare { field, op, value } => model::ExpressionStringModelOperand::Compare {
            field: field.clone(),
            op: match op {
                Comparison::Eq => model::Comparison::Eq,
                Comparison::Neq => model::Comparison::Neq,
                Comparison::Gt => model::Comparison::Gt,
                Comparison::Gte => model::Comparison::Gte,
                Comparison::Lt => model::Comparison::Lt,
                Comparison::Lte => model::Comparison::Lte,
                Comparison::Like => model::Comparison::Like,
                Comparison::Nlike => model::Comparison::Nlike,
                Comparison::Ilike => model::Comparison::Ilike,
                Comparison::Nilike => model::Comparison::Nilike,
            },
            value: operand_model(value),
        },
        Filter::In {
            field,
            negated,
            values,
        } => model::ExpressionStringModelOperand::Member {
            field: field.clone(),
            negated: *negated,
            values: values.iter().map(operand_model).collect(),
        },
        Filter::IsNull { field, value } => model::ExpressionStringModelOperand::IsNull {
            field: field.clone(),
            value: *value,
        },
        Filter::And(filters) => model::ExpressionStringModelOperand::And {
            children: filters
                .iter()
                .map(|f| permission_filter_model(f, depth + 1))
                .collect::<Result<_, _>>()?,
        },
        Filter::Or(filters) => model::ExpressionStringModelOperand::Or {
            children: filters
                .iter()
                .map(|f| permission_filter_model(f, depth + 1))
                .collect::<Result<_, _>>()?,
        },
        Filter::Not(filter) => model::ExpressionStringModelOperand::Not {
            child: Box::new(permission_filter_model(filter, depth + 1)?),
        },
        Filter::Relation { field, filter } => model::ExpressionStringModelOperand::Relation {
            reference: field.clone(),
            child: Box::new(permission_filter_model(filter, depth + 1)?),
        },
    })
}

fn operand_model(value: &Operand) -> model::Operand {
    match value {
        Operand::Literal(value) => model::Operand::Literal {
            value: value_model(value),
        },
        Operand::Session(name) => model::Operand::Session { name: name.clone() },
    }
}

fn session_model(session: &Session) -> model::Session {
    model::Session {
        role: session.role.clone(),
        variables: session
            .variables
            .iter()
            .map(|(name, value)| (name.clone(), value_model(value)))
            .collect(),
    }
}

fn value_model(value: &Value) -> model::Value {
    match value {
        Value::Int(v) => model::Value::Int { v: (*v).into() },
        Value::Text(v) => model::Value::Text { v: v.clone() },
        Value::Bool(v) => model::Value::Bool { v: *v },
        Value::Float(v) => model::Value::Float { bits: v.to_bits() },
        Value::Null => model::Value::Null,
    }
}

fn value(value: model::Value) -> Value {
    match value {
        model::Value::Int { v } => {
            Value::Int(i64::try_from(v).expect("the parameters are the values of the selection"))
        }
        model::Value::Text { v } => Value::Text(v),
        model::Value::Bool { v } => Value::Bool(v),
        model::Value::Float { bits } => Value::Float(f64::from_bits(bits)),
        model::Value::Null => Value::Null,
    }
}

fn error_from_model(error: model::Error) -> Error {
    match error {
        model::Error::UnknownRoot { name } => Error::UnknownRoot { name },
        model::Error::UnknownType { name } => Error::UnknownType { name },
        model::Error::UnknownField { r#type, field } => Error::UnknownField {
            table: r#type,
            field,
        },
        model::Error::ColumnArguments { r#type, field } => Error::ColumnArguments {
            table: r#type,
            field,
        },
        model::Error::ObjectArguments { r#type, field } => Error::ObjectArguments {
            table: r#type,
            field,
        },
        model::Error::InvalidRelation { r#type, field } => Error::InvalidRelation {
            table: r#type,
            field,
        },
        model::Error::InvalidSelection { r#type } => Error::InvalidSelection { table: r#type },
        model::Error::MissingSession { name } => Error::MissingSession { name },
        model::Error::InvalidPermission { name } => Error::InvalidPermission { name },
        model::Error::InvalidArguments { r#type } => Error::InvalidArguments { table: r#type },
        model::Error::TooDeep => Error::TooDeep,
        model::Error::InvalidFilter => Error::InvalidFilter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_match_the_lean_definitions() {
        assert_eq!(model::max_depth(), (MAX_DEPTH as u64).into());
        assert_eq!(model::max_fields(), (MAX_FIELDS as u64).into());
        assert_eq!(model::max_filter_depth(), (MAX_FILTER_DEPTH as u64).into());
        assert_eq!(model::max_in_values(), (MAX_IN_VALUES as u64).into());
    }

    #[test]
    fn lean_rejects_filters_beyond_the_depth_limit() {
        let schema = model::Schema {
            tables: vec![],
            roots: vec![],
            permissions: vec![],
        };
        let table = table_model(Table::new("t", "public", "t").column("id", "id"));
        let filter = (0..=MAX_FILTER_DEPTH).fold(
            model::ExpressionStringModelValue::IsNull {
                field: "id".into(),
                value: true,
            },
            |child, _| model::ExpressionStringModelValue::Not {
                child: Box::new(child),
            },
        );
        assert!(matches!(
            model::resolve_expression(schema, table, 0u64.into(), filter),
            Err(model::Error::TooDeep)
        ));
    }
}
