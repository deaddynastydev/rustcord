//! Tenor GIF search client (ARCHITECTURE.md §5.3), over the crate's own
//! pure-Rust HTTPS client.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::error::{MediaError, Result};
use crate::http;

const TENOR_HOST: &str = "tenor.googleapis.com";

/// Client for the Tenor v2 API (`search` / `featured`).
///
/// The API key is stored but **never logged**; request URLs (which embed
/// the key) are not traced either.
#[derive(Debug, Clone)]
pub struct TenorClient {
    api_key: String,
}

impl TenorClient {
    /// Create a client. Errors on an empty key.
    ///
    /// # Errors
    /// [`MediaError::Config`] when `api_key` is empty.
    pub fn new(api_key: impl Into<String>) -> Result<Self> {
        let api_key = api_key.into();
        if api_key.trim().is_empty() {
            return Err(MediaError::Config(
                "tenor api key must not be empty".to_string(),
            ));
        }
        Ok(Self { api_key })
    }

    /// Search GIFs for `query`.
    ///
    /// # Errors
    /// Network, TLS, HTTP or JSON failures.
    pub fn search(&self, query: &str, limit: u8, pos: Option<&str>) -> Result<GifPage> {
        let path = build_query_path("search", &self.api_key, Some(query), limit, pos);
        Self::fetch(&path)
    }

    /// Fetch trending/featured GIFs.
    ///
    /// # Errors
    /// Network, TLS, HTTP or JSON failures.
    pub fn trending(&self, limit: u8, pos: Option<&str>) -> Result<GifPage> {
        let path = build_query_path("featured", &self.api_key, None, limit, pos);
        Self::fetch(&path)
    }

    fn fetch(path: &str) -> Result<GifPage> {
        // Never log the path (it contains the API key) or the key itself.
        tracing::debug!(host = TENOR_HOST, endpoint = "tenor", "tenor request");
        let body = http::http_get(TENOR_HOST, path)?;
        let text = std::str::from_utf8(&body)
            .map_err(|_| MediaError::Other("tenor returned non-UTF8 body".into()))?;
        parse_page(text)
    }
}

/// One GIF result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GifResult {
    /// Tenor id of the GIF.
    pub id: String,
    /// Human-readable description.
    pub title: String,
    /// Full-size GIF URL.
    pub gif_url: String,
    /// Small preview URL (tinygif when available, else preview else gif).
    pub preview_url: String,
    /// Width of the full-size GIF.
    pub width: u32,
    /// Height of the full-size GIF.
    pub height: u32,
}

/// One page of Tenor results plus the pagination cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GifPage {
    /// Mapped results (results without a `gif` format are skipped).
    pub results: Vec<GifResult>,
    /// Cursor for the next page, if any.
    pub next: Option<String>,
}

/// Parse a Tenor v2 JSON response into a [`GifPage`].
///
/// Exported for testing and offline use.
///
/// # Errors
/// [`MediaError::Json`] on malformed JSON.
pub fn parse_page(json: &str) -> Result<GifPage> {
    let raw: TenorResponse = serde_json::from_str(json)?;
    let results = raw.results.into_iter().filter_map(map_result).collect();
    Ok(GifPage {
        results,
        next: raw.next,
    })
}

fn map_result(item: TenorResultItem) -> Option<GifResult> {
    let gif = item.media_formats.get("gif")?;
    let (width, height) = gif
        .dims
        .as_ref()
        .and_then(|d| Some((d.first().copied()?, d.get(1).copied()?)))
        .unwrap_or((0, 0));
    let preview_url = item
        .media_formats
        .get("tinygif")
        .map(|f| f.url.clone())
        .or_else(|| item.media_formats.get("preview").map(|f| f.url.clone()))
        .unwrap_or_else(|| gif.url.clone());
    Some(GifResult {
        id: item.id,
        title: item.content_description,
        gif_url: gif.url.clone(),
        preview_url,
        width,
        height,
    })
}

#[derive(Debug, Deserialize)]
struct TenorResponse {
    #[serde(default)]
    results: Vec<TenorResultItem>,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TenorResultItem {
    #[serde(default)]
    id: String,
    #[serde(default)]
    content_description: String,
    #[serde(default)]
    media_formats: BTreeMap<String, TenorFormat>,
}

#[derive(Debug, Deserialize)]
struct TenorFormat {
    #[serde(default)]
    url: String,
    #[serde(default)]
    dims: Option<Vec<u32>>,
}

/// Percent-encode a query value using the RFC 3986 unreserved set.
///
/// Exported for testing.
#[doc(hidden)]
pub fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[usize::from(byte >> 4)] as char);
                out.push(HEX[usize::from(byte & 0x0F)] as char);
            }
        }
    }
    out
}

/// Build the `/v2/{endpoint}` path with the query string for a request.
/// `limit` is clamped to the API range `1..=50`.
///
/// Exported for testing. The result embeds the API key — never log it.
#[doc(hidden)]
pub fn build_query_path(
    endpoint: &str,
    api_key: &str,
    query: Option<&str>,
    limit: u8,
    pos: Option<&str>,
) -> String {
    let limit = limit.clamp(1, 50);
    let mut path = format!("/v2/{endpoint}?key={}", percent_encode(api_key));
    if let Some(q) = query {
        path.push_str("&q=");
        path.push_str(&percent_encode(q));
    }
    path.push_str("&limit=");
    path.push_str(&limit.to_string());
    path.push_str("&media_filter=gif,tinygif,preview&contentfilter=medium");
    if let Some(p) = pos {
        path.push_str("&pos=");
        path.push_str(&percent_encode(p));
    }
    path
}

#[cfg(test)]
mod tests {
    use super::{build_query_path, percent_encode};

    #[test]
    fn percent_encode_keeps_unreserved() {
        assert_eq!(percent_encode("abcXYZ019-._~"), "abcXYZ019-._~");
        assert_eq!(percent_encode("hello world!"), "hello%20world%21");
        assert_eq!(percent_encode("ä"), "%C3%A4");
    }

    #[test]
    fn query_path_shape() {
        let path = build_query_path("search", "KEY", Some("cats & dogs"), 20, None);
        assert_eq!(
            path,
            "/v2/search?key=KEY&q=cats%20%26%20dogs&limit=20&media_filter=gif,tinygif,preview&contentfilter=medium"
        );
        let with_pos = build_query_path("featured", "KEY", None, 99, Some("tok/en"));
        assert_eq!(
            with_pos,
            "/v2/featured?key=KEY&limit=50&media_filter=gif,tinygif,preview&contentfilter=medium&pos=tok%2Fen"
        );
    }
}
