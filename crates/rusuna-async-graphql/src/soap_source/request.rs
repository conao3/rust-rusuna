use super::{RequestOverride, SoapVersion, invalid, xml};
use async_graphql::parser::types::{BaseType, Type};
use rusuna::{RestCatalog, SoapField, Template, TemplatePart, XmlInput};
use serde_json::Value as Json;
use std::fmt::Write;

const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const XML: &str = "http://www.w3.org/XML/1998/namespace";

pub(super) fn body(
    field: &SoapField,
    version: SoapVersion,
    catalog: &RestCatalog,
    argument: impl Fn(&str) -> async_graphql::Result<Option<Json>>,
    render: impl Fn(&Template) -> async_graphql::Result<Option<String>>,
    mut replacement: Option<RequestOverride<'_>>,
) -> async_graphql::Result<String> {
    let operation = &field.operation;
    let children_ns = if field.qualified {
        &field.namespace
    } else {
        ""
    };
    let mut writer = Writer {
        body: "<soap:Body".into(),
        namespace: &field.namespace,
        catalog,
        prefix: 0,
        encoding: field.encoded.then_some(version),
    };
    let parts_ns = if field.rpc { "" } else { children_ns };
    let prefix = (!field.namespace.is_empty()).then_some("m");
    if !field.request_bare {
        if field.encoded {
            let (prefix, uri) = version.encoding();
            writer.declare(Some(prefix), uri)?;
            writer.declare(Some("xsd"), XSD)?;
        }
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
    if field.encoded {
        write!(
            writer.body,
            " soap:encodingStyle=\"{}\"",
            version.encoding().1
        )
        .unwrap();
        writer.schema_instance(false, Some((&field.namespace, operation)))?;
    }
    if let Some(templates) = &field.body {
        writer.body.push('>');
        for (key, template) in templates {
            if replacement.is_some_and(|value| value.element == key) {
                writer.replacement(replacement.take().unwrap(), parts_ns)?;
            } else if template.0.is_empty() {
                continue;
            } else if let [TemplatePart::Field(name)] = template.0.as_slice()
                && let Some(input) = field.arguments.iter().find(|input| &input.name == name)
            {
                if let Some(value) = argument(name)? {
                    writer.member(key, input, &value, children_ns, field.rpc)?;
                }
            } else if let Some(value) = render(template)? {
                let tag = writer.start(key, parts_ns)?;
                if field.encoded {
                    writer.schema_instance(
                        false,
                        Some((XSD, field.body_types.get(key).copied().unwrap_or("string"))),
                    )?;
                }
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
        writer.fields(&field.arguments, &values, children_ns, field.rpc)?;
    }
    if let Some(replacement) = replacement {
        writer.replacement(replacement, parts_ns)?;
    }
    write!(writer.body, "</{tag}>").unwrap();
    if !field.request_bare {
        writer.body.push_str("</soap:Body>");
    }
    Ok(writer.body)
}

struct Writer<'a> {
    body: String,
    namespace: &'a str,
    catalog: &'a RestCatalog,
    prefix: usize,
    encoding: Option<SoapVersion>,
}

impl<'a> Writer<'a> {
    fn replacement(
        &mut self,
        replacement: RequestOverride<'_>,
        namespace: &str,
    ) -> async_graphql::Result<()> {
        for value in replacement.values {
            let tag = self.start(replacement.element, namespace)?;
            if self.encoding.is_some() {
                self.schema_instance(false, Some(json_type(value)))?;
            }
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
        xsi_type: Option<(&str, &str)>,
    ) -> async_graphql::Result<()> {
        if nil || xsi_type.is_some() {
            self.declare(Some("xsi"), xml::XSI)?;
        }
        if nil {
            self.body.push_str(" xsi:nil=\"true\"");
        }
        if let Some((uri, name)) = xsi_type {
            let (qname, prefix) = self.type_qname(uri, name);
            self.declare(prefix.as_deref(), uri)?;
            write!(self.body, " xsi:type=\"{qname}\"").unwrap();
        }
        Ok(())
    }

    fn type_qname(&mut self, uri: &str, name: &str) -> (String, Option<String>) {
        if uri == xml::XSI {
            return (format!("xsi:{name}"), None);
        }
        if let Some(version) = self.encoding {
            let (prefix, encoding) = version.encoding();
            if uri == encoding {
                return (format!("{prefix}:{name}"), None);
            }
            if uri == XSD {
                return (format!("xsd:{name}"), None);
            }
        }
        self.qualified(name, uri)
    }

    fn fields(
        &mut self,
        fields: &[XmlInput],
        values: &serde_json::Map<String, Json>,
        namespace: &str,
        rpc_parts: bool,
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
                    self.member(&field.key, field, value, namespace, rpc_parts)?;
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
        rpc_part: bool,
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
        let wire_ns = if rpc_part { "" } else { namespace };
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
        let type_name = type_mapping
            .and_then(|xml| xml.xsi_type.as_ref())
            .map(qname);
        let field_type = mapping.xsi_type.as_ref().map(qname);
        let xsi_type = field_type.or(type_name);
        if let (Some(version), BaseType::List(inner)) = (self.encoding, &input.ty.base) {
            if value.is_null() && !nillable {
                return Ok(());
            }
            let tag = self.start(key, wire_ns)?;
            let inner_type = self.encoded_type(inner, xsi_type);
            if let Some(values) = value.as_array() {
                let item_nillable = mapping
                    .item_nillable
                    .or_else(|| type_mapping.and_then(|xml| xml.item_nillable))
                    .unwrap_or(inner.nullable);
                let items = || {
                    values
                        .iter()
                        .filter(|value| item_nillable || !value.is_null())
                };
                self.array(version, inner_type, items().count())?;
                for value in items() {
                    self.element(
                        item.unwrap_or("item"),
                        inner,
                        value,
                        (item_namespace, item_namespace),
                        item_nillable,
                        xsi_type,
                    )?;
                }
                write!(self.body, "</{tag}>").unwrap();
            } else {
                self.schema_instance(true, Some((version.encoding().1, "Array")))?;
                self.body.push_str("/>");
            }
            return Ok(());
        }
        match (&input.ty.base, value, item) {
            (BaseType::List(inner), Json::Array(values), Some(item)) => {
                let tag = self.start(key, wire_ns)?;
                self.schema_instance(false, field_type)?;
                self.body.push('>');
                let item_nillable = mapping
                    .item_nillable
                    .or_else(|| type_mapping.and_then(|xml| xml.item_nillable))
                    .unwrap_or(nillable);
                for value in values {
                    self.element(
                        item,
                        inner,
                        value,
                        (item_namespace, item_namespace),
                        item_nillable,
                        type_name,
                    )?;
                }
                write!(self.body, "</{tag}>").unwrap();
            }
            (BaseType::List(inner), Json::Array(values), None) => {
                for value in values {
                    self.element(key, inner, value, (wire_ns, namespace), nillable, xsi_type)?;
                }
            }
            (BaseType::List(_), Json::Null, Some(_)) => {
                self.element(
                    key,
                    &input.ty,
                    value,
                    (wire_ns, namespace),
                    nillable,
                    field_type,
                )?;
            }
            _ => self.element(
                key,
                &input.ty,
                value,
                (wire_ns, namespace),
                nillable,
                xsi_type,
            )?,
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
                self.schema_instance(item.is_null(), self.encoding.map(|_| json_type(item)))?;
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

    fn encoded_type<'b>(
        &self,
        ty: &'b Type,
        explicit: Option<(&'b str, &'b str)>,
    ) -> (&'b str, &'b str)
    where
        'a: 'b,
    {
        match &ty.base {
            BaseType::List(_) => (self.encoding.unwrap().encoding().1, "Array"),
            BaseType::Named(name) => explicit.unwrap_or_else(|| match name.as_str() {
                "Int" => (XSD, "int"),
                "Float" => (XSD, "double"),
                "Boolean" => (XSD, "boolean"),
                "DateTime" => (XSD, "dateTime"),
                "JSON" => (XSD, "anyType"),
                name if self.catalog.xml_input(name).is_some() => (self.namespace, name),
                _ => (XSD, "string"),
            }),
        }
    }

    fn array(
        &mut self,
        version: SoapVersion,
        item: (&str, &str),
        length: usize,
    ) -> async_graphql::Result<()> {
        let (prefix, uri) = version.encoding();
        self.schema_instance(false, Some((uri, "Array")))?;
        let (item_name, declaration) = self.type_qname(item.0, item.1);
        self.declare(declaration.as_deref(), item.0)?;
        match version {
            SoapVersion::V1_1 => {
                write!(self.body, " {prefix}:arrayType=\"{item_name}[{length}]\">").unwrap()
            }
            SoapVersion::V1_2 => write!(
                self.body,
                " {prefix}:itemType=\"{item_name}\" {prefix}:arraySize=\"{length}\">"
            )
            .unwrap(),
        }
        Ok(())
    }

    fn element(
        &mut self,
        key: &str,
        ty: &Type,
        value: &Json,
        namespaces: (&str, &str),
        nillable: bool,
        xsi_type: Option<(&str, &str)>,
    ) -> async_graphql::Result<()> {
        if value.is_null() && !nillable {
            return Ok(());
        }
        let (wire_ns, namespace) = namespaces;
        let tag = self.start(key, wire_ns)?;
        if let (Some(version), BaseType::List(inner), Json::Array(values)) =
            (self.encoding, &ty.base, value)
        {
            self.array(version, self.encoded_type(inner, xsi_type), values.len())?;
            for value in values {
                self.element(
                    "item",
                    inner,
                    value,
                    (namespace, namespace),
                    inner.nullable,
                    xsi_type,
                )?;
            }
            write!(self.body, "</{tag}>").unwrap();
            return Ok(());
        }
        let xsi_type = if self.encoding.is_some() {
            Some(self.encoded_type(ty, xsi_type))
        } else {
            xsi_type
        };
        self.schema_instance(value.is_null(), xsi_type)?;
        match (&ty.base, value) {
            (_, Json::Null) => {
                self.body.push_str("/>");
                return Ok(());
            }
            (BaseType::List(inner), Json::Array(values)) => {
                self.body.push('>');
                for value in values {
                    self.element(
                        key,
                        inner,
                        value,
                        (namespace, namespace),
                        nillable,
                        xsi_type,
                    )?;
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
                self.fields(fields, values, namespace, false)?;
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

fn json_type(value: &Json) -> (&'static str, &'static str) {
    let name = match value {
        Json::Bool(_) => "boolean",
        Json::Number(number) if number.as_i64().is_some_and(|n| i32::try_from(n).is_ok()) => "int",
        Json::Number(number) if number.is_i64() || number.is_u64() => "integer",
        Json::Number(_) => "double",
        Json::String(_) => "string",
        _ => "anyType",
    };
    (XSD, name)
}

fn scalar(value: &Json) -> async_graphql::Result<String> {
    match value {
        Json::String(value) => xml::escape(value),
        Json::Bool(_) | Json::Number(_) => Ok(value.to_string()),
        _ => Err(invalid("the SOAP request requires an XML scalar value")),
    }
}

fn qname((uri, name): &(String, String)) -> (&str, &str) {
    (uri, name)
}
