use heck::{ToSnakeCase, ToUpperCamelCase};
use std::collections::BTreeSet;
use std::fmt::Write;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) enum Direction {
    Input,
    Output,
}

pub(crate) fn reserved_names() -> BTreeSet<String> {
    [
        "Query",
        "Mutation",
        "Subscription",
        "String",
        "Int",
        "Float",
        "Boolean",
        "ID",
        "DateTime",
        "JSON",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("__")
        && name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || index > 0 && byte.is_ascii_digit()
        })
}

fn ascii_words(name: &str) -> String {
    name.chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}

fn graphql_name(mut name: String, fallback: &str) -> String {
    if name.is_empty() {
        return fallback.to_owned();
    }
    if name.starts_with(|ch: char| ch.is_ascii_digit()) {
        name.insert(0, '_');
    }
    name
}

pub(crate) fn type_name(name: &str) -> String {
    graphql_name(ascii_words(name).to_upper_camel_case(), "Value")
}

pub(crate) fn field_name(name: &str) -> String {
    graphql_name(ascii_words(name).to_snake_case(), "field")
}

pub(crate) fn unique(names: &mut BTreeSet<String>, base: String) -> String {
    if names.insert(base.clone()) {
        return base;
    }
    (2..)
        .map(|number| format!("{base}_{number}"))
        .find(|name| names.insert(name.clone()))
        .unwrap()
}

pub(crate) fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

pub(crate) fn mapped_name(name: &str, names: &mut BTreeSet<String>) -> String {
    if valid_name(name) {
        name.to_owned()
    } else {
        unique(names, field_name(name))
    }
}

pub(crate) fn column(name: &str, key: &str) -> String {
    if name == key {
        String::new()
    } else {
        format!(" @column(name: {})", quote(key))
    }
}

pub(crate) fn strings<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let values = values.into_iter().map(quote).collect::<Vec<_>>().join(", ");
    format!("[{values}]")
}

pub(crate) fn roots(
    header: impl IntoIterator<Item = String>,
    queries: &str,
    mutations: &str,
) -> String {
    let mut output = String::new();
    for entry in header {
        for line in entry.split(['\r', '\n']) {
            writeln!(output, "# {line}").unwrap();
        }
    }
    if !output.is_empty() {
        output.push('\n');
    }
    if queries.is_empty() {
        output.push_str("type Query\n");
    } else {
        write!(output, "type Query {{\n{queries}}}\n").unwrap();
    }
    if !mutations.is_empty() {
        write!(output, "\ntype Mutation {{\n{mutations}}}\n").unwrap();
    }
    output
}

pub(crate) fn validate(sdl: String) -> Result<String, String> {
    rusuna::Schema::from_sdl(&sdl).map_err(|error| format!("invalid generated SDL: {error}"))?;
    Ok(sdl)
}
