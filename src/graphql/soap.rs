use super::rest::{
    self, RestField, RestMethod, RestPaginationMode, Template, TemplatePart, column_key,
};
use super::schema::{directives, string, strings};
use super::*;
use async_graphql_parser::Positioned;
use async_graphql_value::ConstValue;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct SoapField {
    pub rpc: bool,
    pub encoded: bool,
    pub operation: String,
    pub namespace: String,
    pub action: String,
    pub body: Option<Vec<(String, Template)>>,
    pub body_types: BTreeMap<String, &'static str>,
    pub arguments: Vec<XmlInput>,
    pub qualified: bool,
    pub request_bare: bool,
    pub response: String,
    pub response_namespace: Option<String>,
    pub response_bare: bool,
    pub response_empty: bool,
    pub response_attribute: Option<String>,
    pub result: Vec<String>,
    pub null_when: Option<SoapNullWhen>,
    pub null_fault: Vec<String>,
    pub batch_column: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SoapNullWhen {
    pub path: Vec<String>,
    pub equals: String,
}

#[derive(Debug, Clone, Default)]
pub struct XmlMapping {
    pub namespace: Option<String>,
    pub attribute: bool,
    pub text: bool,
    pub any: bool,
    pub item: Option<String>,
    pub item_namespace: Option<String>,
    pub item_nillable: Option<bool>,
    pub nillable: bool,
    pub xsi_type: Option<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct XmlInput {
    pub name: String,
    pub key: String,
    pub ty: Type,
    pub mapping: XmlMapping,
}

pub(super) fn optional_string(d: &ConstDirective, key: &str) -> Result<Option<String>, Error> {
    match d.get_argument(key) {
        None => Ok(None),
        Some(value) => match &value.node {
            ConstValue::String(text) => Ok(Some(text.clone())),
            _ => Err(error(value.pos, format!("{key} must be a string"))),
        },
    }
}

fn path(d: &ConstDirective, key: &str) -> Result<Vec<String>, Error> {
    if d.get_argument(key).is_some() {
        strings(d, key)
    } else {
        Ok(Vec::new())
    }
}

fn optional_flag(d: &ConstDirective, key: &str) -> Result<Option<bool>, Error> {
    match d.get_argument(key) {
        None => Ok(None),
        Some(value) => match value.node {
            ConstValue::Boolean(flag) => Ok(Some(flag)),
            _ => Err(error(
                value.pos,
                format!("@{} {key} must be a Boolean", d.name.node),
            )),
        },
    }
}

pub(super) fn xml(
    d: &ConstDirective,
    ty: Option<&Type>,
    scalar: bool,
) -> Result<XmlMapping, Error> {
    let item = optional_string(d, "item")?;
    if let Some(name) = &item {
        check_name(name, d.name.pos)?;
        if ty.is_some_and(|ty| !matches!(ty.base, BaseType::List(_))) {
            return Err(error(d.name.pos, "@xml item requires a list"));
        }
    }
    let namespace = optional_string(d, "namespace")?;
    let item_namespace = optional_string(d, "item_namespace")?;
    let item_nillable = optional_flag(d, "item_nillable")?;
    if (item_namespace.is_some() || item_nillable.is_some()) && item.is_none() {
        return Err(error(
            d.name.pos,
            "@xml item_namespace and item_nillable require item",
        ));
    }
    let attribute = optional_flag(d, "attribute")?.unwrap_or_default();
    let text = optional_flag(d, "text")?.unwrap_or_default();
    let any = optional_flag(d, "any")?.unwrap_or_default();
    let nillable = optional_flag(d, "nillable")?.unwrap_or_default();
    let xsi_type = optional_string(d, "type")?
        .map(|value| {
            let Some((uri, name)) = value.strip_prefix('{').and_then(|s| s.split_once('}')) else {
                return Err(error(d.name.pos, "@xml type requires {namespace}name"));
            };
            check_name(name, d.name.pos)?;
            check_namespace(uri, d.name.pos)?;
            Ok((uri.to_owned(), name.to_owned()))
        })
        .transpose()?;
    for uri in namespace.iter().chain(&item_namespace) {
        check_namespace(uri, d.name.pos)?;
    }
    if any
        && (attribute
            || text
            || namespace.is_some()
            || nillable
            || xsi_type.is_some()
            || item.is_some()
            || !ty.is_some_and(|ty| matches!(&ty.base, BaseType::Named(name) if name == "JSON")))
    {
        return Err(error(d.name.pos, "@xml any requires a JSON field"));
    }
    if attribute || text {
        if !scalar || !ty.is_some_and(|ty| matches!(ty.base, BaseType::Named(_))) {
            return Err(error(
                d.name.pos,
                "@xml attribute and text require a scalar field",
            ));
        }
        if item.is_some()
            || nillable
            || xsi_type.is_some()
            || (text && (attribute || namespace.is_some()))
        {
            return Err(error(d.name.pos, "contradictory @xml arguments"));
        }
    }
    Ok(XmlMapping {
        namespace,
        attribute,
        text,
        any,
        item,
        item_namespace,
        item_nillable,
        nillable,
        xsi_type,
    })
}

pub(super) fn check_attribute_name(key: &str, mapping: &XmlMapping, pos: Pos) -> Result<(), Error> {
    if mapping.attribute && key == "xmlns" && mapping.namespace.as_deref().unwrap_or("").is_empty()
    {
        return Err(error(
            pos,
            "xmlns is reserved for XML namespace declarations",
        ));
    }
    Ok(())
}

fn check_namespace(uri: &str, pos: Pos) -> Result<(), Error> {
    if uri == "http://www.w3.org/2000/xmlns/" {
        return Err(error(pos, "the XML namespace declaration URI is reserved"));
    }
    Ok(())
}

pub(super) fn input_members(
    fields: &[Positioned<InputValueDefinition>],
    scalar: &impl Fn(&str) -> bool,
    check_content: bool,
) -> Result<Vec<XmlInput>, Error> {
    let mut attributes = BTreeSet::new();
    let mut text = false;
    let mut elements = false;
    let mut members = Vec::new();
    for field in fields {
        let arg = &field.node;
        let name = arg.name.node.as_str();
        let key = column_key(&arg.directives)
            .and_then(|value| match &value.node {
                ConstValue::String(key) => Some(key.as_str()),
                _ => None,
            })
            .unwrap_or(name);
        check_name(key, field.pos)?;
        let mapping = directives(&arg.directives, &["column", "xml"])?
            .get("xml")
            .map(|d| xml(d, Some(&arg.ty.node), scalar(named(&arg.ty.node))))
            .transpose()?
            .unwrap_or_default();
        check_attribute_name(key, &mapping, field.pos)?;
        if mapping.attribute {
            if !attributes.insert((
                key.to_owned(),
                mapping.namespace.clone().unwrap_or_default(),
            )) {
                return Err(error(field.pos, "repeated XML attribute"));
            }
        } else if mapping.text {
            if check_content && (text || elements) {
                return Err(error(
                    field.pos,
                    "@xml text requires a single text field and attributes",
                ));
            }
            text = true;
        } else {
            if check_content && text {
                return Err(error(
                    field.pos,
                    "@xml text requires a single text field and attributes",
                ));
            }
            elements = true;
        }
        members.push(XmlInput {
            name: name.into(),
            key: key.into(),
            ty: arg.ty.node.clone(),
            mapping,
        });
    }
    Ok(members)
}

pub(super) fn has_soap(field: &FieldDefinition) -> bool {
    field.directives.iter().any(|d| d.node.name.node == "soap")
}

pub(super) struct Placement {
    pub table: bool,
    pub query: bool,
    pub mutation: bool,
}

pub(super) fn definition(
    d: &ConstDirective,
    field: &FieldDefinition,
    names: &BTreeSet<&str>,
    arguments: Vec<XmlInput>,
    scalar: &impl Fn(&str) -> bool,
    placement: Placement,
) -> Result<(RestField, SoapField), Error> {
    let invalid = |message| error(d.name.pos, message);
    let operation = string(d, "operation")?;
    let namespace =
        optional_string(d, "namespace")?.ok_or_else(|| invalid("@soap requires a namespace"))?;
    check_namespace(&namespace, d.name.pos)?;
    if namespace == "http://www.w3.org/XML/1998/namespace" {
        return Err(invalid(
            "@soap namespace cannot be the reserved XML namespace",
        ));
    }
    let response =
        optional_string(d, "response")?.unwrap_or_else(|| format!("{operation}Response"));
    let response_namespace = optional_string(d, "response_namespace")?;
    if let Some(uri) = &response_namespace {
        check_namespace(uri, d.name.pos)?;
    }
    let result = path(d, "result")?;
    let request_bare = optional_flag(d, "request_bare")?.unwrap_or_default();
    if request_bare
        && arguments
            .iter()
            .any(|arg| arg.mapping.attribute || arg.mapping.text)
    {
        return Err(invalid("@soap request_bare requires element arguments"));
    }
    let response_bare = optional_flag(d, "response_bare")?.unwrap_or_default();
    let encoded = optional_flag(d, "encoded")?.unwrap_or_default();
    let rpc = match d.get_argument("style").map(|value| &value.node) {
        None => encoded,
        Some(ConstValue::Enum(style)) if style == "RPC" => true,
        Some(ConstValue::Enum(style)) if style == "DOCUMENT" => false,
        _ => return Err(invalid("@soap style must be DOCUMENT or RPC")),
    };
    if encoded && !rpc {
        return Err(invalid("@soap encoded requires RPC style"));
    }
    if rpc && (request_bare || response_bare) {
        return Err(invalid("@soap RPC requires request and response wrappers"));
    }
    if rpc
        && arguments
            .iter()
            .any(|arg| arg.mapping.attribute || arg.mapping.text || arg.mapping.any)
    {
        return Err(invalid("@soap RPC requires element arguments"));
    }
    let response_empty = optional_flag(d, "response_empty")?.unwrap_or_default();
    if response_empty && !field.ty.node.nullable {
        return Err(invalid("@soap response_empty requires a nullable field"));
    }
    for name in [&operation, &response].into_iter().chain(&result) {
        check_name(name, d.name.pos)?;
    }
    let qualified = match d.get_argument("elements").map(|value| &value.node) {
        None => true,
        Some(ConstValue::Enum(form)) if form == "QUALIFIED" => true,
        Some(ConstValue::Enum(form)) if form == "UNQUALIFIED" => false,
        _ => return Err(invalid("@soap elements must be QUALIFIED or UNQUALIFIED")),
    };
    let filter = rest::filter(d, field, placement.table)?;
    let subscribe = rest::subscribe(d, placement.query)?;
    let batch = rest::batch(d, "element")?;
    let paginate = d
        .get_argument("paginate")
        .map(|value| {
            if placement.mutation || !matches!(field.ty.node.base, BaseType::List(_)) {
                return Err(invalid("@soap paginate requires a query list field"));
            }
            if batch.is_some() || response_empty {
                return Err(invalid(
                    "@soap paginate requires a response list and cannot share a field with batch",
                ));
            }
            rest::pagination(value, true)
        })
        .transpose()?;
    let page_element = paginate.as_ref().map(|pagination| match &pagination.mode {
        RestPaginationMode::Cursor { query, .. } | RestPaginationMode::Offset { query, .. } => {
            query.as_str()
        }
        RestPaginationMode::Link => unreachable!(),
    });
    if d.get_argument("body").is_none()
        && let Some(element) = page_element
        && let Some(arg) = arguments.iter().find(|arg| arg.key == element)
        && (arg.mapping.attribute
            || arg.mapping.text
            || arg.mapping.any
            || !matches!(arg.ty.base, BaseType::Named(_))
            || !scalar(named(&arg.ty)))
    {
        return Err(invalid(
            "@soap pagination element must be a scalar request element",
        ));
    }
    let mut body_types = BTreeMap::new();
    let body: Option<Vec<(String, Template)>> = match d.get_argument("body") {
        Some(value) => {
            let ConstValue::Object(values) = &value.node else {
                return Err(invalid("@soap body must be an object"));
            };
            Some(
                values
                    .iter()
                    .filter(|(name, value)| {
                        **value != ConstValue::Null || page_element == Some(name.as_str())
                    })
                    .map(|(key, value)| {
                        let template = match value {
                            ConstValue::Null => Template(Vec::new()),
                            ConstValue::String(text) if text.contains("{{") => {
                                Template::parse(text).map_err(invalid)?
                            }
                            ConstValue::String(text) => {
                                Template(vec![TemplatePart::Literal(text.clone())])
                            }
                            ConstValue::Boolean(value) => {
                                body_types.insert(key.to_string(), "boolean");
                                Template(vec![TemplatePart::Literal(value.to_string())])
                            }
                            ConstValue::Number(value) => {
                                let ty = if value.as_i64().is_some_and(|n| i32::try_from(n).is_ok())
                                {
                                    "int"
                                } else if value.is_i64() || value.is_u64() {
                                    "integer"
                                } else {
                                    "double"
                                };
                                body_types.insert(key.to_string(), ty);
                                Template(vec![TemplatePart::Literal(value.to_string())])
                            }
                            _ => return Err(invalid("@soap body elements require scalar values")),
                        };
                        check_name(key, d.name.pos)?;
                        for part in &template.0 {
                            let TemplatePart::Field(name) = part else {
                                continue;
                            };
                            if !names.contains(name.as_str()) {
                                return Err(error(
                                    d.name.pos,
                                    format!("unknown SOAP template field {name}"),
                                ));
                            }
                            if let Some(arg) = arguments.iter().find(|arg| &arg.name == name) {
                                if arg.mapping.attribute || arg.mapping.text {
                                    return Err(invalid(
                                        "@soap body templates require element arguments",
                                    ));
                                }
                                if template.0.len() != 1
                                    && (!matches!(arg.ty.base, BaseType::Named(_))
                                        || !scalar(named(&arg.ty)))
                                {
                                    return Err(invalid(
                                        "@soap template interpolation requires a scalar argument",
                                    ));
                                }
                            }
                        }
                        Ok((key.to_string(), template))
                    })
                    .collect::<Result<_, _>>()?,
            )
        }
        None => None,
    };
    if placement.table && !arguments.is_empty() {
        return Err(invalid("@soap table fields cannot declare arguments"));
    }
    let columns: BTreeSet<_> = body
        .iter()
        .flatten()
        .flat_map(|(_, template)| {
            template.0.iter().filter_map(|part| match part {
                TemplatePart::Field(name) if !arguments.iter().any(|arg| arg.name == *name) => {
                    Some(name.clone())
                }
                _ => None,
            })
        })
        .collect();
    if placement.table
        && let Some(column) = columns.iter().find(|name| name.len() > 54)
    {
        return Err(error(
            d.name.pos,
            format!("the required column name {column} is longer than 54 bytes"),
        ));
    }
    if let Some(batch) = &batch {
        check_name(&batch.query, d.name.pos)?;
        if placement.query
            || placement.mutation
            || !arguments.is_empty()
            || !matches!(field.ty.node.base, BaseType::Named(_))
            || response_empty
        {
            return Err(invalid(
                "@soap batch requires a nested or table object field without arguments",
            ));
        }
        let parent_elements = body.iter().flatten().filter(|(_, template)| {
            template
                .0
                .iter()
                .any(|part| matches!(part, TemplatePart::Field(_)))
        });
        if !matches!(parent_elements.collect::<Vec<_>>().as_slice(), [(name, template)]
            if name == &batch.query && matches!(template.0.as_slice(), [TemplatePart::Field(_)]))
        {
            return Err(invalid(
                "@soap batch requires one parent marker as the entire batch element",
            ));
        }
    }
    let batch_column = batch.as_ref().and_then(|_| columns.first().cloned());
    let null_when = d
        .get_argument("null_when")
        .map(|value| {
            let ConstValue::Object(rule) = &value.node else {
                return Err(invalid("@soap null_when must be an object"));
            };
            let (Some(ConstValue::List(path)), Some(ConstValue::String(equals))) =
                (rule.get("path"), rule.get("equals"))
            else {
                return Err(invalid("@soap null_when requires path and equals"));
            };
            if rule.len() != 2 {
                return Err(invalid("unknown @soap null_when argument"));
            }
            let path = path
                .iter()
                .map(|part| {
                    let ConstValue::String(name) = part else {
                        return Err(invalid("@soap null_when path must contain strings"));
                    };
                    check_name(name, value.pos)?;
                    Ok(name.clone())
                })
                .collect::<Result<_, _>>()?;
            Ok(SoapNullWhen {
                path,
                equals: equals.clone(),
            })
        })
        .transpose()?;
    let null_fault = path(d, "null_fault")?;
    if !field.ty.node.nullable && (null_when.is_some() || d.get_argument("null_fault").is_some()) {
        return Err(invalid(
            "@soap null_when and null_fault require a nullable field",
        ));
    }
    Ok((
        RestField {
            source: string(d, "source")?,
            method: RestMethod::Post,
            body: None,
            path: Vec::new(),
            query: Vec::new(),
            result: Vec::new(),
            not_found_null: false,
            roles: path(d, "roles")?.into_iter().collect(),
            table_columns: placement.table.then(|| columns.into_iter().collect()),
            batch,
            paginate,
            filter,
            subscribe,
            output: field.ty.node.clone(),
            aggregate: false,
        },
        SoapField {
            rpc,
            encoded,
            operation,
            namespace,
            action: optional_string(d, "action")?.unwrap_or_default(),
            body,
            body_types,
            arguments,
            qualified,
            request_bare,
            response,
            response_namespace,
            response_bare,
            response_empty,
            response_attribute: None,
            result,
            null_when,
            null_fault,
            batch_column,
        },
    ))
}

pub fn valid_xml_name(name: &str) -> bool {
    fn start(c: char) -> bool {
        matches!(c, 'A'..='Z' | 'a'..='z' | '_' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}')
    }
    let mut chars = name.chars();
    chars.next().is_some_and(start)
        && chars.all(|c| start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}'))
}

pub(super) fn check_name(name: &str, pos: Pos) -> Result<(), Error> {
    if valid_xml_name(name) {
        Ok(())
    } else {
        Err(error(pos, format!("invalid XML local name {name:?}")))
    }
}
