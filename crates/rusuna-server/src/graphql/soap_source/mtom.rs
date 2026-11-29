use base64::{Engine, engine::general_purpose::STANDARD};
use percent_encoding::percent_decode_str;
use std::borrow::Cow;
use std::collections::BTreeMap;

pub(super) const XOP: &str = "http://www.w3.org/2004/08/xop/include";
pub(super) const UNEXPECTED: &str = "unexpected-response";
const MAX_PARTS: usize = 1024;
const MAX_HEADERS: usize = 16 * 1024;
const XOP_TYPE: &str = "application/xop+xml";

pub(super) struct Package<'a> {
    pub xml: Cow<'a, [u8]>,
    pub charset: Option<String>,
    pub soap_type: Option<String>,
    parts: BTreeMap<String, Part<'a>>,
}

impl<'a> Package<'a> {
    pub fn parse(body: &'a [u8], content_type: &str) -> Option<Self> {
        let (_, outer) = media_type(content_type)?;
        if !outer.get("type")?.eq_ignore_ascii_case(XOP_TYPE) {
            return None;
        }
        let boundary = outer.get("boundary")?;
        if boundary.is_empty()
            || boundary.len() > 70
            || boundary.ends_with(' ')
            || !boundary
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&b))
        {
            return None;
        }
        let start = outer
            .get("start")
            .map(|value| content_id(value))
            .transpose()
            .ok()?;
        let (mut tail, closed) = delimiter(body, boundary.as_bytes(), true)?.1;
        if closed {
            return None;
        }
        let mut parts = BTreeMap::new();
        let mut root = None;
        for index in 0..MAX_PARTS {
            let (headers, bytes) = part_headers(tail)?;
            let (end, (next, closed)) = delimiter(bytes, boundary.as_bytes(), false)?;
            let id = headers
                .get("content-id")
                .map(|value| content_id(value))
                .transpose()
                .ok()?;
            let part = Part::new(&bytes[..end], headers.get("content-transfer-encoding"))?;
            if start.map_or(index == 0, |start| id == Some(start)) {
                let (kind, params) = media_type(headers.get("content-type")?)?;
                if !kind.eq_ignore_ascii_case(XOP_TYPE) || root.is_some() {
                    return None;
                }
                let declared = params
                    .get("type")
                    .map(|value| soap_media_type(value))
                    .transpose()
                    .ok()?;
                let start_info = outer
                    .get("start-info")
                    .map(|value| soap_media_type(value))
                    .transpose()
                    .ok()?;
                if declared
                    .as_ref()
                    .zip(start_info.as_ref())
                    .is_some_and(|(a, b)| a != b)
                {
                    return None;
                }
                let charset = params.get("charset").cloned();
                root = Some((
                    part.data.clone(),
                    charset,
                    declared.or(start_info),
                    id.map(str::to_owned),
                ));
            }
            if let Some(id) = id
                && parts.insert(id.to_owned(), part).is_some()
            {
                return None;
            }
            if closed {
                let (xml, charset, soap_type, id) = root?;
                if let Some(id) = id {
                    parts.remove(&id);
                }
                return Some(Self {
                    xml,
                    charset,
                    soap_type,
                    parts,
                });
            }
            tail = next;
        }
        None
    }

    pub fn attachment(&self, href: &str) -> Option<&[u8]> {
        let uri = href
            .get(..4)?
            .eq_ignore_ascii_case("cid:")
            .then(|| &href[4..])?;
        let mut bytes = uri.bytes();
        while let Some(byte) = bytes.next() {
            if byte == b'%'
                && !(bytes.next()?.is_ascii_hexdigit() && bytes.next()?.is_ascii_hexdigit())
            {
                return None;
            }
        }
        let id = percent_decode_str(uri).decode_utf8().ok()?;
        self.parts
            .get(id.as_ref())
            .filter(|part| part.transfer_specified)
            .map(|part| part.data.as_ref())
    }
}

fn content_id(value: &str) -> Result<&str, ()> {
    let value = value.trim();
    let id = match value.strip_prefix('<') {
        Some(rest) => rest.strip_suffix('>').ok_or(())?,
        None => value,
    };
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"<>".contains(&byte))
    {
        return Err(());
    }
    Ok(id)
}

struct Part<'a> {
    data: Cow<'a, [u8]>,
    transfer_specified: bool,
}

impl<'a> Part<'a> {
    fn new(data: &'a [u8], transfer: Option<&String>) -> Option<Self> {
        let encoding = transfer.map(|v| v.to_ascii_lowercase());
        let data = match encoding.as_deref().unwrap_or("7bit") {
            "binary" => Cow::Borrowed(data),
            "8bit" if !data.contains(&0) => Cow::Borrowed(data),
            "7bit" if data.iter().all(|&b| b != 0 && b.is_ascii()) => Cow::Borrowed(data),
            "base64" => {
                let compact: Vec<_> = data
                    .iter()
                    .copied()
                    .filter(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
                    .collect();
                Cow::Owned(STANDARD.decode(compact).ok()?)
            }
            _ => return None,
        };
        Some(Self {
            data,
            transfer_specified: transfer.is_some(),
        })
    }
}

fn soap_media_type(value: &str) -> Result<String, ()> {
    let (kind, _) = media_type(value).ok_or(())?;
    let kind = kind.to_ascii_lowercase();
    matches!(kind.as_str(), "text/xml" | "application/soap+xml")
        .then_some(kind)
        .ok_or(())
}

fn token(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&byte)
}

fn media_type(value: &str) -> Option<(&str, BTreeMap<String, String>)> {
    let (kind, mut tail) = value.split_once(';').unwrap_or((value, ""));
    let kind = kind.trim();
    let (group, subtype) = kind.split_once('/')?;
    if [group, subtype]
        .into_iter()
        .any(|part| part.is_empty() || !part.bytes().all(token))
    {
        return None;
    }
    let mut params = BTreeMap::new();
    while !tail.trim().is_empty() {
        let (name, rest) = tail.trim_start().split_once('=')?;
        let name = name.trim_end();
        if name.is_empty() || !name.bytes().all(token) {
            return None;
        }
        let rest = rest.trim_start();
        let (param, next) = if let Some(quoted) = rest.strip_prefix('"') {
            let mut param = String::new();
            let mut chars = quoted.char_indices();
            let end = loop {
                match chars.next()? {
                    (index, '"') => break index,
                    (_, '\\') => param.push(chars.next()?.1),
                    (_, ch) if !ch.is_control() || ch == '\t' => param.push(ch),
                    _ => return None,
                }
            };
            let next = quoted[end + 1..].trim_start();
            let next = if next.is_empty() {
                ""
            } else {
                next.strip_prefix(';')?
            };
            (param, next)
        } else {
            let (param, next) = rest.split_once(';').unwrap_or((rest, ""));
            let param = param.trim_end();
            if param.is_empty()
                || !param
                    .bytes()
                    .all(|byte| token(byte) || b"/<>@".contains(&byte))
            {
                return None;
            }
            (param.to_owned(), next)
        };
        if params.insert(name.to_ascii_lowercase(), param).is_some() {
            return None;
        }
        tail = next;
    }
    Some((kind, params))
}

fn part_headers(bytes: &[u8]) -> Option<(BTreeMap<String, String>, &[u8])> {
    let mut scan = &bytes[..bytes.len().min(MAX_HEADERS)];
    let mut headers = BTreeMap::<String, String>::new();
    let mut current = String::new();
    loop {
        let end = scan.windows(2).position(|pair| pair == b"\r\n")?;
        if end == 0 {
            return Some((
                headers,
                &bytes[bytes.len().min(MAX_HEADERS) - scan.len() + 2..],
            ));
        }
        let line = std::str::from_utf8(&scan[..end]).ok()?;
        if !line
            .bytes()
            .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
        {
            return None;
        }
        if line.starts_with([' ', '\t']) {
            let value = headers.get_mut(&current)?;
            value.push(' ');
            value.push_str(line.trim());
        } else {
            let (name, value) = line.split_once(':')?;
            if name.is_empty() || !name.bytes().all(token) {
                return None;
            }
            current = name.to_ascii_lowercase();
            if headers
                .insert(current.clone(), value.trim().to_owned())
                .is_some()
            {
                return None;
            }
        }
        scan = &scan[end + 2..];
    }
}

fn delimiter<'a>(
    bytes: &'a [u8],
    boundary: &[u8],
    first: bool,
) -> Option<(usize, (&'a [u8], bool))> {
    let candidates = bytes
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| *pair == b"\r\n")
        .map(|(index, _)| (index, index + 2));
    first
        .then_some((0, 0))
        .into_iter()
        .chain(candidates)
        .find_map(|(end, start)| {
            let line = bytes[start..].strip_prefix(b"--")?.strip_prefix(boundary)?;
            let (line, closed) = match line.strip_prefix(b"--") {
                Some(line) => (line, true),
                None => (line, false),
            };
            let padding = line
                .iter()
                .take_while(|byte| matches!(byte, b' ' | b'\t'))
                .count();
            let line = &line[padding..];
            let next = if closed && line.is_empty() {
                line
            } else {
                line.strip_prefix(b"\r\n")?
            };
            Some((end, (next, closed)))
        })
}
