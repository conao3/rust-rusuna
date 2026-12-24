mod sdl;
mod xml;
mod xsd;

use crate::sdl::{field_name, quote, roots, unique, validate};
use percent_encoding::percent_decode_str;
use sdl::Types;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use xml::{Name, Node};
use xsd::{Kind, Member, SchemaDoc, Schemas};

const WSDL: &str = "http://schemas.xmlsoap.org/wsdl/";
const XSD: &str = "http://www.w3.org/2001/XMLSchema";
const SOAP11_ENC: &str = "http://schemas.xmlsoap.org/soap/encoding/";
const SOAP12_ENC: &str = "http://www.w3.org/2003/05/soap-encoding";
const MIME: &str = "http://schemas.xmlsoap.org/wsdl/mime/";

pub fn import_wsdl(
    path: &Path,
    source: &str,
    roles: &[String],
    queries: &[String],
    mutations: &[String],
    port: Option<&str>,
    import_root: Option<&Path>,
) -> Result<String, String> {
    let documents = Documents::load(path, import_root)?;
    let wsdl = Wsdl::new(&documents.definitions)?;
    let port = wsdl.port(port)?;
    let schemas = Schemas::new(&documents.schemas)?;
    let mut types = Types::new(&schemas);
    let mut header = vec![format!(
        "SOAP {} port {}: {}",
        port.version.number(),
        port.name,
        port.address
    )];
    let mut names = BTreeSet::new();
    let mut query = String::new();
    let mut mutation = String::new();
    let mut operations = BTreeSet::new();
    for operation in port.binding.children(WSDL, "operation") {
        let name = operation.required("name")?;
        if !operations.insert(name) {
            header.push(format!("Skipped {name}: overloaded WSDL operation"));
            continue;
        }
        if operation.children.iter().any(|direction| {
            direction
                .children(port.version.namespace(), "header")
                .next()
                .is_some()
        }) {
            header.push(format!(
                "{name} declares SOAP headers. Configure request headers with SoapSource::soap_header."
            ));
        }
        let plan = match wsdl.operation(&port, operation, &schemas) {
            Ok(plan) => plan,
            Err(reason) => {
                header.push(format!("Skipped {name}: {reason}"));
                continue;
            }
        };
        let field = unique(&mut names, field_name(name));
        let render = types.operation(&plan, &field, source, roles);
        match render {
            Ok(render) => {
                if is_query(name, queries, mutations) {
                    query.push_str(&render);
                } else {
                    mutation.push_str(&render);
                }
            }
            Err(reason) => header.push(format!("Skipped {name}: {reason}")),
        }
    }
    let mut output = roots(header, &query, &mutation);
    types.render(&mut output);
    validate(output)
}

fn is_query(name: &str, queries: &[String], mutations: &[String]) -> bool {
    let contains = |names: &[String], value: &str| names.iter().any(|name| name == value);
    if contains(mutations, name) {
        return false;
    }
    if contains(queries, name) {
        return true;
    }
    if contains(mutations, "*") {
        return false;
    }
    if contains(queries, "*") {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "get", "list", "find", "search", "query", "read", "fetch", "check", "count", "is", "has",
        "retrieve", "lookup",
    ];
    PREFIXES.iter().any(|prefix| {
        let Some((start, rest)) = name.split_at_checked(prefix.len()) else {
            return false;
        };
        let mut next = rest.chars();
        start.eq_ignore_ascii_case(prefix)
            && next.next().is_none_or(|ch| {
                ch.is_ascii_digit()
                    || matches!(ch, '_' | '-' | '.')
                    || ch.is_uppercase()
                        && (start.ends_with(|last: char| last.is_lowercase())
                            || next.next().is_some_and(char::is_lowercase))
            })
    })
}

#[derive(Default)]
struct Documents {
    definitions: Vec<Node>,
    schemas: Vec<SchemaDoc>,
    root: PathBuf,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Import {
    Wsdl,
    Schema,
    Include(String),
}

fn resolve_path(root: &Path, path: &Path, location: &str) -> Result<PathBuf, String> {
    let invalid = || {
        format!(
            "{}: import location {location:?} must be a local relative path",
            path.display()
        )
    };
    let location_decoded = percent_decode_str(location)
        .decode_utf8()
        .map_err(|_| invalid())?;
    if location_decoded.is_empty()
        || location_decoded.contains([':', '\\', '?', '#'])
        || Path::new(location_decoded.as_ref()).is_absolute()
    {
        return Err(invalid());
    }
    let resolved = path
        .with_file_name(location_decoded.as_ref())
        .canonicalize()
        .map_err(|error| {
            format!(
                "{}: cannot resolve import {location:?}: {error}",
                path.display()
            )
        })?;
    if !resolved.starts_with(root) {
        return Err(format!(
            "{}: import location {location:?} leaves the import root {}; pass --import-root",
            path.display(),
            root.display()
        ));
    }
    Ok(resolved)
}

impl Documents {
    fn load(path: &Path, import_root: Option<&Path>) -> Result<Self, String> {
        let path = path
            .canonicalize()
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let root = match import_root {
            Some(root) => root
                .canonicalize()
                .map_err(|error| format!("cannot read {}: {error}", root.display()))?,
            None => path.parent().unwrap_or(Path::new("/")).to_path_buf(),
        };
        if !path.starts_with(&root) {
            return Err(format!(
                "{} is outside the import root {}",
                path.display(),
                root.display()
            ));
        }
        let mut documents = Self {
            root,
            ..Self::default()
        };
        let mut pending = VecDeque::from([(path, Import::Wsdl)]);
        let mut seen = BTreeSet::new();
        let mut files = BTreeMap::<PathBuf, Node>::new();
        while let Some((path, kind)) = pending.pop_front() {
            let root = match files.entry(path.clone()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(xml::read(&path)?),
            };
            let kind = match &kind {
                Import::Include(namespace)
                    if root.attr("targetNamespace").unwrap_or("") == namespace =>
                {
                    Import::Schema
                }
                _ => kind,
            };
            if !seen.insert((path.clone(), kind.clone())) {
                continue;
            }
            match kind {
                Import::Wsdl => {
                    if !root.is(WSDL, "definitions") {
                        return Err(format!("{}: expected WSDL 1.1 definitions", path.display()));
                    }
                    for import in root.children(WSDL, "import") {
                        let location = import.required("location")?;
                        pending.push_back((
                            resolve_path(&documents.root, &path, location)?,
                            Import::Wsdl,
                        ));
                    }
                    for schema in root
                        .children(WSDL, "types")
                        .flat_map(|types| types.children(XSD, "schema"))
                    {
                        documents.schema(&path, schema, None, &mut pending)?;
                    }
                    documents.definitions.push(root.clone());
                }
                Import::Schema => documents.schema(&path, root, None, &mut pending)?,
                Import::Include(namespace) => {
                    documents.schema(&path, root, Some(&namespace), &mut pending)?
                }
            }
        }
        Ok(documents)
    }

    fn schema(
        &mut self,
        path: &Path,
        schema: &Node,
        included: Option<&str>,
        pending: &mut VecDeque<(PathBuf, Import)>,
    ) -> Result<(), String> {
        if !schema.is(XSD, "schema") {
            return Err(format!(
                "{}: expected an XML Schema document",
                path.display()
            ));
        }
        let declared = schema.attr("targetNamespace");
        if let (Some(actual), Some(expected)) = (declared, included)
            && actual != expected
        {
            return Err(format!(
                "{}: included schema namespace {actual:?} differs from {expected:?}",
                path.display()
            ));
        }
        let namespace = declared.or(included).unwrap_or("");
        for child in &schema.children {
            if child.is(XSD, "import") {
                if let Some(location) = child.attr("schemaLocation") {
                    pending.push_back((resolve_path(&self.root, path, location)?, Import::Schema));
                }
            } else if child.is(XSD, "include") {
                pending.push_back((
                    resolve_path(&self.root, path, child.required("schemaLocation")?)?,
                    Import::Include(namespace.into()),
                ));
            }
        }
        self.schemas.push(SchemaDoc {
            root: schema.clone(),
            namespace: namespace.into(),
            chameleon: declared.is_none() && !namespace.is_empty(),
        });
        Ok(())
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Version {
    V1_1,
    V1_2,
}

impl Version {
    fn namespace(self) -> &'static str {
        match self {
            Self::V1_1 => "http://schemas.xmlsoap.org/wsdl/soap/",
            Self::V1_2 => "http://schemas.xmlsoap.org/wsdl/soap12/",
        }
    }

    fn number(self) -> &'static str {
        match self {
            Self::V1_1 => "1.1",
            Self::V1_2 => "1.2",
        }
    }
}

struct Port<'a> {
    name: &'a str,
    address: &'a str,
    version: Version,
    binding: &'a Node,
    namespace: String,
}

struct Wsdl<'a> {
    symbols: BTreeMap<(&'a str, Name), &'a Node>,
    definitions: &'a [Node],
}

struct Operation<'a> {
    name: &'a str,
    namespace: String,
    action: &'a str,
    rpc: bool,
    encoded: bool,
    input: Message<'a>,
    output: Message<'a>,
}

#[derive(Default)]
struct Message<'a> {
    parts: Vec<Member<'a>>,
    bare: bool,
    encoded: Option<bool>,
    namespace: Option<&'a str>,
}

struct MessageBinding<'a> {
    operation: &'a Node,
    declaration: &'a Node,
    version: Version,
    rpc: bool,
}

impl<'a> Wsdl<'a> {
    fn new(definitions: &'a [Node]) -> Result<Self, String> {
        let mut symbols = BTreeMap::new();
        for doc in definitions {
            let namespace = doc.attr("targetNamespace").unwrap_or("");
            for node in &doc.children {
                let kind = node.name.local.as_str();
                if node.name.namespace == WSDL && matches!(kind, "binding" | "portType" | "message")
                {
                    let name = Name::new(namespace, node.required("name")?);
                    if symbols.insert((kind, name.clone()), node).is_some() {
                        return Err(format!("duplicate WSDL {kind} {name}"));
                    }
                }
            }
        }
        Ok(Self {
            symbols,
            definitions,
        })
    }

    fn symbol(&self, kind: &'static str, name: Name) -> Result<&'a Node, String> {
        self.symbols
            .get(&(kind, name.clone()))
            .copied()
            .ok_or_else(|| format!("unknown WSDL {kind} {name}"))
    }

    fn port(&self, requested: Option<&str>) -> Result<Port<'a>, String> {
        let mut ports = Vec::new();
        for doc in self.definitions {
            for node in doc
                .children(WSDL, "service")
                .flat_map(|service| service.children(WSDL, "port"))
            {
                let name = node.required("name")?;
                if requested.is_some_and(|requested| requested != name) {
                    continue;
                }
                for version in [Version::V1_1, Version::V1_2] {
                    let Some(address) = node.child(version.namespace(), "address") else {
                        continue;
                    };
                    let binding = node.qname("binding", "")?;
                    let namespace = binding.namespace.clone();
                    ports.push(Port {
                        name,
                        address: address.required("location")?,
                        version,
                        binding: self.symbol("binding", binding)?,
                        namespace,
                    });
                }
            }
        }
        if requested.is_some() && ports.len() > 1 {
            return Err(format!(
                "ambiguous SOAP port {}",
                quote(requested.unwrap_or_default())
            ));
        }
        ports
            .into_iter()
            .min_by_key(|port| port.version)
            .ok_or_else(|| match requested {
                Some(name) => format!("SOAP port {name:?} not found"),
                None => "no SOAP 1.1 or 1.2 port found".into(),
            })
    }

    fn operation(
        &self,
        port: &Port<'a>,
        operation: &'a Node,
        schemas: &Schemas<'a>,
    ) -> Result<Operation<'a>, String> {
        let name = operation.required("name")?;
        let soap = port.version.namespace();
        let binding = port
            .binding
            .child(soap, "binding")
            .ok_or("missing SOAP binding")?;
        let op = operation.child(soap, "operation");
        let style = op.and_then(|op| op.attr("style")).or(binding.attr("style"));
        let rpc = match style.unwrap_or("document") {
            "document" => false,
            "rpc" => true,
            _ => return Err("unsupported SOAP binding style".into()),
        };
        if binding
            .attr("transport")
            .is_some_and(|uri| uri != "http://schemas.xmlsoap.org/soap/http")
        {
            return Err("unsupported SOAP transport".into());
        }
        let port_type = self.symbol("portType", port.binding.qname("type", "")?)?;
        let mut declarations = port_type
            .children(WSDL, "operation")
            .filter(|node| node.attr("name") == Some(name));
        let declaration = declarations.next().ok_or("missing portType operation")?;
        if declarations.next().is_some() {
            return Err("overloaded WSDL operation".into());
        }
        let message = MessageBinding {
            operation,
            declaration,
            version: port.version,
            rpc,
        };
        let input = self.message(&message, "input", name, schemas)?;
        let output = self.message(&message, "output", &format!("{name}Response"), schemas)?;

        if input
            .encoded
            .zip(output.encoded)
            .is_some_and(|(input, output)| input != output)
        {
            return Err("mixed literal and encoded SOAP bodies are unsupported".into());
        }
        Ok(Operation {
            name,
            namespace: input.namespace.unwrap_or(&port.namespace).to_owned(),
            rpc,
            encoded: input.encoded.or(output.encoded).unwrap_or(false),
            action: op.and_then(|op| op.attr("soapAction")).unwrap_or(""),
            input,
            output,
        })
    }

    fn message(
        &self,
        binding: &MessageBinding<'a>,
        direction: &str,
        wrapper: &str,
        schemas: &Schemas<'a>,
    ) -> Result<Message<'a>, String> {
        let soap = binding.version.namespace();
        let Some(message) = binding.declaration.child(WSDL, direction) else {
            return Ok(Message::default());
        };
        let wire = binding
            .operation
            .child(WSDL, direction)
            .ok_or("missing SOAP message binding")?;
        if wire.children.iter().any(|node| node.name.namespace == MIME) {
            return Err("MIME attachments are unsupported".into());
        }
        let body = wire
            .child(soap, "body")
            .ok_or("missing SOAP body binding")?;
        let encoded = match body.attr("use").unwrap_or("literal") {
            "literal" => false,
            "encoded" if binding.rpc => true,
            "encoded" => return Err("encoded SOAP body requires RPC style".into()),
            _ => return Err("unsupported SOAP body use".into()),
        };
        let encoding = match binding.version {
            Version::V1_1 => SOAP11_ENC,
            Version::V1_2 => SOAP12_ENC,
        };
        if encoded
            && body.attr("encodingStyle").is_some_and(|styles| {
                !styles
                    .split_ascii_whitespace()
                    .any(|style| style == encoding)
            })
        {
            return Err("unsupported SOAP encodingStyle".into());
        }
        let message_name = message.qname("message", "")?;
        let headers = wire
            .children(soap, "header")
            .map(|header| Ok((header.qname("message", "")?, header.required("part")?)))
            .collect::<Result<Vec<_>, String>>()?;
        let message = self.symbol("message", message_name.clone())?;
        let declared = message
            .children(WSDL, "part")
            .map(|part| Ok((part.required("name")?, part)))
            .collect::<Result<Vec<_>, String>>()?;
        let mut parts = Vec::new();
        let mut seen = BTreeSet::new();
        let selected = match body.attr("parts") {
            Some(parts) => parts.split_ascii_whitespace().collect(),
            None => declared
                .iter()
                .map(|(part, _)| *part)
                .filter(|part| {
                    !headers.iter().any(|(header_message, header_part)| {
                        header_message == &message_name && part == header_part
                    })
                })
                .collect::<Vec<_>>(),
        };
        for name in selected {
            if !seen.insert(name) {
                return Err(format!("repeated body part {name:?}"));
            }
            let (_, part) = declared
                .iter()
                .find(|(part, _)| *part == name)
                .ok_or_else(|| format!("unknown body part {name:?}"))?;
            if binding.rpc {
                if part.attr("type").is_none() || part.attr("element").is_some() {
                    return Err(format!("RPC part {name:?} requires a type"));
                }
                parts.push(schemas.rpc_part(name, part.qname("type", "")?)?);
                continue;
            }
            if part.attr("element").is_none() {
                return Err(format!(
                    "document/literal part {name:?} requires an element"
                ));
            }
            parts.push(schemas.global_element(&part.qname("element", "")?)?);
        }
        let bare = !headers.is_empty()
            || !matches!(parts.as_slice(), [part] if part.name.local == wrapper
                && part.kind == Kind::Element && !part.nillable);
        Ok(Message {
            parts,
            bare: !binding.rpc && bare,
            encoded: Some(encoded),
            namespace: if binding.rpc {
                body.attr("namespace")
            } else {
                None
            },
        })
    }
}
