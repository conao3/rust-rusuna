use super::{SoapVersion, invalid, xml};
use async_graphql::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use quick_xml::{Reader, events::Event};
use rusuna::{Session, Template, TemplatePart};
use sha1::{Digest, Sha1};
use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
const WSU: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd";
const TOKEN_PROFILE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0";
const SOAP_SECURITY: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0";
const WSA: &str = "http://www.w3.org/2005/08/addressing";

#[derive(Clone)]
pub(super) struct FixedHeader {
    parts: Vec<TemplatePart>,
    dynamic_namespace: bool,
}

impl FixedHeader {
    pub(super) fn parse(xml: &str) -> Option<Self> {
        let document = roxmltree::Document::parse(xml).ok()?;
        let xml = &xml[document.root_element().range()];
        let mut reader = Reader::from_str(xml);
        let mut parts = Vec::new();
        let mut dynamic_namespace = false;
        loop {
            let before = reader.buffer_position() as usize;
            let event = reader.read_event().ok()?;
            let raw = &xml[before..reader.buffer_position() as usize];
            match event {
                Event::Start(ref start) | Event::Empty(ref start) if raw.contains("{{") => {
                    parts.push(TemplatePart::Literal(format!("<{}", start.name().as_ref())));
                    for attribute in start.attributes() {
                        let attribute = attribute.ok()?;
                        let value = attribute.value.replace('"', "&quot;");
                        dynamic_namespace |=
                            attribute.key.as_namespace_binding().is_some() && value.contains("{{");
                        parts.push(TemplatePart::Literal(format!(
                            " {}=\"",
                            attribute.key.as_ref()
                        )));
                        template(&mut parts, &value, false)?;
                        parts.push(TemplatePart::Literal("\"".into()));
                    }
                    let close = if matches!(event, Event::Empty(_)) {
                        "/>"
                    } else {
                        ">"
                    };
                    parts.push(TemplatePart::Literal(close.into()));
                }
                Event::Text(_) if raw.contains("{{") => template(&mut parts, raw, false)?,
                Event::CData(text) if raw.contains("{{") => {
                    template(&mut parts, &text.xml10_content(), true)?;
                }
                Event::Eof => break,
                _ => parts.push(TemplatePart::Literal(raw.into())),
            }
        }
        Some(Self {
            parts,
            dynamic_namespace,
        })
    }

    pub(super) fn write(&self, output: &mut String, session: &Session) -> Result<()> {
        let start = output.len();
        for part in &self.parts {
            match part {
                TemplatePart::Literal(text) => output.push_str(text),
                TemplatePart::Session(name) => {
                    let value = crate::graphql::rest_source::session_header_value(session, name)?;
                    output.push_str(&xml::escape(&value)?);
                }
                TemplatePart::Field(_) => unreachable!(),
            }
        }
        if self.dynamic_namespace && roxmltree::Document::parse(&output[start..]).is_err() {
            return Err(invalid(
                "invalid SOAP header namespace after session substitution",
            ));
        }
        Ok(())
    }
}

fn template(parts: &mut Vec<TemplatePart>, mut text: &str, escape: bool) -> Option<()> {
    loop {
        let marker = text.find("{{").unwrap_or(text.len());
        let literal = &text[..marker];
        if !literal.is_empty() {
            let literal = if escape {
                xml::escape(literal).ok()?
            } else {
                literal.into()
            };
            parts.push(TemplatePart::Literal(literal));
        }
        text = &text[marker..];
        if text.is_empty() {
            return Some(());
        }
        let end = text.find("}}")? + 2;
        let Template(mut marker) = Template::parse(&text[..end]).ok()?;
        let part = marker.pop()?;
        if !matches!(part, TemplatePart::Session(_)) {
            return None;
        }
        parts.push(part);
        text = &text[end..];
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PasswordType {
    Text,
    Digest,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct UsernameToken {
    pub(super) username: String,
    pub(super) password: String,
    pub(super) password_type: PasswordType,
}

#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct Security {
    pub(super) token: Option<UsernameToken>,
    pub(super) ttl: Option<Duration>,
}

impl Security {
    pub(crate) fn password(&self) -> Option<&str> {
        self.token
            .as_ref()
            .map(|token| token.password.as_str())
            .filter(|password| !password.is_empty())
    }

    fn write(&self, output: &mut String, version: SoapVersion) -> Result<()> {
        let Some((created, expires)) = self.times()? else {
            return Ok(());
        };
        let must_understand = match version {
            SoapVersion::V1_1 => "1",
            SoapVersion::V1_2 => "true",
        };
        write!(
            output,
            "<wsse:Security xmlns:wsse=\"{WSSE}\" xmlns:wsu=\"{WSU}\" soap:mustUnderstand=\"{must_understand}\">"
        )
        .unwrap();
        if let Some(expires) = expires {
            write!(
                output,
                "<wsu:Timestamp><wsu:Created>{created}</wsu:Created><wsu:Expires>{expires}</wsu:Expires></wsu:Timestamp>"
            )
            .unwrap();
        }
        if let Some(token) = &self.token {
            let username = xml::escape(&token.username)?;
            write!(
                output,
                "<wsse:UsernameToken><wsse:Username>{username}</wsse:Username>"
            )
            .unwrap();
            match token.password_type {
                PasswordType::Text => {
                    let password = xml::escape(&token.password)?;
                    write!(
                        output,
                        "<wsse:Password Type=\"{TOKEN_PROFILE}#PasswordText\">{password}</wsse:Password>"
                    ).unwrap();
                }
                PasswordType::Digest => {
                    let nonce = random()?;
                    let password = password_digest(&nonce, &created, &token.password);
                    let nonce = STANDARD.encode(nonce);
                    write!(
                        output,
                        "<wsse:Password Type=\"{TOKEN_PROFILE}#PasswordDigest\">{password}</wsse:Password>\
                         <wsse:Nonce EncodingType=\"{SOAP_SECURITY}#Base64Binary\">{nonce}</wsse:Nonce>\
                         <wsu:Created>{created}</wsu:Created>"
                    ).unwrap();
                }
            }
            output.push_str("</wsse:UsernameToken>");
        }
        output.push_str("</wsse:Security>");
        Ok(())
    }

    fn times(&self) -> Result<Option<(String, Option<String>)>> {
        if self.token.is_none() && self.ttl.is_none() {
            return Ok(None);
        }
        let now = DateTime::<Utc>::from(SystemTime::now());
        let format = |time: DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Millis, true);
        let expires = self
            .ttl
            .map(|ttl| {
                let ttl =
                    TimeDelta::from_std(ttl).map_err(|_| invalid("invalid SOAP timestamp TTL"))?;
                now.checked_add_signed(ttl)
                    .map(format)
                    .ok_or_else(|| invalid("invalid SOAP timestamp TTL"))
            })
            .transpose()?;
        Ok(Some((format(now), expires)))
    }
}

fn random() -> Result<[u8; 16]> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| {
        crate::graphql::coded("SOAP request randomness unavailable", "soap-source-error")
    })?;
    Ok(bytes)
}

fn password_digest(nonce: &[u8], created: &str, password: &str) -> String {
    let mut digest = Sha1::new();
    digest.update(nonce);
    digest.update(created.as_bytes());
    digest.update(password.as_bytes());
    STANDARD.encode(digest.finalize())
}

#[derive(PartialEq, Eq, Hash)]
pub(crate) struct Request {
    pub(super) version: SoapVersion,
    pub(super) headers: String,
    pub(super) addressing: Option<String>,
    pub(super) body: String,
    pub(super) security: Arc<Security>,
}

impl Request {
    pub(super) fn addressing(url: &str, action: &str) -> Result<String> {
        let (url, action) = (xml::escape(url)?, xml::escape(action)?);
        Ok(format!(
            "<wsa:To xmlns:wsa=\"{WSA}\">{url}</wsa:To>\
            <wsa:Action xmlns:wsa=\"{WSA}\">{action}</wsa:Action>\
            <wsa:ReplyTo xmlns:wsa=\"{WSA}\"><wsa:Address>{WSA}/anonymous</wsa:Address></wsa:ReplyTo>"
        ))
    }

    pub(crate) fn password(&self) -> Option<&str> {
        self.security.password()
    }

    pub(crate) fn envelope(&self) -> Result<String> {
        let namespace = self.version.namespace();
        let mut output = format!("<soap:Envelope xmlns:soap=\"{namespace}\">");
        let start = output.len();
        output.push_str("<soap:Header>");
        let header = output.len();
        output.push_str(&self.headers);
        self.security.write(&mut output, self.version)?;
        if let Some(addressing) = &self.addressing {
            output.push_str(addressing);
            let id = uuid::Builder::from_random_bytes(random()?).into_uuid();
            write!(
                output,
                "<wsa:MessageID xmlns:wsa=\"{WSA}\">urn:uuid:{id}</wsa:MessageID>"
            )
            .unwrap();
        }
        if output.len() == header {
            output.truncate(start);
        } else {
            output.push_str("</soap:Header>");
        }
        output.push_str(&self.body);
        output.push_str("</soap:Envelope>");
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_token_digest_matches_oasis_formula() {
        let nonce = STANDARD.decode("WScqanjCEAC4mQoBE07sAQ==").unwrap();
        assert_eq!(
            password_digest(&nonce, "2003-07-16T01:24:32Z", "verySecret"),
            "wA/wIG0oKnlI6rjkbqV+JPygnPg="
        );
    }
}
