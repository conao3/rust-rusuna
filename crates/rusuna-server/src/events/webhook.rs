use http::{
    Uri,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde_json::Value as Json;

use super::Error;

const WEBHOOK_MAX_BODY_BYTES: usize = 256 * 1024;

/// An HTTP endpoint that receives events as `POST` requests with a JSON body.
///
/// A response with a 2xx status is a successful delivery; any other status, a connection
/// error or the trigger's timeout is a failed attempt.
#[derive(Clone)]
pub struct Webhook {
    pub(crate) url: Uri,
    pub(crate) headers: Vec<(HeaderName, HeaderValue)>,
}

impl std::fmt::Debug for Webhook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        formatter
            .debug_struct("Webhook")
            .field("url", &self.url)
            .field("headers", &header_names)
            .finish()
    }
}

impl Webhook {
    /// A webhook at `url`, an `http` or `https` URL.
    pub fn new(url: &str) -> Result<Self, Error> {
        let uri: Uri = url
            .parse()
            .map_err(|e| Error::Definition(format!("invalid webhook URL {url:?}: {e}")))?;
        if !matches!(uri.scheme_str(), Some("http" | "https")) || uri.host().is_none() {
            return Err(Error::Definition(format!(
                "invalid webhook URL {url:?}: use an http or https URL"
            )));
        }
        Ok(Self {
            url: uri,
            headers: Vec::new(),
        })
    }

    /// Adds a header to every request.
    pub fn header(self, name: &str, value: &str) -> Result<Self, Error> {
        let invalid = |e: String| Error::Definition(format!("invalid webhook header {name}: {e}"));
        Ok(self.header_value(
            HeaderName::from_bytes(name.as_bytes()).map_err(|e| invalid(e.to_string()))?,
            HeaderValue::from_str(value).map_err(|e| invalid(e.to_string()))?,
        ))
    }

    pub fn header_value(mut self, name: HeaderName, mut value: HeaderValue) -> Self {
        value.set_sensitive(true);
        if crate::http_client::is_single_value_header(&name) {
            self.headers.retain(|(existing, _)| existing != &name);
        }
        self.headers.push((name, value));
        self
    }
}

#[derive(Clone)]
pub(crate) struct Client(crate::http_client::Client);

pub(crate) struct Response {
    pub status: Option<u16>,
    pub error: Option<String>,
}

impl Client {
    pub fn new() -> Self {
        Self(crate::http_client::Client::new())
    }

    pub async fn post(&self, webhook: &Webhook, body: &Json) -> Response {
        let mut headers = HeaderMap::new();
        for (name, value) in &webhook.headers {
            headers.append(name.clone(), value.clone());
        }
        match self
            .0
            .post_json(
                &webhook.url,
                &headers,
                body.to_string(),
                WEBHOOK_MAX_BODY_BYTES,
            )
            .await
        {
            Ok(response) if response.status.is_success() => Response {
                status: Some(response.status.as_u16()),
                error: None,
            },
            Err(crate::http_client::Error::TooLarge(status)) if status.is_success() => Response {
                status: Some(status.as_u16()),
                error: None,
            },
            Err(crate::http_client::Error::TooLarge(status)) => Response {
                status: Some(status.as_u16()),
                error: Some(format!(
                    "the webhook answered {status}: the HTTP response exceeded the body limit"
                )),
            },
            Ok(response) => Response {
                status: Some(response.status.as_u16()),
                error: Some(format!(
                    "the webhook answered {}: {}",
                    response.status,
                    String::from_utf8_lossy(&response.body)
                        .chars()
                        .take(1000)
                        .collect::<String>()
                )),
            },
            Err(e) => Response {
                status: None,
                error: Some(format!("the webhook request failed: {e}")),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhooks_require_http_urls_and_valid_headers() {
        assert!(Webhook::new("https://example.com/hook").is_ok());
        assert!(Webhook::new("http://127.0.0.1:8080/").is_ok());
        for url in ["ftp://example.com/", "/relative", "not a url"] {
            assert!(Webhook::new(url).is_err(), "{url}");
        }
        let webhook = Webhook::new("http://127.0.0.1/").unwrap();
        assert!(webhook.clone().header("x-secret", "value").is_ok());
        assert!(webhook.clone().header("bad name", "value").is_err());
        assert!(webhook.header("x-secret", "line\nbreak").is_err());
    }

    #[test]
    fn webhook_debug_redacts_secret_header_values() {
        let webhook = Webhook::new("https://example.com/hook")
            .unwrap()
            .header("authorization", "Bearer super-secret-token")
            .unwrap()
            .header_value(
                HeaderName::from_static("x-api-key"),
                HeaderValue::from_static("raw-secret-key"),
            );
        let debug = format!("{webhook:?}");
        assert!(!debug.contains("super-secret-token"), "{debug}");
        assert!(!debug.contains("raw-secret-key"), "{debug}");
        assert!(debug.contains("authorization"), "{debug}");
        assert!(debug.contains("x-api-key"), "{debug}");
        assert!(webhook.headers.iter().all(|(_, v)| v.is_sensitive()));
    }
}
