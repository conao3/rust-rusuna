use super::*;
use http::header::{LINK, RETRY_AFTER};
use percent_encoding::percent_decode_str;
use rusuna::{RestPagination, RestPaginationMode};
use std::time::SystemTime;
use url::{Url, form_urlencoded};

pub(super) fn retry_delay(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    httpdate::parse_http_date(value)
        .ok()
        .map(|date| date.duration_since(now).unwrap_or_default())
}

pub(super) fn first_uri(field: &RestField, uri: &Uri) -> async_graphql::Result<Uri> {
    match field.paginate.as_ref().map(|pagination| &pagination.mode) {
        Some(RestPaginationMode::Offset { query, .. }) => with_query(uri, query, "0"),
        _ => Ok(uri.clone()),
    }
}

pub(super) async fn fetch(
    state: &RestRequest,
    source: &RestSource,
    field: &RestField,
    original: Uri,
    headers: &HeaderMap,
    table: Option<TableCall>,
) -> async_graphql::Result<Option<RestValue<'static>>> {
    let mode = &field.paginate.as_ref().unwrap().mode;
    pages(
        field,
        first_uri(field, &original)?,
        |uri, position| match mode {
            RestPaginationMode::Link => scoped_link(&source.url, uri, position),
            RestPaginationMode::Cursor { query, .. } | RestPaginationMode::Offset { query, .. } => {
                with_query(&original, query, position)
            }
        },
        |uri, first| {
            let table = table.clone();
            async move {
                let response = cached_get(state, source, uri, headers, table).await;
                let reply = response_json(source, field, &response, first)?;
                let cursor = reply.as_ref().and_then(|reply| match mode {
                    RestPaginationMode::Link => next_link(reply.headers).map(str::to_owned),
                    RestPaginationMode::Cursor { next, .. } => next
                        .iter()
                        .try_fold(reply.body, |value, key| value.get(key))
                        .filter(|value| !value.is_null() && value.as_str() != Some(""))
                        .map(|value| as_text(value.clone())),
                    RestPaginationMode::Offset { .. } => None,
                });
                Ok(Page {
                    value: reply.map(|reply| reply.output(false).into_owned()),
                    cursor,
                })
            }
        },
        false,
    )
    .await
}

pub(super) struct Page {
    pub value: Option<RestValue<'static>>,
    pub cursor: Option<String>,
}

const MAX_PAGINATED_ITEMS: usize = 10_000;
const MAX_PAGINATED_BYTES: usize = 16 * 1024 * 1024;

fn json_bytes(value: &Json) -> usize {
    match value {
        Json::Null => 4,
        Json::Bool(true) => 4,
        Json::Bool(false) => 5,
        Json::Number(_) => 16,
        Json::String(text) => text.len().saturating_add(2),
        Json::Array(items) => items
            .iter()
            .fold(2usize, |acc, item| acc.saturating_add(json_bytes(item))),
        Json::Object(map) => map.iter().fold(2usize, |acc, (k, v)| {
            acc.saturating_add(k.len())
                .saturating_add(json_bytes(v))
                .saturating_add(4)
        }),
    }
}

pub(super) async fn pages<K, F>(
    field: &RestField,
    mut request: K,
    next: impl Fn(&K, &str) -> async_graphql::Result<K>,
    load: impl Fn(K, bool) -> F,
    soap: bool,
) -> async_graphql::Result<Option<RestValue<'static>>>
where
    K: Clone + Eq + std::hash::Hash,
    F: Future<Output = async_graphql::Result<Page>>,
{
    let RestPagination { mode, max_pages } = field.paginate.as_ref().unwrap();
    let unexpected = || unexpected_response(soap);
    let mut visited = std::collections::HashSet::new();
    let mut items = Vec::new();
    let mut total_bytes = 0usize;
    for page in 1..=*max_pages {
        if !visited.insert(request.clone()) {
            break;
        }
        let Page { value, cursor } = load(request.clone(), page == 1).await?;
        let value = match value {
            Some(value) if !soap || !value.value.is_null() => value,
            _ if page == 1 => return Ok(None),
            _ => return Err(unexpected()),
        };
        let mut rows = match value.value.into_owned() {
            Json::Array(rows) => rows,
            _ => return Err(unexpected()),
        };
        let size = rows.len();
        if items.len().saturating_add(size) > MAX_PAGINATED_ITEMS {
            return Err(coded(
                "the paginated response exceeded the item limit",
                "too-large",
            ));
        }
        for row in &rows {
            total_bytes = total_bytes.saturating_add(json_bytes(row));
            if total_bytes > MAX_PAGINATED_BYTES {
                return Err(coded(
                    "the paginated response exceeded the size limit",
                    "too-large",
                ));
            }
        }
        items.append(&mut rows);
        if page == *max_pages {
            break;
        }
        let position = match mode {
            RestPaginationMode::Link | RestPaginationMode::Cursor { .. } => cursor,
            RestPaginationMode::Offset { size: step, .. } if size >= *step => {
                Some(page.checked_mul(*step).ok_or_else(unexpected)?.to_string())
            }
            RestPaginationMode::Offset { .. } => None,
        };
        let Some(position) = position else { break };
        request = next(&request, &position)?;
    }
    let mut value = RestValue::from(Json::Array(items));
    value.soap = soap;
    Ok(Some(value))
}

fn with_query(uri: &Uri, name: &str, value: &str) -> async_graphql::Result<Uri> {
    let mut path = uri.path().to_owned();
    path.push('?');
    for pair in uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        if form_urlencoded::parse(pair.as_bytes()).any(|(key, _)| key == name) {
            continue;
        }
        path.push_str(pair);
        path.push('&');
    }
    path.push_str(&utf8_percent_encode(name, ENCODE).to_string());
    path.push('=');
    path.push_str(&utf8_percent_encode(value, ENCODE).to_string());
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path.parse().map_err(|_| unexpected())?);
    Uri::from_parts(parts).map_err(|_| unexpected())
}

fn next_link(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| split_link(value, ','))
        .find_map(|link| {
            let (target, parameters) = link.trim_start().strip_prefix('<')?.split_once('>')?;
            split_link(parameters, ';')
                .filter_map(|parameter| parameter.split_once('='))
                .any(|(name, value)| {
                    name.trim().eq_ignore_ascii_case("rel")
                        && value
                            .trim()
                            .trim_matches('"')
                            .split_ascii_whitespace()
                            .any(|relation| relation.eq_ignore_ascii_case("next"))
                })
                .then_some(target)
        })
}

fn split_link(value: &str, delimiter: char) -> impl Iterator<Item = &str> {
    let mut angle = false;
    let mut quoted = false;
    let mut escaped = false;
    value.split(move |ch| {
        if escaped {
            escaped = false;
        } else if quoted {
            match ch {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
        } else if angle {
            if ch == '>' {
                angle = false;
            }
        } else {
            match ch {
                '<' => angle = true,
                '"' => quoted = true,
                _ if ch == delimiter => return true,
                _ => {}
            }
        }
        false
    })
}

fn scoped_link(base: &Uri, current: &Uri, target: &str) -> async_graphql::Result<Uri> {
    let parse = |uri: &Uri| Url::parse(&uri.to_string()).map_err(|_| unexpected());
    let base = parse(base)?;
    let current = parse(current)?;
    let mut next = current.join(target).map_err(|_| unexpected())?;
    if next.scheme() != base.scheme()
        || next.origin() != base.origin()
        || !next.username().is_empty()
        || next.password().is_some()
        || !within_path(base.path(), next.path())
    {
        return Err(unexpected());
    }
    next.set_fragment(None);
    next.as_str().parse().map_err(|_| unexpected())
}

fn within_path(base: &str, next: &str) -> bool {
    let base = base.trim_end_matches('/');
    let segments = || next.split('/').map(percent_decode_str);
    let mut prefix = segments();
    (base.is_empty()
        || base
            .split('/')
            .map(percent_decode_str)
            .all(|base| prefix.next().is_some_and(|segment| segment.eq(base))))
        && segments().all(|segment| {
            let decoded = Cow::<[u8]>::from(segment);
            !matches!(decoded.as_ref(), b"." | b"..")
                && !decoded
                    .iter()
                    .any(|&byte| byte == b'/' || byte == b'\\' || byte.is_ascii_control())
        })
}
