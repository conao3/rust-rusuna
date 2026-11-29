use super::Operation;
use super::xml::{MAX_DEPTH, Node};
use super::xsd::{Decl, Kind, Member, SchemaDoc, Schemas, Simple, Type};
use crate::sdl::{
    Direction, column, field_name, quote, reserved_names, strings, type_name, unique, valid_name,
};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::ptr::from_ref;

#[derive(Clone, Eq, Hash, PartialEq)]
struct Definition {
    node: *const Node,
    schema: *const SchemaDoc,
    direction: Direction,
    namespace: String,
    encoded: bool,
}

impl Definition {
    fn new(decl: Decl<'_>, direction: Direction, namespace: &str, encoded: bool) -> Self {
        Self {
            node: from_ref(decl.node),
            schema: from_ref(decl.schema),
            direction,
            namespace: namespace.into(),
            encoded,
        }
    }
}

pub(super) struct Types<'a> {
    schemas: &'a Schemas<'a>,
    names: BTreeSet<String>,
    generated: HashMap<Definition, String>,
    definitions: Vec<String>,
    new_keys: Vec<Definition>,
    new_names: Vec<String>,
    json: bool,
    encoded: bool,
}

struct Field {
    ty: String,
    mapping: String,
    default: String,
}

impl<'a> Types<'a> {
    pub fn new(schemas: &'a Schemas<'a>) -> Self {
        Self {
            schemas,
            names: reserved_names(),
            generated: HashMap::new(),
            definitions: Vec::new(),
            new_keys: Vec::new(),
            new_names: Vec::new(),
            json: false,
            encoded: false,
        }
    }

    pub fn operation(
        &mut self,
        operation: &Operation<'a>,
        name: &str,
        source: &str,
        roles: &[String],
    ) -> Result<String, String> {
        let json = self.json;
        let definitions = self.definitions.len();
        self.encoded = operation.encoded;
        let result = self.root_field(operation, name, source, roles);
        if result.is_err() {
            self.json = json;
            self.definitions.truncate(definitions);
            for key in self.new_keys.drain(..) {
                self.generated.remove(&key);
            }
            for name in self.new_names.drain(..) {
                self.names.remove(&name);
            }
        } else {
            self.new_keys.clear();
            self.new_names.clear();
        }
        result
    }

    fn root_field(
        &mut self,
        operation: &Operation<'a>,
        name: &str,
        source: &str,
        roles: &[String],
    ) -> Result<String, String> {
        let stem = type_name(name);
        let mut request = operation.name;
        let mut namespace = operation.namespace.as_str();
        let mut request_bare = !operation.rpc;
        let inputs = if !operation.rpc
            && let [part] = operation.input.parts.as_slice()
            && !operation.input.bare
            && let Some(members) = self.complex_members(part.ty)?
        {
            request = &part.name.local;
            namespace = &part.name.namespace;
            request_bare = false;
            members
        } else {
            operation.input.parts.clone()
        };
        let arguments = self.members(
            &inputs,
            &stem,
            Direction::Input,
            if operation.rpc { "" } else { namespace },
            0,
        )?;
        let arguments = if arguments.is_empty() {
            String::new()
        } else {
            format!("({})", arguments.join(", "))
        };

        let mut directive = format!(
            "source: {}, operation: {}, namespace: {}",
            quote(source),
            quote(request),
            quote(namespace)
        );
        if !operation.action.is_empty() {
            write!(directive, ", action: {}", quote(operation.action)).unwrap();
        }
        if request_bare {
            directive.push_str(", request_bare: true");
        }
        let output = if operation.rpc {
            directive.push_str(", style: RPC, elements: UNQUALIFIED");
            if operation.encoded {
                directive.push_str(", encoded: true");
            }
            if let Some(response_namespace) = operation.output.namespace
                && response_namespace != namespace
            {
                write!(
                    directive,
                    ", response_namespace: {}",
                    quote(response_namespace)
                )
                .unwrap();
            }
            match operation.output.parts.as_slice() {
                [] => {
                    directive.push_str(", response_empty: true");
                    self.json()
                }
                [part] => {
                    write!(
                        directive,
                        ", result: {}",
                        strings([part.name.local.as_str()])
                    )
                    .unwrap();
                    self.field(part, &format!("{stem}Result"), Direction::Output, "", 0)?
                }
                parts => {
                    let name = self.allocate(format!("{stem}Response"));
                    let members = self.members(parts, &name, Direction::Output, "", 0)?;
                    self.object(&name, Direction::Output, &members);
                    Field {
                        ty: format!("{name}!"),
                        mapping: String::new(),
                        default: String::new(),
                    }
                }
            }
        } else {
            match operation.output.parts.as_slice() {
                [] => {
                    directive.push_str(", response_empty: true");
                    self.json()
                }
                [part] if operation.output.bare => {
                    if self.complex_members(part.ty)?.is_some_and(|f| f.is_empty()) {
                        directive.push_str(", response_empty: true");
                        self.json()
                    } else {
                        directive.push_str(", response_bare: true");
                        write!(
                            directive,
                            ", result: {}",
                            strings([part.name.local.as_str()])
                        )
                        .unwrap();
                        self.field(
                            part,
                            &format!("{stem}Response"),
                            Direction::Output,
                            namespace,
                            0,
                        )?
                    }
                }
                [part] => {
                    if part.name.local != format!("{request}Response") {
                        write!(directive, ", response: {}", quote(&part.name.local)).unwrap();
                    }
                    let response_ns = part.name.namespace.as_str();
                    if response_ns != namespace {
                        write!(directive, ", response_namespace: {}", quote(response_ns)).unwrap();
                    }
                    let members = self.complex_members(part.ty)?;
                    match members.as_deref() {
                        Some([]) => {
                            directive.push_str(", response_empty: true");
                            self.json()
                        }
                        Some([result]) if result.kind == Kind::Element => {
                            write!(
                                directive,
                                ", result: {}",
                                strings([result.name.local.as_str()])
                            )
                            .unwrap();
                            self.field(
                                result,
                                &format!("{stem}Result"),
                                Direction::Output,
                                response_ns,
                                0,
                            )?
                        }
                        _ => self.field(
                            part,
                            &format!("{stem}Response"),
                            Direction::Output,
                            response_ns,
                            0,
                        )?,
                    }
                }
                parts => {
                    directive.push_str(", response_bare: true");
                    let name = self.allocate(format!("{stem}Response"));
                    let members = self.members(parts, &name, Direction::Output, namespace, 0)?;
                    self.object(&name, Direction::Output, &members);
                    Field {
                        ty: format!("{name}!"),
                        mapping: String::new(),
                        default: String::new(),
                    }
                }
            }
        };
        if !roles.is_empty() {
            write!(
                directive,
                ", roles: {}",
                strings(roles.iter().map(String::as_str))
            )
            .unwrap();
        }
        Ok(format!(
            "  {name}{arguments}: {} @soap({directive}){}\n",
            output.ty, output.mapping
        ))
    }

    fn allocate(&mut self, name: String) -> String {
        let name = unique(&mut self.names, name);
        self.new_names.push(name.clone());
        name
    }

    fn declare(&mut self, key: Definition, decl: Decl<'a>, hint: &str, suffix: &str) -> String {
        let name = match decl.node.attr("name") {
            Some(name) if valid_name(name) => name.to_owned(),
            Some(name) => type_name(name),
            None => hint.to_owned(),
        };
        let name = self.allocate(format!("{name}{suffix}"));
        self.generated.insert(key.clone(), name.clone());
        self.new_keys.push(key);
        name
    }

    fn complex_members(&self, ty: Type<'a>) -> Result<Option<Vec<Member<'a>>>, String> {
        match ty {
            Type::Declared(decl) if !decl.node.is(super::XSD, "simpleType") => {
                self.schemas.members(decl).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn ty(
        &mut self,
        ty: Type<'a>,
        hint: &str,
        direction: Direction,
        namespace: &str,
        depth: usize,
    ) -> Result<String, String> {
        if depth >= MAX_DEPTH {
            return Err("XSD type nesting exceeds 128 levels".into());
        }
        if let Type::Declared(decl) = ty
            && decl.node.is(super::XSD, "complexType")
        {
            let key = Definition::new(decl, direction, namespace, self.encoded);
            if let Some(name) = self.generated.get(&key) {
                return Ok(name.clone());
            }
            let members = self.schemas.members(decl)?;
            if members.is_empty() {
                return Ok(self.json().ty);
            }
            let suffix = if direction == Direction::Input {
                "Input"
            } else {
                ""
            };
            let name = self.declare(key, decl, hint, suffix);
            let members = self.members(&members, &name, direction, namespace, depth + 1)?;
            self.object(&name, direction, &members);
            return Ok(name);
        }
        match self.schemas.simple(ty)? {
            Simple::Scalar("JSON") => Ok(self.json().ty),
            Simple::Scalar(scalar) => Ok(scalar.into()),
            Simple::Enum(decl, values) => {
                let key = Definition::new(decl, Direction::Output, "", false);
                if let Some(name) = self.generated.get(&key) {
                    return Ok(name.clone());
                }
                let suffix = if decl.node.attr("name").is_some() {
                    ""
                } else {
                    "Enum"
                };
                let name = self.declare(key, decl, hint, suffix);
                self.definitions
                    .push(format!("enum {name} {{\n  {}\n}}\n", values.join("\n  ")));
                Ok(name)
            }
        }
    }

    fn field(
        &mut self,
        member: &Member<'a>,
        hint: &str,
        direction: Direction,
        inherited: &str,
        depth: usize,
    ) -> Result<Field, String> {
        let mut xml = Vec::new();
        let namespace = member.name.namespace.as_str();
        match member.kind {
            Kind::Attribute => xml.push("attribute: true".into()),
            Kind::Text => xml.push("text: true".into()),
            Kind::Any => xml.push("any: true".into()),
            Kind::Element => {}
        }
        if (member.kind == Kind::Element && namespace != inherited)
            || (member.kind == Kind::Attribute && !namespace.is_empty())
        {
            xml.push(format!("namespace: {}", quote(namespace)));
        }
        if member.nillable && direction == Direction::Input {
            xml.push("nillable: true".into());
        }
        let encoded_array = if self.encoded {
            self.schemas.encoded_array(member.ty)?
        } else {
            None
        };
        let mut wire_type = member.xsi_type.clone();
        let wrapper = if encoded_array.is_some() || member.repeated || member.kind != Kind::Element
        {
            None
        } else {
            self.complex_members(member.ty)?.and_then(|members| {
                let mut members = members.into_iter();
                let item = members.next()?;
                (item.kind == Kind::Element && item.repeated && members.next().is_none())
                    .then_some(item)
            })
        };
        let mut ty = if let Some((item, name)) = encoded_array {
            if member.repeated {
                return Err("repeated SOAP encoded Array fields are unsupported".into());
            }
            xml.push("item: \"item\"".into());
            if !namespace.is_empty() {
                xml.push("item_namespace: \"\"".into());
            }
            let (ty, leaf) = self.array_item(item, name, hint, direction, depth + 1)?;
            wire_type = Some(leaf);
            format!("[{ty}]")
        } else if let Some(item) = wrapper {
            let item_namespace = &item.name.namespace;
            wire_type = item.xsi_type.clone();
            xml.push(format!("item: {}", quote(&item.name.local)));
            if item_namespace != namespace {
                xml.push(format!("item_namespace: {}", quote(item_namespace)));
            }
            if direction == Direction::Input && item.nillable != member.nillable {
                xml.push(format!("item_nillable: {}", item.nillable));
            }
            let ty = self.ty(
                item.ty,
                &format!("{hint}Item"),
                direction,
                item_namespace,
                depth,
            )?;
            format!("[{ty}{}]", non_null(!item.nillable))
        } else {
            let ty = self.ty(member.ty, hint, direction, namespace, depth)?;
            if member.repeated {
                format!("[{ty}{}]", non_null(!member.nillable))
            } else {
                ty
            }
        };
        if self.encoded
            && direction == Direction::Input
            && member.kind == Kind::Element
            && let Some(name) = wire_type
        {
            xml.push(format!("type: {}", quote(&name.to_string())));
        }
        let default = if direction == Direction::Input && !ty.starts_with('[') {
            self.default(member, &ty)
        } else {
            String::new()
        };
        ty.push_str(non_null(
            !member.optional && (!member.nillable || member.repeated),
        ));
        let mapping = if xml.is_empty() {
            String::new()
        } else {
            format!(" @xml({})", xml.join(", "))
        };
        Ok(Field {
            ty,
            mapping,
            default,
        })
    }

    fn array_item(
        &mut self,
        ty: Type<'a>,
        name: super::xml::Name,
        hint: &str,
        direction: Direction,
        depth: usize,
    ) -> Result<(String, super::xml::Name), String> {
        if depth >= MAX_DEPTH {
            return Err("SOAP encoded array nesting exceeds 128 levels".into());
        }
        if let Some((item, item_name)) = self.schemas.encoded_array(ty)? {
            let (inner, name) = self.array_item(item, item_name, hint, direction, depth + 1)?;
            return Ok((format!("[{inner}]"), name));
        }
        let ty = self.ty(ty, &format!("{hint}Item"), direction, "", depth)?;
        Ok((ty, name))
    }

    fn default(&self, member: &Member<'a>, ty: &str) -> String {
        let Some(raw) = member.default else {
            return String::new();
        };
        let value = match ty {
            "String" => Some(quote(raw)),
            "Int" => raw
                .trim()
                .parse::<i32>()
                .ok()
                .map(|value| value.to_string()),
            "Float" => raw
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .and_then(|value| {
                    serde_json::Number::from_f64(value).map(|value| value.to_string())
                }),
            "Boolean" => match raw.trim() {
                "true" | "1" => Some("true".into()),
                "false" | "0" => Some("false".into()),
                _ => None,
            },
            "JSON" => None,
            _ if let Ok(Simple::Enum(_, values)) = self.schemas.simple(member.ty) => {
                values.contains(&raw).then(|| raw.to_owned())
            }
            _ => None,
        };
        value.map_or_else(String::new, |value| format!(" = {value}"))
    }

    fn members(
        &mut self,
        members: &[Member<'a>],
        stem: &str,
        direction: Direction,
        namespace: &str,
        depth: usize,
    ) -> Result<Vec<String>, String> {
        let mut names = members
            .iter()
            .map(|member| member.name.local.as_str())
            .filter(|name| valid_name(name))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let mut taken = BTreeSet::new();
        let mut fields = Vec::new();
        for member in members {
            let local = &member.name.local;
            let name = if valid_name(local) {
                if taken.insert(local) {
                    local.clone()
                } else {
                    unique(&mut names, local.clone())
                }
            } else {
                unique(&mut names, field_name(local))
            };
            let hint = format!("{stem}{}", type_name(&name));
            let field = self.field(member, &hint, direction, namespace, depth)?;
            fields.push(format!(
                "{name}: {}{}{}{}",
                field.ty,
                field.default,
                column(&name, local),
                field.mapping
            ));
        }
        Ok(fields)
    }

    fn object(&mut self, name: &str, direction: Direction, members: &[String]) {
        let kind = if direction == Direction::Input {
            "input"
        } else {
            "type"
        };
        self.definitions.push(format!(
            "{kind} {name} {{\n  {}\n}}\n",
            members.join("\n  ")
        ));
    }

    fn json(&mut self) -> Field {
        self.json = true;
        Field {
            ty: "JSON".into(),
            mapping: String::new(),
            default: String::new(),
        }
    }

    pub fn render(self, sdl: &mut String) {
        if self.json {
            sdl.push_str("\nscalar JSON\n");
        }
        for definition in self.definitions {
            sdl.push('\n');
            sdl.push_str(&definition);
        }
    }
}

fn non_null(required: bool) -> &'static str {
    if required { "!" } else { "" }
}
