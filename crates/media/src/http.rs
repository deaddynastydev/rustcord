//! Minimal pure-Rust HTTPS GET built on `std::net::TcpStream` + `rustls`
//! with the pure-Rust rustcrypto provider (no C dependencies, works on
//! `x86_64-pc-windows-gnu` without a C toolchain).
//!
//! Only HTTP/1.1 `GET` with `Connection: close` is implemented — exactly
//! what the Tenor API needs.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::error::{MediaError, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(10);

static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

/// Build (and cache) a rustls [`rustls::ClientConfig`] rooted at the
/// Mozilla webpki root set, backed by the pure-Rust rustcrypto provider.
///
/// No network I/O happens here.
///
/// # Errors
/// Fails if TLS protocol versions or the root store cannot be installed.
pub fn client_config() -> Result<Arc<rustls::ClientConfig>> {
    if let Some(cached) = CONFIG.get() {
        return Ok(Arc::clone(cached));
    }
    let built = Arc::new(build_config()?);
    Ok(Arc::clone(CONFIG.get_or_init(|| Arc::clone(&built))))
}

fn build_config() -> Result<rustls::ClientConfig> {
    let provider = Arc::new(rustls_rustcrypto::provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Ok(rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(MediaError::Tls)?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

/// Perform an HTTPS `GET https://{host}{path}` and return the response
/// body bytes. Non-200 statuses are rejected with a body snippet.
///
/// Timeouts: 10 s for connect, read and write.
///
/// # Errors
/// Returns [`MediaError::InvalidHost`] for unresolvable hosts,
/// [`MediaError::Http`] for non-200 responses and
/// [`MediaError::Network`] / [`MediaError::Tls`] for transport failures.
pub fn http_get(host: &str, path: &str) -> Result<Vec<u8>> {
    let config = client_config()?;
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| MediaError::InvalidHost(host.to_owned()))?;

    let addrs: Vec<std::net::SocketAddr> = (host, 443u16).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(MediaError::InvalidHost(host.to_owned()));
    }

    let mut sock = None;
    let mut last_err = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                sock = Some(stream);
                break;
            }
            Err(err) => last_err = Some(err),
        }
    }
    let sock = sock.ok_or_else(|| {
        MediaError::Network(last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "connect timed out")
        }))
    })?;
    sock.set_read_timeout(Some(IO_TIMEOUT))?;
    sock.set_write_timeout(Some(IO_TIMEOUT))?;
    sock.set_nodelay(true)?;

    let conn = rustls::ClientConnection::new(config, server_name)?;
    let mut tls = rustls::StreamOwned::new(conn, sock);

    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: rustcord-media/{}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );
    tls.write_all(request.as_bytes())?;
    tls.flush()?;

    let mut raw = Vec::new();
    tls.read_to_end(&mut raw)?;
    parse_http_response(&raw)
}

/// Split an HTTP/1.1 response into status + headers + body and handle
/// `Content-Length` and `Transfer-Encoding: chunked` bodies.
fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>> {
    let sep = find_subslice(raw, b"\r\n\r\n")
        .ok_or_else(|| MediaError::Other("malformed HTTP response".into()))?;
    let head = std::str::from_utf8(&raw[..sep])
        .map_err(|_| MediaError::Other("non-UTF8 HTTP headers".into()))?;

    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| MediaError::Other(format!("bad status line: {status_line}")))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-length" => content_length = value.parse().ok(),
            "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
            _ => {}
        }
    }

    let mut body = &raw[sep + 4..];
    if chunked {
        return finish(status, dechunk(body)?);
    }
    if let Some(len) = content_length {
        if body.len() < len {
            return Err(MediaError::Other("truncated HTTP body".into()));
        }
        body = &body[..len];
    }
    finish(status, body.to_vec())
}

fn finish(status: u16, body: Vec<u8>) -> Result<Vec<u8>> {
    if status == 200 {
        return Ok(body);
    }
    let snippet_len = body.len().min(200);
    let snippet = String::from_utf8_lossy(&body[..snippet_len]).into_owned();
    Err(MediaError::Http {
        status,
        body: snippet,
    })
}

/// Decode a chunked transfer-encoding body. Trailer data after the
/// terminating zero chunk is ignored.
fn dechunk(mut body: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = find_subslice(body, b"\r\n")
            .ok_or_else(|| MediaError::Other("truncated chunked body".into()))?;
        let size_line = std::str::from_utf8(&body[..line_end])
            .map_err(|_| MediaError::Other("invalid chunk size line".into()))?;
        let size_text = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| MediaError::Other("bad chunk size".into()))?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if body.len() < size + 2 {
            return Err(MediaError::Other("truncated chunked body".into()));
        }
        out.extend_from_slice(&body[..size]);
        body = &body[size + 2..];
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
