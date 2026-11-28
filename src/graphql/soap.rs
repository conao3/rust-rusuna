use super::rest::{RestField, RestMethod, Template, TemplatePart, column_key};
use super::schema::{string, strings};
use super::*;
use async_graphql_value::ConstValue;
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct SoapField {
    pub operation: String,
    pub namespace: String,
    pub action: String,
    pub body: Vec<(String, Template)>,
    pub qualified: bool,
    pub response: String,
    pub result: Vec<String>,
    pub null_when: Option<SoapNullWhen>,
    pub null_fault: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SoapNullWhen {
    pub path: Vec<String>,
    pub equals: String,
}

#[derive(Debug, Clone)]
pub struct XmlMapping {
    pub namespace: Option<String>,
    pub item: Option<String>,
}

fn optional_string(d: &ConstDirective, key: &str) -> Result<Option<String>, Error> {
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

pub(super) fn xml(d: &ConstDirective) -> Result<XmlMapping, Error> {
    let item = optional_string(d, "item")?;
    if let Some(name) = &item {
        check_name(name, d.name.pos)?;
    }
    Ok(XmlMapping {
        namespace: optional_string(d, "namespace")?,
        item,
    })
}

pub(super) fn has_soap(field: &FieldDefinition) -> bool {
    field.directives.iter().any(|d| d.node.name.node == "soap")
}

pub(super) fn definition(
    d: &ConstDirective,
    field: &FieldDefinition,
    names: &BTreeSet<&str>,
) -> Result<(RestField, SoapField), Error> {
    let invalid = |message| error(d.name.pos, message);
    let operation = string(d, "operation")?;
    let response =
        optional_string(d, "response")?.unwrap_or_else(|| format!("{operation}Response"));
    let result = path(d, "result")?;
    for name in [&operation, &response].into_iter().chain(&result) {
        check_name(name, d.name.pos)?;
    }
    let qualified = match d.get_argument("elements").map(|value| &value.node) {
        None => true,
        Some(ConstValue::Enum(form)) if form == "QUALIFIED" => true,
        Some(ConstValue::Enum(form)) if form == "UNQUALIFIED" => false,
        _ => return Err(invalid("@soap elements must be QUALIFIED or UNQUALIFIED")),
    };
    let body: Vec<(String, Template)> = match d.get_argument("body") {
        Some(value) => {
            let ConstValue::Object(values) = &value.node else {
                return Err(invalid("@soap body must be an object"));
            };
            values
                .iter()
                .filter(|(_, value)| **value != ConstValue::Null)
                .map(|(key, value)| {
                    let template = match value {
                        ConstValue::String(text) if text.contains("{{") => {
                            Template::parse(text).map_err(invalid)?
                        }
                        ConstValue::String(text) => {
                            Template(vec![TemplatePart::Literal(text.clone())])
                        }
                        ConstValue::Boolean(value) => {
                            Template(vec![TemplatePart::Literal(value.to_string())])
                        }
                        ConstValue::Number(value) => {
                            Template(vec![TemplatePart::Literal(value.to_string())])
                        }
                        _ => return Err(invalid("@soap body elements require scalar values")),
                    };
                    for part in &template.0 {
                        if let TemplatePart::Field(name) = part
                            && !names.contains(name.as_str())
                        {
                            return Err(error(
                                d.name.pos,
                                format!("unknown SOAP template field {name}"),
                            ));
                        }
                    }
                    Ok((key.to_string(), template))
                })
                .collect::<Result<_, _>>()?
        }
        None => field
            .arguments
            .iter()
            .map(|arg| {
                let arg = &arg.node;
                let name = arg.name.node.as_str();
                let key = column_key(&arg.directives)
                    .and_then(|value| match &value.node {
                        ConstValue::String(key) => Some(key.as_str()),
                        _ => None,
                    })
                    .unwrap_or(name);
                (
                    key.to_owned(),
                    Template(vec![TemplatePart::Field(name.into())]),
                )
            })
            .collect(),
    };
    for (name, _) in &body {
        check_name(name, d.name.pos)?;
    }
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
            table_columns: None,
            batch: None,
            paginate: None,
            filter: false,
            subscribe: false,
            output: field.ty.node.clone(),
            aggregate: false,
        },
        SoapField {
            operation,
            namespace: string(d, "namespace")?,
            action: optional_string(d, "action")?.unwrap_or_default(),
            body,
            qualified,
            response,
            result,
            null_when,
            null_fault,
        },
    ))
}

pub(super) fn check_name(name: &str, pos: Pos) -> Result<(), Error> {
    fn start(c: char) -> bool {
        matches!(c, 'A'..='Z' | 'a'..='z' | '_' | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2FF}' | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}'
            | '\u{3001}'..='\u{D7FF}' | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}')
    }
    let mut chars = name.chars();
    if chars.next().is_some_and(start)
        && chars.all(|c| start(c) || matches!(c, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}'))
    {
        Ok(())
    } else {
        Err(error(pos, format!("invalid XML local name {name:?}")))
    }
}
