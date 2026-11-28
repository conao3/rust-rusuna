use super::*;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::{NsReader, Reader, XmlVersion};
use rusuna_http_client::http::HeaderMap;
use std::borrow::Cow;

pub(super) const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const MAX_DEPTH: usize = 128;

fn xml_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

pub(super) fn escape(value: &str) -> async_graphql::Result<String> {
    if !value.chars().all(xml_char) {
        return Err(invalid(
            "the SOAP request contains a character outside XML 1.0",
        ));
    }
    Ok(quick_xml::escape::escape(value)
        .replace('\r', "&#13;")
        .replace('\n', "&#10;")
        .replace('\t', "&#9;"))
}

fn decode<'a>(data: &'a [u8], headers: &HeaderMap) -> Option<Cow<'a, str>> {
    use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};

    if let Some((encoding, size)) = Encoding::for_bom(data) {
        return encoding.decode_without_bom_handling_and_without_replacement(&data[size..]);
    }
    match data {
        [0, b'<', ..] => return UTF_16BE.decode_without_bom_handling_and_without_replacement(data),
        [b'<', 0, ..] => return UTF_16LE.decode_without_bom_handling_and_without_replacement(data),
        _ => {}
    }
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    let mut reader = Reader::from_reader(data);
    let declaration = match reader.read_event() {
        Ok(Event::Decl(declaration)) => declaration
            .encoding()
            .transpose()
            .ok()?
            .map(Cow::into_owned),
        _ => None,
    };
    let encoding = content_type
        .as_ref()
        .and_then(|value| value.get_param(mime::CHARSET))
        .map(|value| value.as_str())
        .or(declaration.as_deref())
        .unwrap_or("utf-8");
    let encoding = encoding.to_ascii_lowercase();
    match encoding.as_str() {
        "utf-8" => UTF_8.decode_without_bom_handling_and_without_replacement(data),
        "utf-16le" => UTF_16LE.decode_without_bom_handling_and_without_replacement(data),
        "utf-16" | "utf-16be" => UTF_16BE.decode_without_bom_handling_and_without_replacement(data),
        "iso-8859-1" => Some(Cow::Owned(
            data.iter().map(|&byte| char::from(byte)).collect(),
        )),
        "windows-1252" => WINDOWS_1252.decode_without_bom_handling_and_without_replacement(data),
        _ => None,
    }
}

struct Element {
    name: String,
    namespace: String,
    attributes: Vec<Attribute>,
    nil: bool,
    children: Vec<Self>,
    text: String,
}

struct Attribute {
    name: String,
    namespace: String,
    value: String,
}

impl Element {
    fn new(start: &BytesStart<'_>, reader: &NsReader<&[u8]>) -> Option<Self> {
        let (ns, name) = reader.resolver().resolve_element(start.name());
        let mut element = Self {
            name: name.as_ref().to_owned(),
            namespace: namespace(ns)?,
            attributes: Vec::new(),
            nil: false,
            children: Vec::new(),
            text: String::new(),
        };
        for attribute in start.attributes() {
            let attribute = attribute.ok()?;
            let value = attribute.normalized_value(XmlVersion::Implicit1_0).ok()?;
            if !value.chars().all(xml_char) {
                return None;
            }
            if attribute.key.as_namespace_binding().is_some() {
                continue;
            }
            let (ns, name) = reader.resolver().resolve_attribute(attribute.key);
            let ns = namespace(ns)?;
            let name = name.as_ref();
            element.nil |= ns == XSI && name == "nil" && matches!(value.trim(), "true" | "1");
            element.attributes.push(Attribute {
                name: name.to_owned(),
                namespace: ns,
                value: value.into_owned(),
            });
        }
        Some(element)
    }

    fn matches(&self, name: &str, namespace: &str, ignore: bool) -> bool {
        self.name == name && (ignore || self.namespace == namespace)
    }

    fn attribute(&self, name: &str, namespace: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| attribute.name == name && attribute.namespace == namespace)
            .map(|attribute| attribute.value.as_str())
    }

    fn child(&self, name: &str, namespace: &str, ignore: bool) -> Option<&Self> {
        self.children
            .iter()
            .find(|child| child.matches(name, namespace, ignore))
    }

    fn follow(&self, path: &[String], namespace: &str, ignore: bool) -> Option<&Self> {
        path.iter()
            .try_fold(self, |parent, name| parent.child(name, namespace, ignore))
    }

    fn json(&self) -> Json {
        if self.nil {
            return Json::Null;
        }
        if self.children.is_empty() && self.attributes.is_empty() {
            return Json::String(self.text.clone());
        }
        let children = Self::json_children(self.children.iter());
        Json::Object(
            self.attributes
                .iter()
                .map(|attribute| {
                    (
                        format!("@{}", attribute.name),
                        Json::String(attribute.value.clone()),
                    )
                })
                .chain(
                    (!self.attributes.is_empty()
                        && !self.text.trim_matches([' ', '\t', '\n', '\r']).is_empty())
                    .then(|| ("#text".into(), Json::String(self.text.clone()))),
                )
                .chain(children)
                .collect(),
        )
    }

    fn json_children<'a>(
        elems: impl IntoIterator<Item = &'a Self>,
    ) -> impl Iterator<Item = (String, Json)> {
        let mut children = BTreeMap::<_, Vec<_>>::new();
        for child in elems {
            children
                .entry(child.name.clone())
                .or_default()
                .push(child.json());
        }
        children.into_iter().map(|(name, mut values)| {
            let value = if values.len() == 1 {
                values.pop().unwrap()
            } else {
                Json::Array(values)
            };
            (name, value)
        })
    }
}

fn namespace(resolved: ResolveResult<'_>) -> Option<String> {
    match resolved {
        ResolveResult::Unbound => Some(String::new()),
        ResolveResult::Bound(uri) => {
            let uri = quick_xml::escape::unescape(uri.as_ref()).ok()?;
            uri.chars().all(xml_char).then(|| uri.into_owned())
        }
        ResolveResult::Unknown(_) => None,
    }
}

fn parse(text: &str) -> Option<Element> {
    if !text.chars().all(xml_char) {
        return None;
    }
    let mut reader = NsReader::from_str(text);
    reader.config_mut().enable_all_checks(true);
    reader.config_mut().expand_empty_elements = true;
    let mut root = None;
    let mut stack = Vec::<Element>::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(start) if stack.len() < MAX_DEPTH && root.is_none() => {
                stack.push(Element::new(&start, &reader)?);
            }
            Event::End(_) => {
                let element = stack.pop()?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                } else {
                    root = Some(element);
                }
            }
            Event::Text(text) => {
                let text = text.xml10_content();
                if let Some(element) = stack.last_mut() {
                    if text.contains("]]>") {
                        return None;
                    }
                    element.text.push_str(&text);
                } else if !text
                    .bytes()
                    .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
                {
                    return None;
                }
            }
            Event::CData(text) => stack.last_mut()?.text.push_str(&text.xml10_content()),
            Event::GeneralRef(reference) => {
                let text = reference.xml10_content();
                let value = reference
                    .resolve_char_ref()
                    .ok()?
                    .or_else(|| match text.as_ref() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "apos" => Some('\''),
                        "quot" => Some('"'),
                        _ => None,
                    })?;
                stack.last_mut()?.text.push(value);
                if !xml_char(value) {
                    return None;
                }
            }
            Event::Decl(declaration)
                if stack.is_empty()
                    && root.is_none()
                    && reader.buffer_position() as usize == declaration.len() + 4
                    && declaration.version().ok()?.as_ref() == "1.0" => {}
            Event::Comment(_) | Event::PI(_) => {}
            Event::Eof if stack.is_empty() => return root,
            _ => return None,
        }
    }
}

pub(crate) struct Envelope {
    version: SoapVersion,
    body: Element,
    header: Option<Element>,
}

pub(crate) struct Projected {
    pub value: Json,
    pub body: Option<Json>,
    pub cursor: Option<String>,
}

impl From<Json> for Projected {
    fn from(value: Json) -> Self {
        Self {
            value,
            body: None,
            cursor: None,
        }
    }
}

impl Envelope {
    pub(crate) fn parse(bytes: &[u8], headers: &HeaderMap) -> Option<Self> {
        let root = parse(&decode(bytes, headers)?)?;
        let version = [SoapVersion::V1_1, SoapVersion::V1_2]
            .into_iter()
            .find(|version| root.matches("Envelope", version.namespace(), false))?;
        let mut body = None;
        let mut header = None;
        for child in root.children {
            if child.matches("Body", version.namespace(), false) {
                if body.replace(child).is_some() {
                    return None;
                }
            } else if header.is_none() && child.matches("Header", version.namespace(), false) {
                header = Some(child);
            }
        }
        Some(Self {
            version,
            body: body?,
            header,
        })
    }

    fn fault(&self) -> Option<&Element> {
        self.body.child("Fault", self.version.namespace(), false)
    }

    pub(crate) fn is_fault(&self) -> bool {
        self.fault().is_some()
    }

    fn fault_response(
        &self,
        fault: &Element,
        field: &rusuna::SoapField,
        expose: bool,
        password: Option<&str>,
    ) -> async_graphql::Result<Json> {
        let uri = self.version.namespace();
        let (code, subcode, string, detail) = match self.version {
            SoapVersion::V1_1 => {
                let child = |name| {
                    fault
                        .child(name, "", false)
                        .or_else(|| fault.child(name, uri, false))
                };
                (
                    child("faultcode"),
                    None,
                    child("faultstring"),
                    child("detail"),
                )
            }
            SoapVersion::V1_2 => {
                let code = fault.child("Code", uri, false);
                (
                    code.and_then(|code| code.child("Value", uri, false)),
                    code.and_then(|code| code.child("Subcode", uri, false))
                        .and_then(|code| code.child("Value", uri, false)),
                    fault
                        .child("Reason", uri, false)
                        .and_then(|reason| reason.child("Text", uri, false)),
                    fault.child("Detail", uri, false),
                )
            }
        };
        let code = code.map(|code| code.text.trim()).unwrap_or("");
        let subcode = subcode.map(|code| code.text.trim());
        if [Some(code), subcode].into_iter().flatten().any(|code| {
            let name = code.rsplit(':').next().unwrap();
            field.null_fault.iter().any(|rule| rule == name)
        }) {
            return Ok(Json::Null);
        }
        let redact = |text: &str| match password {
            Some(password) => super::redact_password(text, password),
            None => text.to_owned(),
        };
        Err(
            coded("the SOAP source returned a fault", "soap-fault").extend_with(|_, e| {
                let mut fault = BTreeMap::from([(Name::new("code"), Value::from(redact(code)))]);
                if let Some(subcode) = subcode {
                    fault.insert(Name::new("subcode"), Value::from(redact(subcode)));
                }
                if expose {
                    if let Some(string) = string {
                        fault.insert(Name::new("string"), Value::from(redact(&string.text)));
                    }
                    if let Some(detail) = detail {
                        let mut detail = detail.json();
                        if password.is_some() {
                            redact_json(&mut detail, &redact);
                        }
                        fault.insert(Name::new("detail"), scalar_value(&detail));
                    }
                }
                e.set("fault", Value::Object(fault.into_iter().collect()));
            }),
        )
    }

    pub(super) fn project(
        &self,
        options: super::Projection<'_>,
        ignore: bool,
        expose: bool,
        password: Option<&str>,
    ) -> async_graphql::Result<Projected> {
        let super::Projection {
            field,
            output,
            mapping,
            catalog,
            body,
            cursor,
        } = options;
        if let Some(fault) = self.fault() {
            return self
                .fault_response(fault, field, expose, password)
                .map(Projected::from);
        }
        if field.response_empty {
            return Ok(Json::Null.into());
        }
        let response_ns = field
            .response_namespace
            .as_deref()
            .unwrap_or(&field.namespace);
        let response = if field.response_bare {
            &self.body
        } else {
            self.body
                .child(&field.response, response_ns, ignore)
                .ok_or_else(|| failure("unexpected-response"))?
        };
        let children_ns = if field.qualified { response_ns } else { "" };
        let projection = Projection {
            catalog,
            ignore,
            header: self.header.as_ref(),
        };
        let (namespace, item, item_namespace) = if field.response_attribute.is_some() {
            (children_ns, None, children_ns)
        } else {
            projection.mapping(output, mapping, children_ns)
        };
        let matches: Vec<_> = if let Some((name, path)) = field.result.split_last() {
            response
                .follow(path, children_ns, ignore)
                .into_iter()
                .flat_map(|parent| parent.children.iter())
                .filter(|child| child.matches(name, namespace, ignore))
                .collect()
        } else {
            vec![response]
        };
        if let (Some(rule), Some(result)) = (&field.null_when, matches.first())
            && result
                .follow(&rule.path, namespace, ignore)
                .is_some_and(|value| !value.nil && value.text == rule.equals)
        {
            return Ok(Json::Null.into());
        }
        if let Some(attribute) = &field.response_attribute {
            let namespace = mapping
                .and_then(|mapping| mapping.namespace.as_deref())
                .unwrap_or("");
            return Ok(matches
                .first()
                .map_or(Json::Null, |element| {
                    projection.content(element, output, |element| {
                        element.attribute(attribute, namespace)
                    })
                })
                .into());
        }
        let cursor = cursor
            .and_then(|path| response.follow(path, children_ns, ignore))
            .filter(|element| !element.nil && !element.text.is_empty())
            .map(|element| element.text.clone());
        let value = projection.elements(&matches, output, namespace, item, item_namespace);
        let body = if body && !value.is_null() {
            if matches!(output.base, BaseType::List(_)) {
                Some(Json::Array(match item {
                    Some(item) => projection
                        .wrapped_items(&matches, item, item_namespace)
                        .map(Element::json)
                        .collect(),
                    None => matches.iter().map(|element| element.json()).collect(),
                }))
            } else {
                matches.first().map(|element| element.json())
            }
        } else {
            None
        };
        Ok(Projected {
            value,
            body,
            cursor,
        })
    }
}

struct Projection<'a> {
    catalog: &'a rusuna::RestCatalog,
    ignore: bool,
    header: Option<&'a Element>,
}

impl<'a> Projection<'a> {
    fn mapping(
        &self,
        ty: &Type,
        field: Option<&'a rusuna::XmlMapping>,
        namespace: &'a str,
    ) -> (&'a str, Option<&'a str>, &'a str) {
        let mapping = self.catalog.xml_type(named(ty));
        let namespace = field
            .and_then(|field| field.namespace.as_deref())
            .or_else(|| mapping.and_then(|mapping| mapping.namespace.as_deref()))
            .unwrap_or(namespace);
        let item = field
            .and_then(|field| field.item.as_deref())
            .or_else(|| mapping.and_then(|mapping| mapping.item.as_deref()));
        let item_namespace = field
            .and_then(|field| field.item_namespace.as_deref())
            .or_else(|| mapping.and_then(|mapping| mapping.item_namespace.as_deref()))
            .unwrap_or(namespace);
        (namespace, item, item_namespace)
    }

    fn wrapped_items<'b>(
        &self,
        elems: &[&'b Element],
        item: &'b str,
        namespace: &'b str,
    ) -> impl Iterator<Item = &'b Element> {
        let ignore = self.ignore;
        elems
            .first()
            .copied()
            .into_iter()
            .flat_map(|wrapper| &wrapper.children)
            .filter(move |child| child.matches(item, namespace, ignore))
    }

    fn elements(
        &self,
        elems: &[&Element],
        ty: &Type,
        namespace: &str,
        item: Option<&str>,
        item_namespace: &str,
    ) -> Json {
        match (&ty.base, item) {
            (BaseType::List(inner), Some(item)) => {
                if elems.first().is_some_and(|wrapper| wrapper.nil) {
                    return Json::Null;
                }
                Json::Array(
                    self.wrapped_items(elems, item, item_namespace)
                        .map(|element| self.element(element, inner, item_namespace))
                        .collect(),
                )
            }
            (BaseType::List(inner), None) => Json::Array(
                elems
                    .iter()
                    .map(|element| self.element(element, inner, namespace))
                    .collect(),
            ),
            (BaseType::Named(_), _) => elems
                .first()
                .map_or(Json::Null, |element| self.element(element, ty, namespace)),
        }
    }

    fn element(&self, element: &Element, ty: &Type, namespace: &str) -> Json {
        if element.nil {
            return Json::Null;
        }
        let name = match &ty.base {
            BaseType::Named(name) => name,
            BaseType::List(inner) => {
                return Json::Array(
                    element
                        .children
                        .iter()
                        .filter(|child| child.matches(&element.name, namespace, self.ignore))
                        .map(|child| self.element(child, inner, namespace))
                        .collect(),
                );
            }
        };
        if let Some(columns) = self.catalog.objects.get(name.as_str()) {
            return Json::Object(
                columns
                    .iter()
                    .map(|(field, column)| {
                        let mapping = self.catalog.xml_field(&(name.to_string(), field.clone()));
                        let value = match mapping {
                            Some(mapping) if mapping.attribute => {
                                self.content(element, &column.ty, |element| {
                                    element.attribute(
                                        &column.key,
                                        mapping.namespace.as_deref().unwrap_or(""),
                                    )
                                })
                            }
                            Some(mapping) if mapping.text => {
                                self.content(element, &column.ty, |element| Some(&element.text))
                            }
                            Some(mapping) if mapping.any => Json::Object(
                                Element::json_children(element.children.iter().filter(|child| {
                                    !columns.iter().any(|(field, column)| {
                                        let mapping = self
                                            .catalog
                                            .xml_field(&(name.to_string(), field.clone()));
                                        if mapping
                                            .is_some_and(|xml| xml.attribute || xml.text || xml.any)
                                        {
                                            return false;
                                        }
                                        let (namespace, _, _) =
                                            self.mapping(&column.ty, mapping, namespace);
                                        child.matches(&column.key, namespace, self.ignore)
                                    })
                                }))
                                .collect(),
                            ),
                            _ => {
                                let (namespace, item, item_namespace) =
                                    self.mapping(&column.ty, mapping, namespace);
                                let children: Vec<_> = element
                                    .children
                                    .iter()
                                    .filter(|child| {
                                        child.matches(&column.key, namespace, self.ignore)
                                    })
                                    .collect();
                                self.elements(
                                    &children,
                                    &column.ty,
                                    namespace,
                                    item,
                                    item_namespace,
                                )
                            }
                        };
                        (field.clone(), value)
                    })
                    .chain(
                        self.catalog
                            .response_fields
                            .get(name.as_str())
                            .into_iter()
                            .flatten()
                            .filter_map(|(field, mapping)| {
                                let rusuna::RestResponseField::SoapHeader { name, namespace } =
                                    mapping
                                else {
                                    return None;
                                };
                                let value = self
                                    .header
                                    .and_then(|header| header.child(name, namespace, false))
                                    .filter(|element| !element.nil)
                                    .map_or(Json::Null, |element| {
                                        Json::from(element.text.as_str())
                                    });
                                Some((field.clone(), value))
                            }),
                    )
                    .collect(),
            );
        }
        if name == "JSON" {
            return element.json();
        }
        scalar(name, &element.text)
    }

    fn content(
        &self,
        element: &Element,
        ty: &Type,
        read: impl FnOnce(&Element) -> Option<&str>,
    ) -> Json {
        if element.nil {
            return Json::Null;
        }
        read(element).map_or(Json::Null, |raw| scalar(named(ty), raw))
    }
}

fn redact_json(value: &mut Json, redact: &impl Fn(&str) -> String) {
    match value {
        Json::String(text) => *text = redact(text),
        Json::Array(items) => {
            for item in items {
                redact_json(item, redact);
            }
        }
        Json::Object(object) => {
            *object = std::mem::take(object)
                .into_iter()
                .map(|(key, mut value)| {
                    redact_json(&mut value, redact);
                    (redact(&key), value)
                })
                .collect();
        }
        _ => {}
    }
}

fn scalar(name: &str, raw: &str) -> Json {
    let text = raw.trim();
    if matches!(name, "Int" | "Float" | "Boolean" | "DateTime") && text.is_empty() {
        return Json::Null;
    }
    let invalid = || Json::Object(Default::default());
    match name {
        "Int" => text
            .parse::<i32>()
            .map(Json::from)
            .unwrap_or_else(|_| invalid()),
        "Float" => text
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map_or_else(invalid, Json::from),
        "Boolean" => match text {
            "true" | "1" => Json::Bool(true),
            "false" | "0" => Json::Bool(false),
            _ => invalid(),
        },
        "DateTime" => chrono::DateTime::parse_from_rfc3339(text)
            .map(|_| Json::String(text.into()))
            .unwrap_or_else(|_| invalid()),
        _ => Json::String(raw.into()),
    }
}
