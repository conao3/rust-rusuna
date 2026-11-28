use super::{RequestOverride, SoapVersion, invalid, xml};
use async_graphql::parser::types::{BaseType, Type};
use rusuna::{RestCatalog, SoapField, Template, TemplatePart, XmlInput};
use serde_json::Value as Json;
use std::fmt::Write;

const XML: &str = "http://www.w3.org/XML/1998/namespace";

pub(super) fn body(
    version: SoapVersion,
    field: &SoapField,
    catalog: &RestCatalog,
    argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
    render: impl Fn(&Template) -> async_graphql::Result<Option<String>>,
    mut replacement: Option<RequestOverride<'_>>,
) -> async_graphql::Result<String> {
    let envelope = version.namespace();
    let operation = &field.operation;
    let children_ns = if field.qualified {
        &field.namespace
    } else {
        ""
    };
    let mut writer = Writer {
        body: format!("<soap:Envelope xmlns:soap=\"{envelope}\"><soap:Body"),
        namespace: &field.namespace,
        catalog,
        prefix: 0,
    };
    let prefix = (!field.namespace.is_empty()).then_some("m");
    if !field.request_bare {
        writer.body.push('>');
    }
    let tag = if field.request_bare {
        "soap:Body".to_owned()
    } else {
        let (tag, _) = writer.qualified(operation, &field.namespace);
        write!(writer.body, "<{tag}").unwrap();
        tag
    };
    writer.declare(prefix, &field.namespace)?;
    if let Some(templates) = &field.body {
        writer.body.push('>');
        for (key, template) in templates {
            if replacement.is_some_and(|value| value.element == key) {
                writer.replacement(replacement.take().unwrap(), children_ns)?;
            } else if template.0.is_empty() {
                continue;
            } else if let [TemplatePart::Field(name)] = template.0.as_slice()
                && let Some(input) = field.arguments.iter().find(|input| &input.name == name)
            {
                if let Some(value) = argument(name)? {
                    writer.member(key, input, &value, children_ns)?;
                }
            } else if let Some(value) = render(template)? {
                let tag = writer.start(key, children_ns)?;
                write!(writer.body, ">{}</{tag}>", xml::escape(&value)?).unwrap();
            }
        }
    } else {
        let mut values = serde_json::Map::new();
        for input in &field.arguments {
            if replacement.is_some_and(|value| value.element == input.key) {
                let value = replacement.take().unwrap().values[0];
                values.insert(input.name.clone(), value.clone());
            } else if let Some(value) = argument(&input.name)? {
                values.insert(input.name.clone(), value);
            }
        }
        writer.fields(&field.arguments, &values, children_ns)?;
    }
    if let Some(replacement) = replacement {
        writer.replacement(replacement, children_ns)?;
    }
    write!(writer.body, "</{tag}>").unwrap();
    if !field.request_bare {
        writer.body.push_str("</soap:Body>");
    }
    writer.body.push_str("</soap:Envelope>");
    Ok(writer.body)
}

struct Writer<'a> {
    body: String,
    namespace: &'a str,
    catalog: &'a RestCatalog,
    prefix: usize,
}

impl Writer<'_> {
    fn replacement(
        &mut self,
        replacement: RequestOverride<'_>,
        namespace: &str,
    ) -> async_graphql::Result<()> {
        for value in replacement.values {
            let tag = self.start(replacement.element, namespace)?;
            write!(self.body, ">{}</{tag}>", scalar(value)?).unwrap();
        }
        Ok(())
    }

    fn qualified(&mut self, key: &str, namespace: &str) -> (String, Option<String>) {
        match namespace {
            "" => (key.to_owned(), None),
            XML => (format!("xml:{key}"), None),
            uri if uri == self.namespace => (format!("m:{key}"), None),
            _ => {
                self.prefix += 1;
                let prefix = format!("ns{}", self.prefix);
                (format!("{prefix}:{key}"), Some(prefix))
            }
        }
    }

    fn declare(&mut self, prefix: Option<&str>, namespace: &str) -> async_graphql::Result<()> {
        if let Some(prefix) = prefix {
            write!(self.body, " xmlns:{prefix}=\"{}\"", xml::escape(namespace)?).unwrap();
        }
        Ok(())
    }

    fn start(&mut self, key: &str, namespace: &str) -> async_graphql::Result<String> {
        let (tag, prefix) = self.qualified(key, namespace);
        write!(self.body, "<{tag}").unwrap();
        self.declare(prefix.as_deref(), namespace)?;
        Ok(tag)
    }

    fn attribute(&mut self, key: &str, namespace: &str, value: &Json) -> async_graphql::Result<()> {
        let (tag, prefix) = self.qualified(key, namespace);
        self.declare(prefix.as_deref(), namespace)?;
        write!(self.body, " {tag}=\"{}\"", scalar(value)?).unwrap();
        Ok(())
    }

    fn schema_instance(
        &mut self,
        nil: bool,
        xsi_type: Option<&(String, String)>,
    ) -> async_graphql::Result<()> {
        if nil || xsi_type.is_some() {
            self.declare(Some("xsi"), xml::XSI)?;
        }
        if nil {
            self.body.push_str(" xsi:nil=\"true\"");
        }
        if let Some((uri, name)) = xsi_type {
            let (qname, prefix) = if uri == xml::XSI {
                (format!("xsi:{name}"), None)
            } else {
                self.qualified(name, uri)
            };
            self.declare(prefix.as_deref(), uri)?;
            write!(self.body, " xsi:type=\"{qname}\"").unwrap();
        }
        Ok(())
    }

    fn fields(
        &mut self,
        fields: &[XmlInput],
        values: &serde_json::Map<String, Json>,
        namespace: &str,
    ) -> async_graphql::Result<()> {
        for field in fields.iter().filter(|field| field.mapping.attribute) {
            if let Some(value) = values.get(&field.name).filter(|value| !value.is_null()) {
                self.attribute(
                    &field.key,
                    field.mapping.namespace.as_deref().unwrap_or(""),
                    value,
                )?;
            }
        }
        self.body.push('>');
        for field in fields.iter().filter(|field| !field.mapping.attribute) {
            if let Some(value) = values.get(&field.name) {
                if field.mapping.text {
                    if !value.is_null() {
                        self.body.push_str(&scalar(value)?);
                    }
                } else {
                    self.member(&field.key, field, value, namespace)?;
                }
            }
        }
        Ok(())
    }

    fn member(
        &mut self,
        key: &str,
        input: &XmlInput,
        value: &Json,
        namespace: &str,
    ) -> async_graphql::Result<()> {
        let mapping = &input.mapping;
        if mapping.any {
            return if value.is_null() {
                Ok(())
            } else if let Json::Object(values) = value {
                self.json_children(values, namespace, 0)
            } else {
                Err(invalid("an XML wildcard requires a JSON object"))
            };
        }
        let type_mapping = self.catalog.xml_type(super::named(&input.ty));
        let namespace = mapping
            .namespace
            .as_deref()
            .or_else(|| type_mapping.and_then(|xml| xml.namespace.as_deref()))
            .unwrap_or(namespace);
        let item = mapping
            .item
            .as_deref()
            .or_else(|| type_mapping.and_then(|xml| xml.item.as_deref()));
        let item_namespace = mapping
            .item_namespace
            .as_deref()
            .or_else(|| type_mapping.and_then(|xml| xml.item_namespace.as_deref()))
            .unwrap_or(namespace);
        let nillable = mapping.nillable || type_mapping.is_some_and(|xml| xml.nillable);
        let type_name = type_mapping.and_then(|xml| xml.xsi_type.as_ref());
        let xsi_type = mapping.xsi_type.as_ref().or(type_name);
        match (&input.ty.base, value, item) {
            (BaseType::List(inner), Json::Array(values), Some(item)) => {
                let tag = self.start(key, namespace)?;
                self.schema_instance(false, mapping.xsi_type.as_ref())?;
                self.body.push('>');
                let item_nillable = mapping
                    .item_nillable
                    .or_else(|| type_mapping.and_then(|xml| xml.item_nillable))
                    .unwrap_or(nillable);
                for value in values {
                    self.element(item, inner, value, item_namespace, item_nillable, type_name)?;
                }
                write!(self.body, "</{tag}>").unwrap();
            }
            (BaseType::List(inner), Json::Array(values), None) => {
                for value in values {
                    self.element(key, inner, value, namespace, nillable, xsi_type)?;
                }
            }
            (BaseType::List(_), Json::Null, Some(_)) => {
                self.element(
                    key,
                    &input.ty,
                    value,
                    namespace,
                    nillable,
                    mapping.xsi_type.as_ref(),
                )?;
            }
            _ => self.element(key, &input.ty, value, namespace, nillable, xsi_type)?,
        }
        Ok(())
    }

    fn json_children(
        &mut self,
        values: &serde_json::Map<String, Json>,
        namespace: &str,
        depth: usize,
    ) -> async_graphql::Result<()> {
        if depth >= 128 {
            return Err(invalid("SOAP JSON input nesting exceeds 128 levels"));
        }
        for (name, value) in values
            .iter()
            .filter(|(key, _)| !key.starts_with('@') && *key != "#text")
        {
            if !rusuna::valid_xml_name(name) {
                return Err(invalid("invalid element name in SOAP JSON input"));
            }
            let items = value
                .as_array()
                .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
            for item in items {
                let tag = self.start(name, namespace)?;
                self.schema_instance(item.is_null(), None)?;
                self.json_value(tag, item, namespace, depth)?;
            }
        }
        Ok(())
    }

    fn json_value(
        &mut self,
        tag: String,
        value: &Json,
        namespace: &str,
        depth: usize,
    ) -> async_graphql::Result<()> {
        match value {
            Json::Object(values) => {
                for (key, value) in values.iter().filter(|(key, _)| key.starts_with('@')) {
                    let key = &key[1..];
                    if !rusuna::valid_xml_name(key) || key == "xmlns" {
                        return Err(invalid("invalid attribute name in SOAP JSON input"));
                    }
                    self.attribute(key, "", value)?;
                }
                self.body.push('>');
                if let Some(text) = values.get("#text") {
                    self.body.push_str(&scalar(text)?);
                }
                self.json_children(values, namespace, depth + 1)?;
            }
            Json::Null => {
                self.body.push_str("/>");
                return Ok(());
            }
            _ => {
                self.body.push('>');
                self.body.push_str(&scalar(value)?);
            }
        }
        write!(self.body, "</{tag}>").unwrap();
        Ok(())
    }

    fn element(
        &mut self,
        key: &str,
        ty: &Type,
        value: &Json,
        namespace: &str,
        nillable: bool,
        xsi_type: Option<&(String, String)>,
    ) -> async_graphql::Result<()> {
        if value.is_null() && !nillable {
            return Ok(());
        }
        let tag = self.start(key, namespace)?;
        self.schema_instance(value.is_null(), xsi_type)?;
        match (&ty.base, value) {
            (_, Json::Null) => {
                self.body.push_str("/>");
                return Ok(());
            }
            (BaseType::List(inner), Json::Array(values)) => {
                self.body.push('>');
                for value in values {
                    self.element(key, inner, value, namespace, nillable, xsi_type)?;
                }
            }
            (BaseType::Named(name), Json::Object(_)) if name == "JSON" => {
                return self.json_value(tag, value, namespace, 0);
            }
            (BaseType::Named(name), Json::Object(values)) => {
                let fields = self
                    .catalog
                    .xml_input(name)
                    .ok_or_else(|| invalid("invalid SOAP input object"))?;
                self.fields(fields, values, namespace)?;
            }
            _ => {
                self.body.push('>');
                self.body.push_str(&scalar(value)?);
            }
        }
        write!(self.body, "</{tag}>").unwrap();
        Ok(())
    }
}

fn scalar(value: &Json) -> async_graphql::Result<String> {
    match value {
        Json::String(value) => xml::escape(value),
        Json::Bool(_) | Json::Number(_) => Ok(value.to_string()),
        _ => Err(invalid("the SOAP request requires an XML scalar value")),
    }
}
