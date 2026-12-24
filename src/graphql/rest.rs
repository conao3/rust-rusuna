use super::schema::{directives, string, strings};
use super::soap::{self, SoapField, XmlInput, XmlMapping};
use super::*;
use crate::{Filter, Operand};
use async_graphql_parser::Positioned;
use async_graphql_value::ConstValue;
use serde_json::Value as Json;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default)]
pub struct RestCatalog {
    pub fields: BTreeMap<(String, String), RestField>,
    pub objects: BTreeMap<String, BTreeMap<String, RestColumn>>,
    pub relations: BTreeMap<(String, String), RestRelation>,
    pub remote_relations: BTreeMap<(String, String), RestRemoteRelation>,
    pub response_fields: BTreeMap<String, BTreeMap<String, RestResponseField>>,
    pub permissions: BTreeMap<String, BTreeMap<String, RestPermission>>,
    pub aggregate_types: BTreeSet<String>,
    pub enums: BTreeMap<String, BTreeSet<String>>,
    filter_types: BTreeSet<String>,
    soap_fields: BTreeMap<(String, String), SoapField>,
    xml_fields: BTreeMap<(String, String), XmlMapping>,
    xml_types: BTreeMap<String, XmlMapping>,
    xml_inputs: BTreeMap<String, Vec<XmlInput>>,
}

#[derive(Debug, Clone)]
pub struct RestPermission {
    pub columns: BTreeSet<String>,
    pub filter: Filter<Operand>,
    pub limit: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RestColumn {
    pub key: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub enum RestResponseField {
    Body,
    Header(String),
    SoapHeader { name: String, namespace: String },
}

#[derive(Debug, Clone)]
pub struct RestRelation {
    pub target: String,
    pub columns: Vec<String>,
    pub references: Vec<String>,
    pub list: bool,
}

#[derive(Debug, Clone)]
pub struct RestRemoteRelation {
    pub schema: String,
    pub field: String,
    pub arguments: BTreeMap<String, Template>,
    pub output: Type,
}

#[derive(Debug, Clone)]
pub struct RestField {
    pub source: String,
    pub method: RestMethod,
    pub body: Option<BTreeMap<String, BodyTemplate>>,
    pub path: Vec<Template>,
    pub query: Vec<(String, Template)>,
    pub result: Vec<String>,
    pub not_found_null: bool,
    pub roles: BTreeSet<String>,
    pub table_columns: Option<Vec<String>>,
    pub batch: Option<RestBatch>,
    pub paginate: Option<RestPagination>,
    pub filter: bool,
    pub subscribe: bool,
    pub output: Type,
    pub aggregate: bool,
}

#[derive(Debug, Clone)]
pub struct RestBatch {
    pub query: String,
    pub key: String,
    pub max_size: usize,
}

#[derive(Debug, Clone)]
pub struct RestPagination {
    pub mode: RestPaginationMode,
    pub max_pages: usize,
}

#[derive(Debug, Clone)]
pub enum RestPaginationMode {
    Link,
    Cursor { next: Vec<String>, query: String },
    Offset { query: String, size: usize },
}

impl RestCatalog {
    pub fn soap_field(&self, key: &(String, String)) -> Option<&SoapField> {
        self.soap_fields.get(key)
    }

    pub fn xml_field(&self, key: &(String, String)) -> Option<&XmlMapping> {
        self.xml_fields.get(key)
    }

    pub fn xml_type(&self, name: &str) -> Option<&XmlMapping> {
        self.xml_types.get(name)
    }

    pub fn xml_input(&self, name: &str) -> Option<&[XmlInput]> {
        self.xml_inputs.get(name).map(Vec::as_slice)
    }

    pub fn type_visible(&self, name: &str, role: &str) -> bool {
        role == "admin"
            || self
                .permissions
                .get(name)
                .is_none_or(|roles| roles.contains_key(role))
    }

    pub fn permission(&self, name: &str, role: &str) -> Option<&RestPermission> {
        self.permissions.get(name).and_then(|roles| roles.get(role))
    }
}

pub(super) const FILTER_ARGUMENTS: [&str; 4] = ["where", "order_by", "limit", "offset"];

impl RestField {
    pub fn serves(&self, role: &str) -> bool {
        role == "admin" || self.roles.contains(role)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestMethod {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

#[derive(Debug, Clone)]
pub enum BodyTemplate {
    Literal(Json),
    Field(String),
    Session(String),
    Array(Vec<Self>),
    Object(BTreeMap<String, Self>),
}

#[derive(Debug, Clone)]
pub struct Template(pub Vec<TemplatePart>);

#[derive(Debug, Clone)]
pub enum TemplatePart {
    Literal(String),
    Field(String),
    Session(String),
}

impl Template {
    pub fn parse(mut text: &str) -> Result<Self, &'static str> {
        let mut parts = Vec::new();
        while let Some((literal, marker)) = text.split_once("{{") {
            if literal.contains(['{', '}']) {
                return Err("unexpected brace in template");
            }
            if !literal.is_empty() {
                parts.push(TemplatePart::Literal(literal.into()));
            }
            let (name, rest) = marker.split_once("}}").ok_or("unclosed template marker")?;
            let field = name.strip_prefix('$');
            let identifier = field.unwrap_or(name);
            if identifier.is_empty()
                || !identifier.bytes().enumerate().all(|(index, byte)| {
                    byte.is_ascii_alphabetic()
                        || byte == b'_'
                        || (index > 0
                            && (byte.is_ascii_digit() || (field.is_some() && byte == b'-')))
                })
            {
                return Err("invalid template marker name");
            }
            parts.push(if field.is_some() {
                TemplatePart::Session(identifier.into())
            } else {
                TemplatePart::Field(identifier.into())
            });
            text = rest;
        }
        if text.contains(['{', '}']) {
            return Err("unexpected brace in template");
        }
        if !text.is_empty() {
            parts.push(TemplatePart::Literal(text.into()));
        }
        Ok(Self(parts))
    }
}

fn path_template(path: &str) -> Result<Vec<Template>, &'static str> {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.starts_with('/') || path.contains("//") || path.contains("..") {
        return Err("@rest path must be relative to the source URL");
    }
    path.split('/')
        .enumerate()
        .map(|(index, segment)| {
            let template = Template::parse(segment)?;
            let mut literal_segment = String::new();
            for part in &template.0 {
                match part {
                    TemplatePart::Literal(literal) => {
                        if index == 0 && literal.contains(':') {
                            return Err("@rest path must be relative to the source URL");
                        }
                        let mut bytes = literal.bytes();
                        while let Some(byte) = bytes.next() {
                            if byte == b'%' {
                                let high = bytes.next().and_then(|b| (b as char).to_digit(16));
                                let low = bytes.next().and_then(|b| (b as char).to_digit(16));
                                let decoded =
                                    high.zip(low).map(|(high, low)| (16 * high + low) as u8);
                                match decoded {
                                    Some(b'/' | b'\\' | b'\r' | b'\n') | None => {
                                        return Err("invalid percent escape in @rest path");
                                    }
                                    Some(byte) => literal_segment.push(char::from(byte)),
                                }
                            } else if byte.is_ascii_alphanumeric()
                                || b"-._~!$&'()*+,;=:@".contains(&byte)
                            {
                                literal_segment.push(char::from(byte));
                            } else {
                                return Err("invalid character in @rest path");
                            }
                        }
                    }
                    _ => literal_segment.push('_'),
                }
            }
            if matches!(literal_segment.as_str(), "." | "..") {
                return Err("@rest path cannot traverse directories");
            }
            Ok(template)
        })
        .collect()
}

fn check_template_field(name: &str, names: &BTreeSet<&str>, pos: Pos) -> Result<(), Error> {
    if !names.contains(name) {
        return Err(error(pos, format!("unknown REST template field {name}")));
    }
    Ok(())
}

fn body_template(
    value: &ConstValue,
    names: &BTreeSet<&str>,
    pos: Pos,
) -> Result<BodyTemplate, Error> {
    match value {
        ConstValue::Object(values) => values
            .iter()
            .map(|(name, value)| Ok((name.to_string(), body_template(value, names, pos)?)))
            .collect::<Result<_, _>>()
            .map(BodyTemplate::Object),
        ConstValue::List(values) => values
            .iter()
            .map(|value| body_template(value, names, pos))
            .collect::<Result<_, _>>()
            .map(BodyTemplate::Array),
        ConstValue::String(text) => {
            if let Ok(Template(parts)) = Template::parse(text) {
                match parts.as_slice() {
                    [TemplatePart::Field(name)] => {
                        check_template_field(name, names, pos)?;
                        return Ok(BodyTemplate::Field(name.clone()));
                    }
                    [TemplatePart::Session(name)] => {
                        return Ok(BodyTemplate::Session(name.clone()));
                    }
                    _ => {}
                }
            }
            Ok(BodyTemplate::Literal(Json::String(text.clone())))
        }
        value => value
            .clone()
            .into_json()
            .map(BodyTemplate::Literal)
            .map_err(|e| error(pos, e.to_string())),
    }
}

pub(super) fn pagination(
    value: &Positioned<ConstValue>,
    soap: bool,
) -> Result<RestPagination, Error> {
    let value_pos = value.pos;
    let directive = if soap { "@soap" } else { "@rest" };
    let invalid = |message| error(value.pos, format!("{directive} {message}"));
    let ConstValue::Object(options) = &value.node else {
        return Err(invalid("paginate must be an object"));
    };
    let positive = |value: &ConstValue| match value {
        ConstValue::Number(number) => number
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .filter(|&number| number > 0),
        _ => None,
    };
    let parameter = if soap { "element" } else { "query" };
    let query = |value: Option<&ConstValue>| match value {
        Some(ConstValue::String(query))
            if !query.is_empty() && (!soap || soap::valid_xml_name(query)) =>
        {
            Ok(query.clone())
        }
        _ => Err(invalid("pagination requires a valid parameter name")),
    };
    let max_pages = options
        .get("max_pages")
        .map(|value| {
            positive(value)
                .filter(|&value| value <= 1000)
                .ok_or_else(|| invalid("max_pages must be an integer from 1 through 1000"))
        })
        .transpose()?
        .unwrap_or(10);
    let mut modes = options
        .iter()
        .filter(|(name, _)| name.as_str() != "max_pages");
    let mode = match (modes.next(), modes.next()) {
        (Some((name, value)), None) => match (name.as_str(), value) {
            ("link", ConstValue::Boolean(true)) if !soap => RestPaginationMode::Link,
            ("cursor", ConstValue::Object(cursor)) if cursor.len() == 2 => {
                let Some(ConstValue::List(next)) = cursor.get("next") else {
                    return Err(invalid("cursor next must be a list of strings"));
                };
                let next: Vec<String> = next
                    .iter()
                    .map(|key| match key {
                        ConstValue::String(key) => Ok(key.clone()),
                        _ => Err(invalid("cursor next must be a list of strings")),
                    })
                    .collect::<Result<_, _>>()?;
                if soap {
                    for name in &next {
                        soap::check_name(name, value_pos)?;
                    }
                }
                RestPaginationMode::Cursor {
                    next,
                    query: query(cursor.get(parameter))?,
                }
            }
            ("offset", ConstValue::Object(offset)) if offset.len() == 2 => {
                let size = offset
                    .get("size")
                    .and_then(positive)
                    .ok_or_else(|| invalid("offset size must be a positive integer"))?;
                RestPaginationMode::Offset {
                    query: query(offset.get(parameter))?,
                    size,
                }
            }
            _ => return Err(invalid("invalid @rest pagination mode")),
        },
        _ => {
            return Err(invalid("paginate requires exactly one pagination mode"));
        }
    };
    Ok(RestPagination { mode, max_pages })
}

pub(super) fn batch(d: &ConstDirective, parameter: &str) -> Result<Option<RestBatch>, Error> {
    let Some(value) = d.get_argument("batch") else {
        return Ok(None);
    };
    let invalid = |message| error(value.pos, format!("@{} batch {message}", d.name.node));
    let ConstValue::Object(batch) = &value.node else {
        return Err(invalid("must be an object"));
    };
    if batch.len() != 3 {
        return Err(invalid("requires exactly three arguments"));
    }
    let name = |key: &str| match batch.get(key) {
        Some(ConstValue::String(name)) if !name.is_empty() => Ok(name.clone()),
        _ => Err(error(
            value.pos,
            format!("@{} batch requires a nonempty string {key}", d.name.node),
        )),
    };
    let max_size = match batch.get("max_size") {
        Some(ConstValue::Number(size)) => size.as_u64().and_then(|size| usize::try_from(size).ok()),
        _ => None,
    }
    .filter(|&size| size > 0)
    .ok_or_else(|| invalid("max_size must be a positive integer"))?;
    Ok(Some(RestBatch {
        query: name(parameter)?,
        key: name("key")?,
        max_size,
    }))
}

pub(super) fn filter(
    d: &ConstDirective,
    field: &FieldDefinition,
    table: bool,
) -> Result<bool, Error> {
    let invalid = |message| error(d.name.pos, format!("@{} {message}", d.name.node));
    match d.get_argument("filter").map(|value| &value.node) {
        None | Some(ConstValue::Boolean(false)) => Ok(false),
        Some(ConstValue::Boolean(true)) => {
            if table
                || !matches!(&field.ty.node.base, BaseType::List(inner) if matches!(inner.base, BaseType::Named(_)))
            {
                return Err(invalid(
                    "filter requires a list of response objects on a root or nested field",
                ));
            }
            if field
                .arguments
                .iter()
                .any(|arg| FILTER_ARGUMENTS.contains(&arg.node.name.node.as_str()))
            {
                return Err(invalid("filter argument collides with a declared argument"));
            }
            Ok(true)
        }
        _ => Err(invalid("filter must be a boolean")),
    }
}

pub(super) fn subscribe(d: &ConstDirective, query_root: bool) -> Result<bool, Error> {
    let invalid = |message| error(d.name.pos, format!("@{} {message}", d.name.node));
    match d.get_argument("subscribe").map(|value| &value.node) {
        None | Some(ConstValue::Boolean(false)) => Ok(false),
        Some(ConstValue::Boolean(true)) if query_root => Ok(true),
        Some(ConstValue::Boolean(true)) => Err(invalid("subscribe applies to query roots")),
        _ => Err(invalid("subscribe must be a boolean")),
    }
}

fn definition(
    d: &ConstDirective,
    field: &FieldDefinition,
    names: &BTreeSet<&str>,
    mutation: bool,
    table: bool,
    query_root: bool,
) -> Result<RestField, Error> {
    let invalid = |message| error(d.name.pos, message);
    let method = match d.get_argument("method").map(|value| &value.node) {
        None => "GET",
        Some(ConstValue::Enum(method)) => method.as_str(),
        _ => return Err(invalid("@rest method must be an enum value")),
    };
    let method = match (mutation, method) {
        (false, "GET") => RestMethod::Get,
        (true, "POST") => RestMethod::Post,
        (true, "PUT") => RestMethod::Put,
        (true, "PATCH") => RestMethod::Patch,
        (true, "DELETE") => RestMethod::Delete,
        (false, _) => return Err(invalid("@rest query fields use method GET")),
        (true, _) => {
            return Err(invalid(
                "@rest mutation fields use POST, PUT, PATCH or DELETE",
            ));
        }
    };
    let body = match d.get_argument("body") {
        None => None,
        Some(_) if !mutation => return Err(invalid("@rest body applies to mutation fields")),
        Some(value) => match body_template(&value.node, names, value.pos)? {
            BodyTemplate::Object(values) => Some(values),
            _ => return Err(error(value.pos, "@rest body must be an object")),
        },
    };
    let not_found_null = match d.get_argument("not_found") {
        None => false,
        Some(value) if value.node == ConstValue::Null && field.ty.node.nullable => true,
        _ => return Err(invalid("not_found: null requires a nullable field")),
    };
    let path = path_template(&string(d, "path")?).map_err(invalid)?;
    let query = match d.get_argument("query") {
        None => Vec::new(),
        Some(value) => match &value.node {
            ConstValue::Object(values) => values
                .iter()
                .map(|(name, value)| {
                    let ConstValue::String(template) = value else {
                        return Err(invalid("@rest query values must be template strings"));
                    };
                    let key = field
                        .arguments
                        .iter()
                        .find(|argument| argument.node.name.node == *name)
                        .and_then(|argument| column_key(&argument.node.directives))
                        .and_then(|value| match &value.node {
                            ConstValue::String(key) => Some(key.as_str()),
                            _ => None,
                        })
                        .unwrap_or(name.as_str());
                    Ok((key.to_owned(), Template::parse(template).map_err(invalid)?))
                })
                .collect::<Result<_, _>>()?,
            _ => return Err(invalid("@rest query must be an object")),
        },
    };
    let mut columns = BTreeSet::new();
    for template in path
        .iter()
        .chain(query.iter().map(|(_, template)| template))
    {
        for name in template_fields(template) {
            check_template_field(name, names, d.name.pos)?;
            columns.insert(name.to_owned());
        }
    }
    if table && let Some(column) = columns.iter().find(|name| name.len() > 54) {
        return Err(error(
            d.name.pos,
            format!("the required column name {column} is longer than 54 bytes"),
        ));
    }
    let batch = batch(d, "query")?;
    if let Some(batch) = &batch {
        if !table || columns.len() != 1 {
            return Err(invalid(
                "@rest batch requires a table field with one parent column",
            ));
        }
        if path
            .iter()
            .any(|template| template_fields(template).next().is_some())
            || query
                .iter()
                .filter(|(_, template)| template_fields(template).next().is_some())
                .map(|(name, _)| name.as_str())
                .ne([batch.query.as_str()])
        {
            return Err(invalid(
                "@rest batch requires one parent marker in its query parameter",
            ));
        }
    }
    let result = match d.get_argument("result").map(|value| &value.node) {
        None => Vec::new(),
        Some(ConstValue::List(values)) => values
            .iter()
            .map(|value| match value {
                ConstValue::String(value) => Ok(value.clone()),
                _ => Err(invalid("@rest result must be a list of strings")),
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(invalid("@rest result must be a list of strings")),
    };
    let filter = filter(d, field, table)?;
    let subscribe = subscribe(d, query_root)?;
    let paginate = d
        .get_argument("paginate")
        .map(|value| {
            if method != RestMethod::Get || !matches!(field.ty.node.base, BaseType::List(_)) {
                return Err(invalid("@rest paginate requires a GET list field"));
            }
            if batch.is_some() {
                return Err(invalid("@rest paginate and batch cannot share a field"));
            }
            pagination(value, false)
        })
        .transpose()?;
    Ok(RestField {
        source: string(d, "source")?,
        method,
        body,
        path,
        query,
        result,
        not_found_null,
        table_columns: table.then(|| columns.into_iter().collect()),
        batch,
        paginate,
        filter,
        subscribe,
        output: field.ty.node.clone(),
        aggregate: false,
        roles: if d.get_argument("roles").is_some() {
            strings(d, "roles")?.into_iter().collect()
        } else {
            BTreeSet::new()
        },
    })
}

fn template_fields(template: &Template) -> impl Iterator<Item = &str> {
    template.0.iter().filter_map(|part| match part {
        TemplatePart::Field(name) => Some(name.as_str()),
        _ => None,
    })
}

fn remote_relation(
    directive: &ConstDirective,
    output: &Type,
    parents: &BTreeSet<&str>,
) -> Result<RestRemoteRelation, Error> {
    let invalid = |message| error(directive.name.pos, message);
    let arguments = match directive.get_argument("arguments") {
        None => BTreeMap::new(),
        Some(value) => {
            let ConstValue::Object(values) = &value.node else {
                return Err(invalid("@remote_relation arguments must be an object"));
            };
            values
                .iter()
                .map(|(name, value)| {
                    let ConstValue::String(text) = value else {
                        return Err(invalid(
                            "@remote_relation arguments must be template strings",
                        ));
                    };
                    let template = Template::parse(text).map_err(invalid)?;
                    for part in &template.0 {
                        match part {
                            TemplatePart::Field(name) => {
                                check_template_field(name, parents, directive.name.pos)?;
                            }
                            TemplatePart::Session(_) => {
                                return Err(invalid(
                                    "@remote_relation templates use parent fields",
                                ));
                            }
                            TemplatePart::Literal(_) => {}
                        }
                    }
                    Ok((name.to_string(), template))
                })
                .collect::<Result<_, _>>()?
        }
    };
    Ok(RestRemoteRelation {
        schema: string(directive, "schema")?,
        field: string(directive, "field")?,
        arguments,
        output: output.clone(),
    })
}

fn fields(ty: &TypeDefinition) -> &[Positioned<FieldDefinition>] {
    match &ty.kind {
        TypeKind::Object(object) => &object.fields,
        _ => unreachable!(),
    }
}

pub(super) fn has_rest(field: &FieldDefinition) -> bool {
    field.directives.iter().any(|d| d.node.name.node == "rest")
}

pub(super) fn has_source(field: &FieldDefinition) -> bool {
    has_rest(field) || soap::has_soap(field)
}

fn response_objects<'a>(
    mut pending: Vec<&'a str>,
    objects: &'a BTreeMap<String, Positioned<TypeDefinition>>,
    reachable: &BTreeSet<&str>,
) -> BTreeSet<&'a str> {
    let mut result = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if reachable.contains(name) && result.insert(name) {
            pending.extend(
                fields(&objects[name].node)
                    .iter()
                    .filter(|field| {
                        !field.node.directives.iter().any(|directive| {
                            matches!(
                                directive.node.name.node.as_str(),
                                "rest"
                                    | "soap"
                                    | "relation"
                                    | "remote_relation"
                                    | "body"
                                    | "response_header"
                                    | "soap_header"
                            )
                        })
                    })
                    .map(|field| named(&field.node.ty.node)),
            );
        }
    }
    result
}

pub(super) fn load(
    query: &str,
    objects: &BTreeMap<String, Positioned<TypeDefinition>>,
    rows: &BTreeSet<String>,
    scalars: &BTreeSet<String>,
    inputs: &BTreeMap<String, Positioned<TypeDefinition>>,
) -> Result<RestCatalog, Error> {
    let mutation = objects.get("Mutation");
    if let Some(mutation) = mutation {
        directives(&mutation.node.directives, &[])?;
        for field in fields(&mutation.node) {
            if !has_source(&field.node) {
                return Err(error(
                    field.pos,
                    "declared mutation fields require @rest or @soap",
                ));
            }
        }
    }
    let tables: BTreeSet<_> = rows
        .iter()
        .filter(|&name| {
            objects[name]
                .node
                .directives
                .iter()
                .any(|d| d.node.name.node == "table")
        })
        .map(String::as_str)
        .collect();
    let mut pending: Vec<_> = fields(&objects[query].node)
        .iter()
        .chain(mutation.into_iter().flat_map(|ty| fields(&ty.node)))
        .chain(tables.iter().flat_map(|&name| fields(&objects[name].node)))
        .filter(|f| has_source(&f.node))
        .map(|f| named(&f.node.ty.node))
        .collect();
    let mut objects_reached = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if name != query
            && name != "Mutation"
            && !rows.contains(name)
            && let Some(object) = objects.get(name)
            && objects_reached.insert(name)
        {
            pending.extend(
                fields(&object.node)
                    .iter()
                    .filter(|f| {
                        !f.node
                            .directives
                            .iter()
                            .any(|d| d.node.name.node == "remote_relation")
                    })
                    .map(|f| named(&f.node.ty.node)),
            );
        }
    }
    let targets = |is_source: fn(&FieldDefinition) -> bool| {
        std::iter::once(query)
            .chain(mutation.map(|_| "Mutation"))
            .chain(objects_reached.iter().copied())
            .chain(tables.iter().copied())
            .flat_map(|owner| fields(&objects[owner].node))
            .filter(|f| is_source(&f.node))
            .map(|f| named(&f.node.ty.node))
            .collect()
    };
    let soap_objects = response_objects(targets(soap::has_soap), objects, &objects_reached);
    let mut rest_objects = None;
    let scalar_output = |name: &str| {
        scalars.contains(name)
            || inputs
                .get(name)
                .is_some_and(|t| matches!(t.node.kind, TypeKind::Enum(_)))
    };
    let input_type = |name: &str| scalars.contains(name) || inputs.contains_key(name);
    let soap_scalar = |name: &str| name != "JSON" && scalar_output(name);
    let mut catalog = RestCatalog::default();
    let mut soap_inputs = Vec::new();
    let mut rest_inputs = Vec::new();
    for owner in std::iter::once(query)
        .chain(mutation.map(|_| "Mutation"))
        .chain(objects_reached.iter().copied())
        .chain(tables.iter().copied())
    {
        let mutation = owner == "Mutation";
        let root = owner == query || mutation;
        let t = &objects[owner];
        let fields = fields(&t.node);
        let table = tables.contains(owner);
        if !root && !table {
            for directive in &t.node.directives {
                if directive.node.name.node == "xml" && soap_objects.contains(owner) {
                    directives(std::slice::from_ref(directive), &["xml"])?;
                    if catalog
                        .xml_types
                        .insert(owner.into(), soap::xml(&directive.node, None, false)?)
                        .is_some()
                    {
                        return Err(error(directive.pos, "repeated @xml directive"));
                    }
                } else {
                    directives(std::slice::from_ref(directive), &["permission"])?;
                    catalog.filter_types.insert(owner.into());
                }
            }
            if fields.is_empty() {
                return Err(error(t.pos, "object types require fields"));
            }
        }
        let mut keys = BTreeMap::new();
        let mut text = false;
        let mut seen = BTreeSet::new();
        let parent_names: BTreeSet<_> = fields
            .iter()
            .filter(|f| {
                !f.node.directives.iter().any(|d| {
                    matches!(
                        d.node.name.node.as_str(),
                        "rest"
                            | "soap"
                            | "relation"
                            | "remote_relation"
                            | "aggregate"
                            | "body"
                            | "response_header"
                            | "soap_header"
                    )
                }) && matches!(&f.node.ty.node.base, BaseType::Named(name) if scalar_output(name))
            })
            .map(|f| f.node.name.node.as_str())
            .collect();
        for f in fields
            .iter()
            .filter(|f| (!root && !table) || has_source(&f.node))
        {
            let name = f.node.name.node.as_str();
            if name.starts_with("__") || !seen.insert(name) {
                return Err(error(f.pos, "reserved or repeated field"));
            }
            let target = named(&f.node.ty.node);
            let d = directives(
                &f.node.directives,
                if root {
                    &["rest", "soap", "xml", "column"]
                } else if table {
                    &["rest", "soap", "column", "xml"]
                } else {
                    &[
                        "rest",
                        "soap",
                        "column",
                        "xml",
                        "relation",
                        "remote_relation",
                        "body",
                        "response_header",
                        "soap_header",
                    ]
                },
            )?;
            if let Some(directive) = d.get("xml") {
                if !d.contains_key("soap")
                    && (root || table || !soap_objects.contains(owner) || d.contains_key("rest"))
                {
                    return Err(error(f.pos, "@xml applies to SOAP output fields"));
                }
                let mapping = soap::xml(directive, Some(&f.node.ty.node), scalar_output(target))?;
                catalog
                    .xml_fields
                    .insert((owner.into(), name.into()), mapping);
            }
            if let Some(directive) = d.get("remote_relation") {
                if d.len() != 1
                    || !f.node.arguments.is_empty()
                    || matches!(&f.node.ty.node.base, BaseType::List(inner) if matches!(inner.base, BaseType::List(_)))
                {
                    return Err(error(
                        f.pos,
                        "@remote_relation requires a remote type or a list of that type and no field arguments",
                    ));
                }
                catalog.remote_relations.insert(
                    (owner.into(), name.into()),
                    remote_relation(directive, &f.node.ty.node, &parent_names)?,
                );
                continue;
            }
            if let Some(directive) = d.get("relation") {
                let list = matches!(f.node.ty.node.base, BaseType::List(_));
                if d.len() != 1
                    || !f.node.arguments.is_empty()
                    || !rows.contains(target)
                    || !objects[target]
                        .node
                        .directives
                        .iter()
                        .any(|d| d.node.name.node == "table")
                    || matches!(&f.node.ty.node.base, BaseType::List(inner) if matches!(inner.base, BaseType::List(_)))
                {
                    return Err(error(
                        f.pos,
                        "@relation requires a @table type or a list of that type",
                    ));
                }
                let (columns, references) = schema::relation_keys(directive)?;
                if columns
                    .iter()
                    .any(|column| !parent_names.contains(column.as_str()))
                {
                    return Err(error(
                        f.pos,
                        "REST relationship columns must be scalar fields",
                    ));
                }
                catalog.relations.insert(
                    (owner.into(), name.into()),
                    RestRelation {
                        target: target.into(),
                        columns,
                        references,
                        list,
                    },
                );
                continue;
            }
            if !scalar_output(target) && !objects_reached.contains(target) {
                return Err(error(f.pos, format!("invalid REST output type {target}")));
            }
            if let Some(directive) = d.get("soap_header") {
                if d.len() != 1
                    || !f.node.arguments.is_empty()
                    || !f.node.ty.node.nullable
                    || !matches!(&f.node.ty.node.base, BaseType::Named(name) if name == "String")
                {
                    return Err(error(
                        f.pos,
                        "@soap_header requires a nullable String field without arguments or other directives",
                    ));
                }
                if !soap_objects.contains(owner)
                    || rest_objects
                        .get_or_insert_with(|| {
                            response_objects(targets(has_rest), objects, &objects_reached)
                        })
                        .contains(owner)
                {
                    return Err(error(
                        f.pos,
                        "@soap_header requires an output type returned only by SOAP",
                    ));
                }
                let header_name = string(directive, "name")?;
                soap::check_name(&header_name, f.pos)?;
                let namespace = soap::optional_string(directive, "namespace")?.unwrap_or_default();
                catalog
                    .response_fields
                    .entry(owner.into())
                    .or_default()
                    .insert(
                        name.into(),
                        RestResponseField::SoapHeader {
                            name: header_name,
                            namespace,
                        },
                    );
            } else if let Some(directive) = d.get("body").or_else(|| d.get("response_header")) {
                if d.len() != 1 || !f.node.arguments.is_empty() {
                    return Err(error(
                        f.pos,
                        "@body and @response_header apply to individual REST response fields",
                    ));
                }
                let response = if d.contains_key("body") {
                    if soap_objects.contains(owner)
                        && !matches!(&f.node.ty.node.base, BaseType::Named(name) if name == "JSON")
                    {
                        return Err(error(f.pos, "SOAP @body requires a JSON field"));
                    }
                    RestResponseField::Body
                } else {
                    if directive.arguments.len() != 1
                        || !matches!(&f.node.ty.node.base, BaseType::Named(name) if matches!(name.as_str(), "String" | "Int" | "Float" | "Boolean"))
                    {
                        return Err(error(
                            f.pos,
                            "@response_header requires a name and a String, Int, Float or Boolean field",
                        ));
                    }
                    let name = string(directive, "name")?;
                    if name.is_empty()
                        || !name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
                        })
                    {
                        return Err(error(f.pos, "invalid @response_header name"));
                    }
                    RestResponseField::Header(name.to_ascii_lowercase())
                };
                catalog
                    .response_fields
                    .entry(owner.into())
                    .or_default()
                    .insert(name.into(), response);
            } else if let Some(directive) = d.get("soap") {
                let key = (owner.into(), name.into());
                let attribute = catalog.xml_field(&key).filter(|mapping| mapping.attribute);
                if d.contains_key("rest") || (d.contains_key("column") && attribute.is_none()) {
                    return Err(error(
                        f.pos,
                        "a SOAP operation can use @column to name a response attribute",
                    ));
                }
                let args =
                    validate_inputs(&f.node.arguments, &input_type, &["column", "xml"], false)?;
                let arguments = soap::input_members(
                    &f.node.arguments,
                    &soap_scalar,
                    directive.get_argument("body").is_none(),
                )?;
                soap_inputs.extend(arguments.iter().map(|arg| named(&arg.ty).to_owned()));
                let names = if root {
                    args
                } else {
                    args.union(&parent_names).copied().collect()
                };
                let (field, mut spec) = soap::definition(
                    directive,
                    &f.node,
                    &names,
                    arguments,
                    &soap_scalar,
                    soap::Placement {
                        table,
                        query: owner == query,
                        mutation,
                    },
                )?;
                if attribute.is_some() && (field.batch.is_some() || field.paginate.is_some()) {
                    return Err(error(
                        f.pos,
                        "SOAP attribute operations cannot use batch or paginate",
                    ));
                }
                if let Some(mapping) = attribute {
                    let name = d
                        .get("column")
                        .map_or_else(|| Ok(name.to_owned()), |d| string(d, "name"))?;
                    soap::check_name(&name, f.pos)?;
                    soap::check_attribute_name(&name, mapping, f.pos)?;
                    spec.response_attribute = Some(name);
                }
                catalog.soap_fields.insert(key, spec);
                register_field(
                    &mut catalog,
                    owner,
                    f,
                    fields,
                    &objects_reached,
                    field,
                    root,
                )?;
            } else if let Some(directive) = d.get("rest") {
                if d.contains_key("column") {
                    return Err(error(f.pos, "@rest and @column apply to different fields"));
                }
                let allowed: &[_] = if root { &["column"] } else { &[] };
                let args = validate_inputs(&f.node.arguments, &input_type, allowed, true)?;
                rest_inputs.extend(f.node.arguments.iter().map(|arg| named(&arg.node.ty.node)));
                let spec = definition(
                    directive,
                    &f.node,
                    if root { &args } else { &parent_names },
                    mutation,
                    table,
                    owner == query,
                )?;
                register_field(&mut catalog, owner, f, fields, &objects_reached, spec, root)?;
            } else {
                if !f.node.arguments.is_empty() {
                    return Err(error(f.pos, "only @rest fields take arguments"));
                }
                let key = match d.get("column").and_then(|d| d.get_argument("name")) {
                    Some(value) => match &value.node {
                        ConstValue::String(key) => key.clone(),
                        _ => return Err(error(value.pos, "@column name must be a string")),
                    },
                    None if d.contains_key("column") => {
                        return Err(error(f.pos, "@column requires a name"));
                    }
                    None => name.into(),
                };
                if soap_objects.contains(owner) {
                    soap::check_name(&key, f.pos)?;
                    if let Some(mapping) = catalog.xml_field(&(owner.into(), name.into())) {
                        soap::check_attribute_name(&key, mapping, f.pos)?;
                        if mapping.text && std::mem::replace(&mut text, true) {
                            return Err(error(
                                f.pos,
                                "a SOAP response object can have one XML text field",
                            ));
                        }
                    }
                }
                keys.insert(
                    name.into(),
                    RestColumn {
                        key,
                        ty: f.node.ty.node.clone(),
                    },
                );
            }
        }
        if !root && !table {
            catalog.objects.insert(owner.into(), keys);
        }
    }
    for (owner, ty) in objects {
        for field in fields(&ty.node) {
            if catalog
                .response_fields
                .get(named(&field.node.ty.node))
                .is_some_and(|fields| {
                    fields.values().any(|field| {
                        matches!(
                            field,
                            RestResponseField::Body | RestResponseField::Header(_)
                        )
                    })
                })
                && (!matches!(field.node.ty.node.base, BaseType::Named(_))
                    || !catalog
                        .fields
                        .contains_key(&(owner.clone(), field.node.name.node.to_string())))
            {
                return Err(error(
                    field.pos,
                    "types with @body or @response_header must be returned directly by @rest or @soap",
                ));
            }
        }
    }
    for (key, field) in &mut catalog.fields {
        if let Some(batch) = field.batch.as_mut()
            && catalog.soap_fields.contains_key(key)
        {
            let columns = catalog.objects.get(named(&field.output));
            let scalar = |column: &RestColumn| matches!(&column.ty.base, BaseType::Named(name) if soap_scalar(name));
            let key_field = columns.and_then(|columns| {
                if columns.get(&batch.key).is_some_and(scalar) {
                    return Some(batch.key.clone());
                }
                let mut names = columns
                    .iter()
                    .filter(|(_, column)| column.key == batch.key && scalar(column));
                let (name, _) = names.next()?;
                names.next().is_none().then(|| name.clone())
            });
            batch.key = key_field.ok_or_else(|| {
                error(
                    objects[&key.0].pos,
                    "@soap batch key must identify a scalar field of the response object",
                )
            })?;
        }
    }
    let mut reached_inputs = BTreeSet::new();
    while let Some(name) = soap_inputs.pop() {
        if !reached_inputs.insert(name.clone()) {
            continue;
        }
        let Some(t) = inputs.get(&name) else {
            continue;
        };
        if let TypeKind::InputObject(input) = &t.node.kind {
            validate_inputs(&input.fields, &input_type, &["column", "xml"], false)?;
            let members = soap::input_members(&input.fields, &soap_scalar, true)?;
            soap_inputs.extend(members.iter().map(|member| named(&member.ty).to_owned()));
            catalog.xml_inputs.insert(name, members);
        }
    }
    let mut rest_reached = BTreeSet::new();
    while let Some(name) = rest_inputs.pop() {
        if rest_reached.insert(name)
            && let Some(t) = inputs.get(name)
            && let TypeKind::InputObject(input) = &t.node.kind
        {
            rest_inputs.extend(
                input
                    .fields
                    .iter()
                    .map(|member| named(&member.node.ty.node)),
            );
        }
    }
    for t in inputs.values() {
        let name = t.node.name.node.as_str();
        if let Some(directive) = directives(&t.node.directives, &["xml"])?.get("xml") {
            catalog
                .xml_types
                .insert(name.into(), soap::xml(directive, None, false)?);
        }
        match &t.node.kind {
            TypeKind::Enum(values) => {
                let mut names = BTreeSet::new();
                for value in &values.values {
                    let name = value.node.value.node.as_str();
                    directives(&value.node.directives, &[])?;
                    if name.starts_with("__")
                        || matches!(name, "true" | "false" | "null")
                        || !names.insert(name)
                    {
                        return Err(error(value.pos, "reserved or repeated enum value"));
                    }
                }
                if names.is_empty() {
                    return Err(error(t.pos, "enum types require values"));
                }
                catalog.enums.insert(
                    t.node.name.node.to_string(),
                    names.into_iter().map(str::to_owned).collect(),
                );
            }
            TypeKind::InputObject(input) => {
                if input.fields.is_empty() {
                    return Err(error(t.pos, "input types require fields"));
                }
                if !reached_inputs.contains(name) {
                    validate_inputs(&input.fields, &input_type, &["column"], true)?;
                } else if rest_reached.contains(name) {
                    validate_inputs(&input.fields, &input_type, &["column", "xml"], true)?;
                }
            }
            _ => unreachable!(),
        }
    }
    let mut pending: Vec<_> = catalog.filter_types.iter().cloned().collect();
    while let Some(name) = pending.pop() {
        for column in catalog.objects[&name].values() {
            let BaseType::Named(ty) = &column.ty.base else {
                continue;
            };
            if catalog.objects.contains_key(ty.as_str())
                && catalog.filter_types.insert(ty.to_string())
            {
                pending.push(ty.to_string());
            }
        }
    }
    Ok(catalog)
}

fn register_field(
    catalog: &mut RestCatalog,
    owner: &str,
    field: &Positioned<FieldDefinition>,
    declared: &[Positioned<FieldDefinition>],
    objects_reached: &BTreeSet<&str>,
    spec: RestField,
    root: bool,
) -> Result<(), Error> {
    let name = field.node.name.node.as_str();
    let target = named(&spec.output);
    let key = (owner.to_owned(), name.to_owned());
    if spec.filter {
        if !objects_reached.contains(target) {
            return Err(error(
                field.pos,
                "filter requires a list of response objects",
            ));
        }
        catalog.filter_types.insert(target.into());
        if root {
            let aggregate_name = format!("{name}_aggregate");
            if declared
                .iter()
                .any(|field| field.node.name.node == aggregate_name.as_str())
            {
                return Err(error(
                    field.pos,
                    "generated aggregate root collides with a declared field",
                ));
            }
            catalog.aggregate_types.insert(target.into());
            let aggregate_key = (owner.into(), aggregate_name);
            if let Some(soap) = catalog.soap_fields.get(&key) {
                let soap = soap.clone();
                let mapping = catalog.xml_fields.get(&key).cloned();
                catalog.soap_fields.insert(aggregate_key.clone(), soap);
                if let Some(mapping) = mapping {
                    catalog.xml_fields.insert(aggregate_key.clone(), mapping);
                }
            }
            catalog.fields.insert(
                aggregate_key,
                RestField {
                    aggregate: true,
                    subscribe: false,
                    ..spec.clone()
                },
            );
        }
    }
    catalog.fields.insert(key, spec);
    Ok(())
}

pub(super) fn definitions(
    catalog: &RestCatalog,
    defs: &mut BTreeMap<String, String>,
    table_scalars: &BTreeSet<String>,
    objects: &BTreeMap<String, Positioned<TypeDefinition>>,
) -> Result<(), Error> {
    let mut comparisons = BTreeSet::new();
    for name in &catalog.filter_types {
        let pos = objects[name].pos;
        let mut boolean = schema::boolean_input(name);
        let mut order = format!("input {name}_order_by {{\n");
        let mut columns = Vec::new();
        for (field, column) in &catalog.objects[name] {
            let BaseType::Named(ty) = &column.ty.base else {
                continue;
            };
            if ty == "JSON" {
                continue;
            }
            if ["_and", "_or", "_not"].contains(&field.as_str()) {
                return Err(error(pos, format!("reserved filter field {name}.{field}")));
            }
            if catalog.objects.contains_key(ty.as_str()) {
                boolean.push_str(&format!("  {field}: {ty}_bool_exp\n"));
            } else {
                boolean.push_str(&format!("  {field}: {ty}_comparison_exp\n"));
                order.push_str(&format!("  {field}: order_by\n"));
                columns.push((field.clone(), ty.to_string()));
                if !table_scalars.contains(ty.as_str()) && comparisons.insert(ty.clone()) {
                    schema::comparison_definition(defs, ty, pos)?;
                }
            }
        }
        boolean.push_str("}\n");
        schema::insert(defs, format!("{name}_bool_exp"), boolean, pos)?;
        if catalog
            .fields
            .values()
            .any(|f| f.filter && named(&f.output) == name)
        {
            order.push_str("}\n");
            schema::insert(defs, format!("{name}_order_by"), order, pos)?;
        }
        if catalog.aggregate_types.contains(name) {
            schema::aggregate_definitions(defs, name, &columns, pos)?;
        }
    }
    Ok(())
}

pub(super) fn permissions(
    catalog: &mut RestCatalog,
    document: &mut DocumentSchema,
    objects: &BTreeMap<String, Positioned<TypeDefinition>>,
) -> Result<(), Error> {
    for name in catalog.objects.keys() {
        for directive in &objects[name].node.directives {
            let d = &directive.node;
            if d.name.node == "xml" {
                continue;
            }
            let role = string(d, "role")?;
            if role == "admin" || catalog.permission(name, &role).is_some() {
                return Err(error(
                    directive.pos,
                    "permission roles must be distinct and cannot be admin",
                ));
            }
            if d.get_argument("allow_aggregations").is_some() {
                return Err(error(
                    directive.pos,
                    "REST permissions use where, columns and limit",
                ));
            }
            let columns = strings(d, "columns")?;
            let declared = fields(&objects[name].node);
            let unique: BTreeSet<_> = columns.iter().cloned().collect();
            if unique.len() != columns.len()
                || columns
                    .iter()
                    .any(|f| !declared.iter().any(|d| d.node.name.node == f.as_str()))
            {
                return Err(error(
                    directive.pos,
                    "permission columns must be distinct REST field names",
                ));
            }
            let value = match (d.get_argument("where"), d.get_argument("filter")) {
                (Some(value), None) | (None, Some(value)) => value,
                (Some(_), Some(_)) => {
                    return Err(error(
                        directive.pos,
                        "@permission takes where or its alias filter, not both",
                    ));
                }
                (None, None) => return Err(error(directive.pos, "@permission requires where")),
            };
            let (filter, types) =
                query::permission_filter(document, name, &value.node, value.pos, true)?;
            document
                .session_types
                .extend(types.into_iter().map(|(name, ty)| (role.clone(), name, ty)));
            catalog.permissions.entry(name.clone()).or_default().insert(
                role,
                RestPermission {
                    columns: unique,
                    filter,
                    limit: schema::permission_limit(d)?,
                },
            );
        }
    }
    for (owner, columns) in &catalog.objects {
        if catalog.permissions.contains_key(owner) {
            continue;
        }
        for (field, column) in columns {
            let target = named(&column.ty);
            if catalog.permissions.contains_key(target) {
                return Err(error(
                    objects[owner].pos,
                    format!(
                        "{owner}.{field} embeds {target}, whose @permission applies only where @rest or @soap returns it; declare @permission on {owner}"
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn restrict(document: &mut DocumentSchema, catalog: &RestCatalog, role: &str) {
    let denied: BTreeSet<_> = catalog
        .objects
        .keys()
        .filter(|name| !catalog.type_visible(name, role))
        .cloned()
        .collect();
    for name in catalog.objects.keys() {
        if denied.contains(name) {
            document.types.remove(name);
        } else if let Some(permission) = catalog.permission(name, role)
            && let Some(TypeKind::Object(object)) = document.types.get_mut(name)
        {
            object
                .fields
                .retain(|field| permission.columns.contains(field.node.name.node.as_str()));
        }
        for suffix in [
            "_bool_exp",
            "_order_by",
            "_sum_fields",
            "_avg_fields",
            "_min_fields",
            "_max_fields",
        ] {
            if !catalog.filter_types.contains(name) {
                break;
            }
            let type_name = format!("{name}{suffix}");
            let fields = document.types.get_mut(&type_name);
            let visible = |field: &str| {
                catalog
                    .permission(name, role)
                    .is_none_or(|permission| permission.columns.contains(field))
            };
            match fields {
                Some(TypeKind::InputObject(input)) => input.fields.retain(|field| {
                    let field = field.node.name.node.as_str();
                    (suffix == "_bool_exp" && ["_and", "_or", "_not"].contains(&field))
                        || (!denied.contains(name)
                            && visible(field)
                            && catalog.objects[name]
                                .get(field)
                                .is_none_or(|column| !denied.contains(named(&column.ty))))
                }),
                Some(TypeKind::Object(object)) => {
                    object
                        .fields
                        .retain(|field| visible(field.node.name.node.as_str()));
                    if object.fields.is_empty() {
                        document.types.remove(&type_name);
                    }
                }
                _ => {}
            }
        }
    }
}

pub(super) fn uses_date_time(
    query: &str,
    objects: &BTreeMap<String, Positioned<TypeDefinition>>,
    inputs: &BTreeMap<String, Positioned<TypeDefinition>>,
    catalog: &RestCatalog,
) -> bool {
    let date_time_arg =
        |arg: &Positioned<InputValueDefinition>| named(&arg.node.ty.node) == "DateTime";
    let output = |field: &Positioned<FieldDefinition>| {
        named(&field.node.ty.node) == "DateTime" || field.node.arguments.iter().any(date_time_arg)
    };
    fields(&objects[query].node)
        .iter()
        .chain(
            objects
                .get("Mutation")
                .into_iter()
                .flat_map(|ty| fields(&ty.node)),
        )
        .chain(
            catalog
                .fields
                .iter()
                .filter(|(_, field)| field.table_columns.is_some())
                .flat_map(|((owner, name), _)| {
                    fields(&objects[owner].node)
                        .iter()
                        .filter(move |field| field.node.name.node == name.as_str())
                }),
        )
        .filter(|field| has_source(&field.node))
        .any(output)
        || catalog.objects.keys().any(|name| {
            fields(&objects[name].node).iter().any(|field| {
                !catalog
                    .remote_relations
                    .contains_key(&(name.clone(), field.node.name.node.to_string()))
                    && output(field)
            })
        })
        || inputs.values().any(|ty| match &ty.node.kind {
            TypeKind::InputObject(input) => input.fields.iter().any(date_time_arg),
            _ => false,
        })
}

pub(super) fn reject_operation(
    catalog: &RestCatalog,
    query: &str,
    document: &ExecutableDocument,
    operation: &OperationDefinition,
) -> Result<(), Error> {
    if catalog.fields.is_empty() {
        return Ok(());
    }
    let root = if operation.ty == OperationType::Mutation {
        "Mutation"
    } else {
        query
    };
    let owner = if operation.ty == OperationType::Subscription {
        "Subscription"
    } else {
        root
    };
    let mut fragments = BTreeSet::new();
    let mut pending = vec![&operation.selection_set.node];
    while let Some(set) = pending.pop() {
        for item in &set.items {
            match &item.node {
                async_graphql_parser::types::Selection::Field(field) => {
                    let name = field.node.name.node.as_str();
                    let key = (root.into(), name.into());
                    if catalog.soap_field(&key).is_some() {
                        return Err(Error::SoapField { field: name.into() });
                    }
                    if catalog.fields.contains_key(&key) {
                        return Err(Error::RestField { field: name.into() });
                    }
                }
                async_graphql_parser::types::Selection::InlineFragment(fragment) => {
                    if fragment
                        .node
                        .type_condition
                        .as_ref()
                        .is_none_or(|ty| ty.node.on.node == owner)
                    {
                        pending.push(&fragment.node.selection_set.node);
                    }
                }
                async_graphql_parser::types::Selection::FragmentSpread(spread) => {
                    let name = &spread.node.fragment_name.node;
                    if fragments.insert(name)
                        && let Some(fragment) = document.fragments.get(name)
                        && fragment.node.type_condition.node.on.node == owner
                    {
                        pending.push(&fragment.node.selection_set.node);
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn column_key(values: &[Positioned<ConstDirective>]) -> Option<&Positioned<ConstValue>> {
    values
        .iter()
        .find(|directive| directive.node.name.node == "column")
        .and_then(|directive| directive.node.get_argument("name"))
}

fn validate_inputs<'a>(
    fields: &'a [Positioned<InputValueDefinition>],
    input_type: &impl Fn(&str) -> bool,
    allowed: &[&str],
    unique_keys: bool,
) -> Result<BTreeSet<&'a str>, Error> {
    let mut names = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for field in fields {
        let name = field.node.name.node.as_str();
        let directives = directives(&field.node.directives, allowed)?;
        if name.starts_with("__") || !names.insert(name) || !input_type(named(&field.node.ty.node))
        {
            return Err(error(
                field.pos,
                "reserved or repeated name or invalid input type",
            ));
        }
        let key = match column_key(&field.node.directives) {
            Some(value) => match &value.node {
                ConstValue::String(key) => key.as_str(),
                _ => return Err(error(value.pos, "@column name must be a string")),
            },
            None if directives.contains_key("column") => {
                return Err(error(field.pos, "@column requires a name"));
            }
            None => name,
        };
        if unique_keys && !keys.insert(key) {
            return Err(error(field.pos, "repeated REST input key"));
        }
    }
    Ok(names)
}
