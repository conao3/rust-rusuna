use super::mtom::{self, UNEXPECTED};
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use http::HeaderMap;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{QName, ResolveResult};
use quick_xml::{NsReader, Reader, XmlVersion};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

pub(super) const XSI: &str = "http://www.w3.org/2001/XMLSchema-instance";
const MAX_DEPTH: usize = 128;
const MAX_NODES: usize = 65_536;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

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

fn decode<'a>(data: &'a [u8], charset: Option<&str>) -> Option<Cow<'a, str>> {
    use encoding_rs::{Encoding, UTF_8, UTF_16BE, UTF_16LE, WINDOWS_1252};

    if let Some((encoding, size)) = Encoding::for_bom(data) {
        return encoding.decode_without_bom_handling_and_without_replacement(&data[size..]);
    }
    match data {
        [0, b'<', ..] => return UTF_16BE.decode_without_bom_handling_and_without_replacement(data),
        [b'<', 0, ..] => return UTF_16LE.decode_without_bom_handling_and_without_replacement(data),
        _ => {}
    }
    let mut reader = Reader::from_reader(data);
    let declaration = match reader.read_event() {
        Ok(Event::Decl(declaration)) => declaration
            .encoding()
            .transpose()
            .ok()?
            .map(Cow::into_owned),
        _ => None,
    };
    let encoding = charset.or(declaration.as_deref()).unwrap_or("utf-8");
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
    namespace: Arc<str>,
    attributes: Vec<Attribute>,
    nil: bool,
    array: bool,
    children: Vec<Self>,
    text: String,
}

#[derive(Clone)]
struct Attribute {
    name: String,
    namespace: Arc<str>,
    value: String,
}

impl Element {
    fn new(
        start: &BytesStart<'_>,
        reader: &NsReader<&[u8]>,
        namespaces: &mut HashSet<Arc<str>>,
        text_bytes: &mut usize,
    ) -> Option<Self> {
        let (ns, name) = reader.resolver().resolve_element(start.name());
        let ns = namespace(ns, namespaces, text_bytes)?;
        let is_encoding = |uri: &str| {
            [SoapVersion::V1_1, SoapVersion::V1_2]
                .into_iter()
                .any(|version| uri == version.encoding().1)
        };
        let mut element = Self {
            name: name.as_ref().to_owned(),
            array: name.as_ref() == "Array" && is_encoding(ns.as_ref()),
            namespace: ns,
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
            let ns = namespace(ns, namespaces, text_bytes)?;
            let name = name.as_ref();
            charge_text(text_bytes, name.len().saturating_add(value.len()))?;
            element.nil |=
                ns.as_ref() == XSI && name == "nil" && matches!(value.trim(), "true" | "1");
            if ns.as_ref() == XSI && name == "type" {
                let (uri, local) = reader.resolver().resolve_element(QName(value.trim()));
                element.array |= local.as_ref() == "Array"
                    && namespace(uri, namespaces, text_bytes)
                        .is_some_and(|uri| is_encoding(uri.as_ref()));
            }
            element.array |=
                is_encoding(ns.as_ref()) && matches!(name, "arrayType" | "itemType" | "arraySize");
            element.attributes.push(Attribute {
                name: name.to_owned(),
                namespace: ns,
                value: value.into_owned(),
            });
        }
        Some(element)
    }

    fn matches(&self, name: &str, namespace: &str, ignore: bool) -> bool {
        self.name == name && (ignore || self.namespace.as_ref() == namespace)
    }

    fn attribute(&self, name: &str, namespace: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| attribute.name == name && attribute.namespace.as_ref() == namespace)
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

fn charge_text(remaining: &mut usize, bytes: usize) -> Option<()> {
    *remaining = remaining.checked_sub(bytes)?;
    Some(())
}

fn intern_namespace(
    uri: &str,
    namespaces: &mut HashSet<Arc<str>>,
    text_bytes: &mut usize,
) -> Option<Arc<str>> {
    if let Some(existing) = namespaces.get(uri) {
        return Some(existing.clone());
    }
    charge_text(text_bytes, uri.len())?;
    let shared: Arc<str> = Arc::from(uri);
    namespaces.insert(shared.clone());
    Some(shared)
}

fn namespace(
    resolved: ResolveResult<'_>,
    namespaces: &mut HashSet<Arc<str>>,
    text_bytes: &mut usize,
) -> Option<Arc<str>> {
    match resolved {
        ResolveResult::Unbound => intern_namespace("", namespaces, text_bytes),
        ResolveResult::Bound(uri) => {
            let uri = quick_xml::escape::unescape(uri.as_ref()).ok()?;
            uri.chars()
                .all(xml_char)
                .then(|| intern_namespace(uri.as_ref(), namespaces, text_bytes))?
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
    let mut namespaces = HashSet::new();
    let mut nodes_left = MAX_NODES;
    let mut text_bytes = MAX_TEXT_BYTES;
    loop {
        match reader.read_event().ok()? {
            Event::Start(start) if stack.len() < MAX_DEPTH && root.is_none() => {
                nodes_left = nodes_left.checked_sub(1)?;
                stack.push(Element::new(
                    &start,
                    &reader,
                    &mut namespaces,
                    &mut text_bytes,
                )?);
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
                    charge_text(&mut text_bytes, text.len())?;
                    element.text.push_str(&text);
                } else if !text
                    .bytes()
                    .all(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
                {
                    return None;
                }
            }
            Event::CData(text) => {
                let text = text.xml10_content();
                charge_text(&mut text_bytes, text.len())?;
                stack.last_mut()?.text.push_str(&text);
            }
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
                if !xml_char(value) {
                    return None;
                }
                charge_text(&mut text_bytes, value.len_utf8())?;
                stack.last_mut()?.text.push(value);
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
    pub(crate) fn parse(
        bytes: &[u8],
        headers: &HeaderMap,
        limit: usize,
    ) -> Result<Self, &'static str> {
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok());
        let mtom = content_type
            .filter(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("multipart/related")
            })
            .map(|value| mtom::Package::parse(bytes, value).ok_or(UNEXPECTED))
            .transpose()?;
        if bytes.is_empty() && mtom.is_none() {
            return Err("empty");
        }
        let plain_type = content_type.and_then(|value| value.parse::<mime::Mime>().ok());
        let charset = match &mtom {
            Some(package) => package.charset.as_deref(),
            None => plain_type
                .as_ref()
                .and_then(|value| value.get_param(mime::CHARSET))
                .map(|value| value.as_str()),
        };
        let payload = mtom.as_ref().map_or(bytes, |package| package.xml.as_ref());
        let text = decode(payload, charset).ok_or(UNEXPECTED)?;
        let mut remaining = if mtom.is_some() {
            limit.checked_sub(text.len()).ok_or("too-large")?
        } else {
            0
        };
        let mut root = parse(&text).ok_or(UNEXPECTED)?;
        let version = [SoapVersion::V1_1, SoapVersion::V1_2]
            .into_iter()
            .find(|version| root.matches("Envelope", version.namespace(), false))
            .ok_or(UNEXPECTED)?;
        if let Some(package) = &mtom {
            let expected = match version {
                SoapVersion::V1_1 => "text/xml",
                SoapVersion::V1_2 => "application/soap+xml",
            };
            if package
                .soap_type
                .as_deref()
                .is_some_and(|kind| kind != expected)
            {
                return Err(UNEXPECTED);
            }
            include_attachments(&mut root, package, &mut remaining)?;
        }
        let mut body = None;
        let mut header = None;
        for child in root.children {
            if child.matches("Body", version.namespace(), false) {
                if body.replace(child).is_some() {
                    return Err(UNEXPECTED);
                }
            } else if header.is_none() && child.matches("Header", version.namespace(), false) {
                header = Some(child);
            }
        }
        Ok(Self {
            version,
            body: body.ok_or(UNEXPECTED)?,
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
        limit: usize,
    ) -> async_graphql::Result<Projected> {
        let super::Projection {
            field,
            output,
            mapping,
            catalog,
            body,
            cursor,
        } = options;
        let expanded;
        let envelope_body = if field.encoded {
            expanded = expand_encoded(&self.body, self.version, limit)
                .ok_or_else(|| failure(UNEXPECTED))?;
            expanded.as_ref().unwrap_or(&self.body)
        } else {
            &self.body
        };
        if let Some(fault) = envelope_body.child("Fault", self.version.namespace(), false) {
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
            envelope_body
        } else {
            let exact = envelope_body.child(&field.response, response_ns, ignore);
            let wrapper = if exact.is_none() && field.rpc && field.response_namespace.is_none() {
                let mut candidates = envelope_body
                    .children
                    .iter()
                    .filter(|child| child.name == field.response);
                let first = candidates.next();
                first.filter(|_| candidates.next().is_none())
            } else {
                exact
            };
            wrapper.ok_or_else(|| failure(UNEXPECTED))?
        };
        let children_ns = if field.qualified { response_ns } else { "" };
        let projection = Projection {
            catalog,
            ignore,
            header: self.header.as_ref(),
            encoded: field.encoded,
            rpc_wrapper: field.rpc.then_some(response),
        };
        let (namespace, item, item_namespace) = if field.response_attribute.is_some() {
            (children_ns, None, children_ns)
        } else {
            projection.mapping(output, mapping, children_ns)
        };
        let matches: Vec<_> = if let Some((name, path)) = field.result.split_last() {
            let part_ns = if field.rpc && path.is_empty() {
                ""
            } else {
                namespace
            };
            projection
                .follow(response, path, children_ns)
                .into_iter()
                .flat_map(|parent| parent.children.iter())
                .filter(|child| child.matches(name, part_ns, ignore))
                .collect()
        } else {
            vec![response]
        };
        let item = projection.items(&matches, item, field.rpc && field.result.len() == 1);
        if let (Some(rule), Some(result)) = (&field.null_when, matches.first())
            && projection
                .follow(result, &rule.path, namespace)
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
            .and_then(|path| projection.follow(response, path, children_ns))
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
    encoded: bool,
    rpc_wrapper: Option<&'a Element>,
}

#[derive(Clone, Copy)]
enum Items<'a> {
    Named(&'a str),
    Encoded,
}

impl<'a> Projection<'a> {
    fn is_rpc_wrapper(&self, element: &Element) -> bool {
        self.rpc_wrapper
            .is_some_and(|wrapper| std::ptr::eq(wrapper, element))
    }

    fn items<'b>(
        &self,
        elems: &[&Element],
        item: Option<&'b str>,
        rpc_part: bool,
    ) -> Option<Items<'b>> {
        if self.encoded
            && elems
                .first()
                .is_some_and(|wrapper| wrapper.array || (rpc_part && wrapper.nil))
        {
            Some(Items::Encoded)
        } else {
            item.map(Items::Named)
        }
    }

    fn part_namespace<'b>(&self, element: &Element, namespace: &'b str) -> &'b str {
        if self.is_rpc_wrapper(element) {
            ""
        } else {
            namespace
        }
    }

    fn follow<'b>(
        &self,
        element: &'b Element,
        path: &[String],
        namespace: &str,
    ) -> Option<&'b Element> {
        if let Some((name, path)) = path.split_first() {
            element
                .child(name, self.part_namespace(element, namespace), self.ignore)?
                .follow(path, namespace, self.ignore)
        } else {
            Some(element)
        }
    }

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
        item: Items<'b>,
        namespace: &'b str,
    ) -> impl Iterator<Item = &'b Element> {
        let ignore = self.ignore;
        elems
            .first()
            .copied()
            .into_iter()
            .flat_map(|wrapper| &wrapper.children)
            .filter(move |child| match item {
                Items::Named(item) => child.matches(item, namespace, ignore),
                Items::Encoded => true,
            })
    }

    fn elements(
        &self,
        elems: &[&Element],
        ty: &Type,
        namespace: &str,
        item: Option<Items<'_>>,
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
                        .filter(|child| {
                            (self.encoded && element.array)
                                || child.matches(&element.name, namespace, self.ignore)
                        })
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
                                        child.matches(
                                            &column.key,
                                            self.part_namespace(element, namespace),
                                            self.ignore,
                                        )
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
                                        child.matches(
                                            &column.key,
                                            self.part_namespace(element, namespace),
                                            self.ignore,
                                        )
                                    })
                                    .collect();
                                self.elements(
                                    &children,
                                    &column.ty,
                                    namespace,
                                    self.items(&children, item, self.is_rpc_wrapper(element)),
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

fn include_attachments(
    element: &mut Element,
    package: &mtom::Package<'_>,
    remaining: &mut usize,
) -> Result<(), &'static str> {
    if element.matches("Include", mtom::XOP, false) {
        return Err(UNEXPECTED);
    }
    if let Some(include) = element.child("Include", mtom::XOP, false) {
        if element.children.len() != 1
            || !element.text.is_empty()
            || element.nil
            || !include.children.is_empty()
            || !include.text.is_empty()
        {
            return Err(UNEXPECTED);
        }
        let payload = include
            .attribute("href", "")
            .and_then(|href| package.attachment(href))
            .ok_or(UNEXPECTED)?;
        let size = base64::encoded_len(payload.len(), true).ok_or("too-large")?;
        *remaining = remaining.checked_sub(size).ok_or("too-large")?;
        element.text = STANDARD.encode(payload);
        element.children.clear();
    } else {
        for child in &mut element.children {
            include_attachments(child, package, remaining)?;
        }
    }
    Ok(())
}

const MAX_EXPANDED_NODES: usize = 65_536;

struct References<'a> {
    ids: BTreeMap<&'a str, &'a Element>,
    namespace: &'static str,
    reference: &'static str,
    local_uri: bool,
    has_references: bool,
}

fn expand_encoded(body: &Element, version: SoapVersion, limit: usize) -> Option<Option<Element>> {
    let (namespace, reference, local_uri) = match version {
        SoapVersion::V1_1 => ("", "href", true),
        SoapVersion::V1_2 => (version.encoding().1, "ref", false),
    };
    let mut references = References {
        ids: BTreeMap::new(),
        namespace,
        reference,
        local_uri,
        has_references: false,
    };
    references.index(body)?;
    if !references.has_references && references.ids.is_empty() {
        return Some(None);
    }
    let mut expansion = Expansion {
        references,
        active: BTreeSet::new(),
        nodes: MAX_EXPANDED_NODES,
        bytes: limit,
    };
    Some(Some(expansion.element(
        body,
        &body.name,
        body.namespace.clone(),
        0,
    )?))
}

impl<'a> References<'a> {
    fn index(&mut self, element: &'a Element) -> Option<()> {
        self.has_references |= element.attribute(self.reference, self.namespace).is_some();
        if let Some(id) = element.attribute("id", self.namespace) {
            let id = id.trim();
            if !rusuna::valid_xml_name(id) || self.ids.insert(id, element).is_some() {
                return None;
            }
        }
        for child in &element.children {
            self.index(child)?;
        }
        Some(())
    }
}

struct Expansion<'a> {
    references: References<'a>,
    active: BTreeSet<&'a str>,
    nodes: usize,
    bytes: usize,
}

impl<'a> Expansion<'a> {
    fn element(
        &mut self,
        source: &'a Element,
        name: &str,
        namespace: Arc<str>,
        depth: usize,
    ) -> Option<Element> {
        if depth >= MAX_DEPTH {
            return None;
        }
        self.nodes = self.nodes.checked_sub(1)?;
        if let Some(reference) =
            source.attribute(self.references.reference, self.references.namespace)
        {
            let reference = reference.trim();
            let id = if self.references.local_uri {
                reference.strip_prefix('#')?
            } else {
                reference
            };
            if source.nil
                || !source.children.is_empty()
                || !source.text.trim().is_empty()
                || !self.active.insert(id)
            {
                return None;
            }
            let element = self.element(self.references.ids.get(id)?, name, namespace, depth + 1)?;
            self.active.remove(id);
            return Some(element);
        }
        let attributes = source.attributes.iter().filter(|attr| {
            attr.namespace.as_ref() != self.references.namespace
                || (attr.name != "id" && attr.name != self.references.reference)
        });
        let bytes = name.len()
            + namespace.len()
            + source.text.len()
            + attributes
                .clone()
                .map(|attr| attr.name.len() + attr.namespace.len() + attr.value.len())
                .sum::<usize>();
        self.bytes = self.bytes.checked_sub(bytes)?;
        let attributes = attributes.cloned().collect();
        let children = source
            .children
            .iter()
            .map(|child| self.element(child, &child.name, child.namespace.clone(), depth + 1))
            .collect::<Option<_>>()?;
        Some(Element {
            name: name.to_owned(),
            namespace,
            attributes,
            nil: source.nil,
            array: source.array,
            children,
            text: source.text.clone(),
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_interns_namespaces_and_bounds_nodes() {
        let ns = format!("http://example.com/{}", "a".repeat(64));
        let ok_xml = format!("<root xmlns=\"{ns}\"><a/><a/><a/></root>");
        let parsed = parse(&ok_xml).unwrap();
        assert_eq!(parsed.children.len(), 3);
        assert!(Arc::ptr_eq(
            &parsed.namespace,
            &parsed.children[0].namespace
        ));

        let mut too_many = format!("<root xmlns=\"{ns}\">");
        for _ in 0..=MAX_NODES {
            too_many.push_str("<e/>");
        }
        too_many.push_str("</root>");
        assert!(parse(&too_many).is_none());
    }
}
