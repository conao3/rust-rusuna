use super::xml::{MAX_DEPTH, Name, Node};
use super::{SOAP11_ENC, SOAP12_ENC, WSDL, XSD};
use crate::sdl::valid_name;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct SchemaDoc {
    pub root: Node,
    pub namespace: String,
    pub chameleon: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Decl<'a> {
    pub node: &'a Node,
    pub schema: &'a SchemaDoc,
}

impl<'a> Decl<'a> {
    fn qname(self, key: &str) -> Result<Name, String> {
        let fallback = if self.schema.chameleon {
            &self.schema.namespace
        } else {
            ""
        };
        self.node.qname(key, fallback)
    }

    fn at(self, node: &'a Node) -> Self {
        Decl {
            node,
            schema: self.schema,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Type<'a> {
    Scalar(&'static str),
    Declared(Decl<'a>),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Kind {
    Element,
    Attribute,
    Text,
    Any,
}

#[derive(Clone)]
pub(super) struct Member<'a> {
    pub name: Name,
    pub ty: Type<'a>,
    pub xsi_type: Option<Name>,
    pub kind: Kind,
    pub optional: bool,
    pub repeated: bool,
    pub nillable: bool,
    pub default: Option<&'a str>,
}

#[derive(Clone, Copy, Default)]
struct Occurs {
    optional: bool,
    repeated: bool,
    prohibited: bool,
    choice: bool,
}

impl Occurs {
    fn with(self, node: &Node) -> Result<Self, String> {
        let min = node.attr("minOccurs").unwrap_or("1");
        let max = node.attr("maxOccurs").unwrap_or("1");
        let count = |count: &str| {
            let count = count.trim().strip_prefix('+').unwrap_or(count.trim());
            if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid occurrence count {count:?}"));
            }
            Ok(match count.trim_start_matches('0') {
                "" => 0,
                "1" => 1,
                _ => 2,
            })
        };
        let min = count(min)?;
        let max = if max.trim() == "unbounded" {
            2
        } else {
            count(max)?
        };
        Ok(Self {
            optional: self.optional || min == 0,
            repeated: self.repeated || max > 1,
            prohibited: self.prohibited || max == 0,
            choice: self.choice,
        })
    }
}

pub(super) struct Schemas<'a> {
    definitions: BTreeMap<(&'a str, Name), Decl<'a>>,
}

pub(super) enum Simple<'a> {
    Scalar(&'static str),
    Enum(Decl<'a>, Vec<&'a str>),
}

impl<'a> Schemas<'a> {
    pub fn new(documents: &'a [SchemaDoc]) -> Result<Self, String> {
        let mut definitions = BTreeMap::new();
        for schema in documents {
            for node in &schema.root.children {
                if node.name.namespace != XSD {
                    continue;
                }
                let kind = match node.name.local.as_str() {
                    "complexType" | "simpleType" => "type",
                    "element" | "attribute" | "group" | "attributeGroup" => {
                        node.name.local.as_str()
                    }
                    _ => continue,
                };
                let name = Name::new(&schema.namespace, node.required("name")?);
                if definitions
                    .insert((kind, name.clone()), Decl { node, schema })
                    .is_some()
                {
                    return Err(format!("duplicate XSD {kind} {name}"));
                }
            }
        }
        Ok(Self { definitions })
    }

    fn definition(&self, kind: &'static str, name: &Name) -> Result<Decl<'a>, String> {
        self.definitions
            .get(&(kind, name.clone()))
            .copied()
            .ok_or_else(|| format!("unknown XSD {kind} {name}"))
    }

    fn type_ref(&self, name: &Name) -> Result<Type<'a>, String> {
        if name.namespace == XSD {
            return Ok(Type::Scalar(match name.local.as_str() {
                "int" | "short" | "byte" | "unsignedShort" | "unsignedByte" => "Int",
                "float" | "double" | "decimal" => "Float",
                "boolean" => "Boolean",
                "anyType" => "JSON",
                _ => "String",
            }));
        }
        self.definition("type", name).map(Type::Declared)
    }

    pub fn rpc_part(&self, name: &str, ty: Name) -> Result<Member<'a>, String> {
        Ok(Member {
            name: Name::new("", name),
            ty: self.type_ref(&ty)?,
            xsi_type: Some(ty),
            kind: Kind::Element,
            optional: false,
            repeated: false,
            nillable: false,
            default: None,
        })
    }

    pub fn encoded_array(&self, ty: Type<'a>) -> Result<Option<(Type<'a>, Name)>, String> {
        let Type::Declared(decl) = ty else {
            return Ok(None);
        };
        let Some(restriction) = decl
            .node
            .child(XSD, "complexContent")
            .and_then(|content| content.child(XSD, "restriction"))
        else {
            return Ok(None);
        };
        let base = decl.at(restriction).qname("base")?;
        if !matches!(base.namespace.as_str(), SOAP11_ENC | SOAP12_ENC) || base.local != "Array" {
            return Ok(None);
        }
        let key = format!("{{{WSDL}}}arrayType");
        let mut attributes = restriction
            .children(XSD, "attribute")
            .filter_map(|attribute| attribute.attr(&key).map(|value| (attribute, value)));
        let (attribute, value) = attributes
            .next()
            .ok_or("SOAP encoded Array requires wsdl:arrayType")?;
        let array = || format!("unsupported SOAP encoded array type {value:?}");
        let (name, dimensions) = value.trim().split_once('[').ok_or_else(array)?;
        let length = dimensions.strip_suffix(']').ok_or_else(array)?;
        if attributes.next().is_some() || !length.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(array());
        }
        let name = attribute.resolve_qname(&key, name, "")?;
        Ok(Some((self.type_ref(&name)?, name)))
    }

    pub fn global_element(&self, name: &Name) -> Result<Member<'a>, String> {
        self.member(
            self.definition("element", name)?,
            true,
            Occurs::default(),
            Kind::Element,
        )
    }

    fn member(
        &self,
        decl: Decl<'a>,
        global: bool,
        occurs: Occurs,
        kind: Kind,
    ) -> Result<Member<'a>, String> {
        let (local, mode) = match kind {
            Kind::Element => ("element", "elementFormDefault"),
            Kind::Attribute => ("attribute", "attributeFormDefault"),
            _ => unreachable!(),
        };
        let reference = decl
            .node
            .attr("ref")
            .map(|_| decl.qname("ref"))
            .transpose()?;
        let qualified = global
            || decl
                .node
                .attr("form")
                .or_else(|| decl.schema.root.attr(mode))
                == Some("qualified");
        let (name, target) = match reference {
            Some(name) => {
                let target = self.definition(local, &name)?;
                (name, target)
            }
            None => (
                Name::new(
                    if qualified {
                        &decl.schema.namespace
                    } else {
                        ""
                    },
                    decl.node.required("name")?,
                ),
                decl,
            ),
        };
        if kind == Kind::Element && yes(target.node.attr("abstract")) {
            return Err(format!("abstract XSD element {name} requires substitution"));
        }
        let xsi_type = target
            .node
            .attr("type")
            .map(|_| target.qname("type"))
            .transpose()?;
        let ty = if let Some(name) = &xsi_type {
            self.type_ref(name)?
        } else if let Some(inline) = target
            .node
            .children
            .iter()
            .find(|node| node.is(XSD, "complexType") || node.is(XSD, "simpleType"))
        {
            Type::Declared(target.at(inline))
        } else if kind == Kind::Attribute {
            Type::Scalar("String")
        } else {
            Type::Scalar("JSON")
        };
        Ok(Member {
            name,
            ty,
            xsi_type,
            kind,
            optional: if kind == Kind::Attribute {
                decl.node.attr("use") != Some("required")
            } else {
                occurs.optional
            },
            repeated: occurs.repeated,
            nillable: yes(target.node.attr("nillable")),
            default: if occurs.choice {
                None
            } else {
                decl.node
                    .attr("default")
                    .or_else(|| decl.node.attr("fixed"))
                    .or_else(|| target.node.attr("default"))
                    .or_else(|| target.node.attr("fixed"))
            },
        })
    }

    pub fn simple(&self, mut ty: Type<'a>) -> Result<Simple<'a>, String> {
        for _ in 0..MAX_DEPTH {
            let decl = match ty {
                Type::Scalar(name) => return Ok(Simple::Scalar(name)),
                Type::Declared(decl) => decl,
            };
            if !decl.node.is(XSD, "simpleType") {
                return Err("expected an XSD simple type".into());
            }
            let Some(restriction) = decl.node.child(XSD, "restriction") else {
                return Ok(Simple::Scalar("String"));
            };
            let mut seen = BTreeSet::new();
            let mut values = Vec::new();
            for entry in restriction.children(XSD, "enumeration") {
                let value = entry.required("value")?;
                if !valid_name(value) || matches!(value, "true" | "false" | "null") {
                    return Ok(Simple::Scalar("String"));
                }
                if seen.insert(value) {
                    values.push(value);
                }
            }
            if !values.is_empty() {
                return Ok(Simple::Enum(decl, values));
            }
            ty = if restriction.attr("base").is_some() {
                self.type_ref(&decl.at(restriction).qname("base")?)?
            } else if let Some(inline) = restriction.child(XSD, "simpleType") {
                Type::Declared(decl.at(inline))
            } else {
                return Err("XSD simple type restriction requires a base".into());
            };
        }
        Err("cyclic or excessively nested XSD simple type".into())
    }

    pub fn members(&self, decl: Decl<'a>) -> Result<Vec<Member<'a>>, String> {
        if yes(decl.node.attr("abstract")) {
            return Err("abstract XSD complex type requires xsi:type".into());
        }
        let mut members = Vec::new();
        self.collect(decl, Occurs::default(), &mut members, 0)?;
        Ok(members)
    }

    fn collect(
        &self,
        decl: Decl<'a>,
        occurs: Occurs,
        members: &mut Vec<Member<'a>>,
        depth: usize,
    ) -> Result<(), String> {
        let mut active = BTreeSet::new();
        self.collect_inner(decl, occurs, members, depth, &mut active)
    }

    fn collect_inner(
        &self,
        decl: Decl<'a>,
        occurs: Occurs,
        members: &mut Vec<Member<'a>>,
        depth: usize,
        active: &mut BTreeSet<(usize, &'static str, Name)>,
    ) -> Result<(), String> {
        const MAX_MEMBERS: usize = 4_096;
        if depth >= MAX_DEPTH {
            return Err("cyclic or excessively nested XSD group or extension".into());
        }
        if members.len() > MAX_MEMBERS {
            return Err("XSD group expansion exceeded member limit".into());
        }
        for node in decl
            .node
            .children
            .iter()
            .filter(|node| node.name.namespace == XSD)
        {
            let child = decl.at(node);
            match node.name.local.as_str() {
                "element" => {
                    let occurs = occurs.with(node)?;
                    if !occurs.prohibited {
                        if members.len() >= MAX_MEMBERS {
                            return Err("XSD group expansion exceeded member limit".into());
                        }
                        members.push(self.member(child, false, occurs, Kind::Element)?);
                    }
                }
                "attribute" => {
                    if node.attr("use") == Some("prohibited") {
                        let prohibited =
                            self.member(child, false, Occurs::default(), Kind::Attribute)?;
                        members.retain(|member| {
                            member.kind != Kind::Attribute || member.name != prohibited.name
                        });
                    } else {
                        let attribute =
                            self.member(child, false, Occurs::default(), Kind::Attribute)?;
                        if let Some(existing) = members.iter_mut().find(|member| {
                            member.kind == Kind::Attribute && member.name == attribute.name
                        }) {
                            *existing = attribute;
                        } else {
                            if members.len() >= MAX_MEMBERS {
                                return Err("XSD group expansion exceeded member limit".into());
                            }
                            members.push(attribute);
                        }
                    }
                }
                "any" => {
                    let occurs = occurs.with(node)?;
                    if !occurs.prohibited {
                        if members.len() >= MAX_MEMBERS {
                            return Err("XSD group expansion exceeded member limit".into());
                        }
                        members.push(Member {
                            name: Name::new("", "any"),
                            ty: Type::Scalar("JSON"),
                            xsi_type: None,
                            kind: Kind::Any,
                            optional: true,
                            repeated: false,
                            nillable: false,
                            default: None,
                        });
                    }
                }
                "all" | "sequence" | "choice" => {
                    let mut occurs = occurs.with(node)?;
                    occurs.choice |= node.name.local == "choice";
                    occurs.optional |= occurs.choice;
                    if !occurs.prohibited {
                        self.collect_inner(child, occurs, members, depth + 1, active)?;
                    }
                }
                "group" | "attributeGroup" => {
                    let kind = if node.name.local == "group" {
                        "group"
                    } else {
                        "attributeGroup"
                    };
                    let qname = child.qname("ref")?;
                    let group = self.definition(kind, &qname)?;
                    let occurs = occurs.with(node)?;
                    if !occurs.prohibited {
                        let key = (std::ptr::from_ref(group.schema) as usize, kind, qname);
                        if !active.insert(key.clone()) {
                            return Err("cyclic XSD group reference".into());
                        }
                        let res = self.collect_inner(group, occurs, members, depth + 1, active);
                        active.remove(&key);
                        res?;
                    }
                }
                "simpleContent" | "complexContent" => {
                    let extension = node.child(XSD, "extension");
                    let content = extension
                        .or_else(|| node.child(XSD, "restriction"))
                        .ok_or("XSD content requires an extension or restriction")?;
                    let content = decl.at(content);
                    let base = self.type_ref(&content.qname("base")?)?;
                    let simple = node.name.local == "simpleContent";
                    match base {
                        Type::Declared(base)
                            if base.node.is(XSD, "complexType")
                                && (simple || extension.is_some()) =>
                        {
                            self.collect_inner(base, occurs, members, depth + 1, active)?;
                        }
                        _ if simple => members.push(Member {
                            name: Name::new("", "value"),
                            ty: base,
                            xsi_type: None,
                            kind: Kind::Text,
                            optional: false,
                            repeated: false,
                            nillable: false,
                            default: None,
                        }),
                        _ => {}
                    }
                    self.collect_inner(content, occurs, members, depth + 1, active)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn yes(value: Option<&str>) -> bool {
    matches!(value, Some("true" | "1"))
}
