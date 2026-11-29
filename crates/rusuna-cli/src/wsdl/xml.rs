use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, PrefixDeclaration, ResolveResult};
use quick_xml::{NsReader, XmlVersion};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

pub(super) const MAX_DEPTH: usize = 128;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Name {
    pub namespace: String,
    pub local: String,
}

impl Name {
    pub fn new(namespace: &str, local: &str) -> Self {
        Self {
            namespace: namespace.into(),
            local: local.into(),
        }
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{{{}}}{}", self.namespace, self.local)
    }
}

#[derive(Clone)]
pub(super) struct Node {
    pub name: Name,
    attributes: BTreeMap<String, String>,
    namespaces: BTreeMap<String, String>,
    pub children: Vec<Self>,
}

impl Node {
    pub fn is(&self, namespace: &str, local: &str) -> bool {
        self.name.namespace == namespace && self.name.local == local
    }

    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attributes.get(key).map(String::as_str)
    }

    pub fn required(&self, key: &str) -> Result<&str, String> {
        self.attr(key)
            .ok_or_else(|| format!("{} requires {key}", self.name))
    }

    pub fn qname(&self, key: &str, fallback: &str) -> Result<Name, String> {
        self.resolve_qname(key, self.required(key)?, fallback)
    }

    pub fn resolve_qname(&self, key: &str, value: &str, fallback: &str) -> Result<Name, String> {
        let value = value.trim();
        let (namespace, local) = match value.split_once(':') {
            Some(("xml", local)) => ("http://www.w3.org/XML/1998/namespace", local),
            Some((prefix, local)) => (
                self.namespaces
                    .get(prefix)
                    .map(String::as_str)
                    .ok_or_else(|| format!("unknown XML prefix in {key}={value:?}"))?,
                local,
            ),
            None => (
                self.namespaces.get("").map_or(fallback, String::as_str),
                value,
            ),
        };
        if !rusuna::valid_xml_name(local) {
            return Err(format!("invalid QName {value:?} in {key}"));
        }
        Ok(Name::new(namespace, local))
    }

    pub fn children(&self, namespace: &str, local: &str) -> impl Iterator<Item = &Self> {
        self.children
            .iter()
            .filter(move |node| node.is(namespace, local))
    }

    pub fn child(&self, namespace: &str, local: &str) -> Option<&Self> {
        self.children(namespace, local).next()
    }
}

fn namespace(resolved: ResolveResult<'_>) -> Result<String, String> {
    match resolved {
        ResolveResult::Bound(namespace) => quick_xml::escape::unescape(namespace.as_ref())
            .map(|value| value.into_owned())
            .map_err(|error| error.to_string()),
        ResolveResult::Unbound => Ok(String::new()),
        ResolveResult::Unknown(prefix) => Err(format!("unknown XML prefix {prefix:?}")),
    }
}

fn element(start: &BytesStart<'_>, resolver: &NamespaceResolver) -> Result<Node, String> {
    let (ns, name) = resolver.resolve_element(start.name());
    let mut node = Node {
        name: Name {
            namespace: namespace(ns)?,
            local: name.as_ref().into(),
        },
        attributes: BTreeMap::new(),
        namespaces: BTreeMap::new(),
        children: Vec::new(),
    };
    for (prefix, ns) in resolver.bindings() {
        let prefix = match prefix {
            PrefixDeclaration::Default => "",
            PrefixDeclaration::Named(prefix) => prefix,
        };
        node.namespaces
            .insert(prefix.into(), namespace(ResolveResult::Bound(ns))?);
    }
    for attr in start.attributes() {
        let attr = attr.map_err(|error| error.to_string())?;
        let value = attr
            .normalized_value(XmlVersion::Implicit1_0)
            .map_err(|error| error.to_string())?;
        if attr.key.as_namespace_binding().is_none() {
            let (ns, name) = resolver.resolve_attribute(attr.key);
            let ns = namespace(ns)?;
            let local = name.as_ref();
            let key = if ns.is_empty() {
                local.to_owned()
            } else {
                format!("{{{ns}}}{local}")
            };
            if node.attributes.insert(key, value.into_owned()).is_some() {
                return Err("duplicate expanded XML attribute".into());
            }
        }
    }
    Ok(node)
}

pub(super) fn read(path: &Path) -> Result<Node, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut reader = NsReader::from_str(&text);
    reader.config_mut().enable_all_checks(true);
    reader.config_mut().expand_empty_elements = true;
    parse(&mut reader).map_err(|error| {
        format!(
            "{} at byte {}: {error}",
            path.display(),
            reader.buffer_position()
        )
    })
}

fn parse(reader: &mut NsReader<&[u8]>) -> Result<Node, String> {
    let mut root = None;
    let mut stack = Vec::<Node>::new();
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(start) if root.is_none() => {
                if stack.len() >= MAX_DEPTH {
                    return Err(format!("XML nesting exceeds {MAX_DEPTH} levels"));
                }
                stack.push(element(&start, reader.resolver())?);
            }
            Event::End(_) => {
                let node = stack.pop().ok_or("unexpected XML end tag")?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(node);
                } else {
                    root = Some(node);
                }
            }
            Event::Text(text) if !stack.is_empty() || text.xml10_content().trim().is_empty() => {}
            Event::CData(_) if !stack.is_empty() => {}
            Event::GeneralRef(reference) if !stack.is_empty() => {
                let resolved = reference
                    .resolve_char_ref()
                    .map_err(|error| error.to_string())?;
                if resolved.is_none()
                    && !matches!(
                        reference.xml10_content().as_ref(),
                        "amp" | "lt" | "gt" | "apos" | "quot"
                    )
                {
                    return Err("unsupported XML entity reference".into());
                }
            }
            Event::Decl(decl)
                if root.is_none()
                    && stack.is_empty()
                    && reader.buffer_position() as usize == decl.len() + 4 => {}
            Event::DocType(_) => return Err("DOCTYPE is forbidden".into()),
            Event::Comment(_) | Event::PI(_) => {}
            Event::Eof if stack.is_empty() => return root.ok_or_else(|| "missing XML root".into()),
            _ => return Err("unexpected XML content".into()),
        }
    }
}
