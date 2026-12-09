//! Pure, window-free UI helpers (ARCHITECTURE.md §7): message grouping, time
//! labels, channel-name sanitizing, invite extraction from pasted text,
//! deterministic avatar colors, byte-size labels, and small text utilities.
//! Everything here is covered by unit tests.

use rustcord_proto::{Message, now_unix_ms};

/// Five minutes in milliseconds: messages newer in time than this group
/// together under one avatar.
const GROUP_WINDOW_MS: i64 = 5 * 60 * 1000;

/// Avatar palette (Discord-like), indexed deterministically per node.
const AVATAR_PALETTE: [(u8, u8, u8); 8] = [
    (0x58, 0x65, 0xf2),
    (0x3b, 0xa5, 0x5e),
    (0xfa, 0xa6, 0x1a),
    (0xed, 0x42, 0x45),
    (0xeb, 0x45, 0x9e),
    (0x9b, 0x59, 0xb6),
    (0x34, 0x98, 0xdb),
    (0xe6, 0x7e, 0x22),
];

/// Whether `next` should be grouped under `prev`: same author and within
/// five minutes. Out-of-order arrival is never grouped.
#[must_use]
pub fn should_group(prev: Option<&Message>, next: &Message) -> bool {
    let Some(prev) = prev else {
        return false;
    };
    prev.author == next.author
        && next.ts_unix_ms >= prev.ts_unix_ms
        && next.ts_unix_ms - prev.ts_unix_ms < GROUP_WINDOW_MS
}

/// UTC wall-clock label `HH:MM` of a unix-millisecond timestamp. Saturates
/// negative timestamps (clock before the epoch) to `00:00`.
#[must_use]
pub fn format_hhmm(unix_ms: i64) -> String {
    let secs = (unix_ms / 1000).max(0);
    let day_secs = secs % 86_400;
    format!("{:02}:{:02}", day_secs / 3600, (day_secs % 3600) / 60)
}

/// Sanitizes a proposed channel name: lowercase, forbidden filesystem
/// characters (including the Discord `#` prefix) become spaces, and
/// whitespace runs collapse into single dashes.
#[must_use]
pub fn sanitize_channel_name(name: &str) -> String {
    let mut collapsed = String::with_capacity(name.len());
    let mut last_dash = true; // suppress leading dashes
    for char in name.trim().chars() {
        let char = if char.is_ascii_uppercase() {
            char.to_ascii_lowercase()
        } else {
            char
        };
        let forbidden = matches!(
            char,
            '#' | '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
        );
        if char.is_whitespace() || forbidden {
            if !last_dash {
                collapsed.push('-');
                last_dash = true;
            }
        } else {
            collapsed.push(char);
            last_dash = false;
        }
    }
    collapsed.trim_matches('-').to_string()
}

/// Extracts the first `rustcord://…` URI from pasted text, stopping at the
/// first whitespace. The URI itself carries no whitespace.
#[must_use]
pub fn extract_invite(text: &str) -> Option<String> {
    let start = text.find("rustcord://")?;
    let rest = &text[start..];
    let end = rest
        .find(|c: char| c.is_ascii_whitespace())
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// Deterministic avatar color for a node: FNV-1a over the node id string,
/// indexing the avatar palette. Same node means same color, always.
#[must_use]
pub fn avatar_color(id: &str) -> egui::Color32 {
    let hash = fnv1a(id.as_bytes());
    let (r, g, b) = AVATAR_PALETTE[hash as usize % AVATAR_PALETTE.len()];
    egui::Color32::from_rgb(r, g, b)
}

/// FNV-1a (32-bit) hash.
fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

/// Human-readable byte size: `500 B`, `2.0 KB`, `5.0 MB`, `1.2 GB`.
#[must_use]
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * KB;
    const GB: f64 = MB * KB;
    let value = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if value < MB {
        format!("{:.1} KB", value / KB)
    } else if value < GB {
        format!("{:.1} MB", value / MB)
    } else {
        format!("{:.1} GB", value / GB)
    }
}

/// Initials for an avatar: first characters of the first two words,
/// upper-cased; a question mark when the name is empty.
#[must_use]
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().take(2).collect();
    let mut out = String::new();
    for word in &words {
        if let Some(char) = word.chars().next() {
            out.extend(char.to_uppercase());
        }
    }
    if out.is_empty() {
        out.push('?');
    }
    out
}

/// Caps a multiline composer string at `max_lines` lines.
#[must_use]
pub fn cap_lines(text: &str, max_lines: usize) -> String {
    text.split('\n')
        .take(max_lines)
        .collect::<Vec<&str>>()
        .join("\n")
}

/// File-extension hint for a `bytes://` image uri, from the payload's
/// sniffed magic bytes. Unknown payloads get `bin` (rendered as a file chip).
#[must_use]
pub fn ext_for_bytes(payload: &[u8]) -> &'static str {
    match sniff_mime(payload) {
        Some(ext) => ext,
        None => "bin",
    }
}

/// Extension hint for an already-known MIME string.
#[must_use]
pub fn ext_for_mime_string(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/jpeg" => "jpg",
        _ => "bin",
    }
}

/// Sniffs the payload's magic bytes into an extension hint.
fn sniff_mime(payload: &[u8]) -> Option<&'static str> {
    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    const JPEG: [u8; 3] = [0xFF, 0xD8, 0xFF];
    if payload.len() >= 8 && payload[..8] == PNG {
        Some("png")
    } else if payload.len() >= 3 && payload[..3] == JPEG {
        Some("jpg")
    } else if payload.len() >= 6 && (&payload[..6] == b"GIF87a" || &payload[..6] == b"GIF89a") {
        Some("gif")
    } else if payload.len() >= 12 && &payload[..4] == b"RIFF" && &payload[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// Splits an `https://host/path` uri into `(host, path)`; `path` keeps its
/// leading slash and is never empty.
#[must_use]
pub fn split_https_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    Some((&rest[..slash], &rest[slash..]))
}

/// Fallback MIME from a file extension (magic-byte sniffing wins first).
#[must_use]
pub fn mime_for_name(name: &str) -> &'static str {
    let ext = name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" => "text/plain",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// The unix-millisecond wall clock right now (wrapper for tests).
#[must_use]
pub fn now_ms() -> i64 {
    now_unix_ms()
}

/// Builds a test [`rustcord_proto::NodeId`].
#[cfg(test)]
fn test_node(byte: u8) -> rustcord_proto::NodeId {
    rustcord_proto::NodeId::from_bytes([byte; 32])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::pedantic)]

    use super::{
        avatar_color, cap_lines, ext_for_bytes, ext_for_mime_string, extract_invite, format_hhmm,
        format_size, initials, mime_for_name, sanitize_channel_name, should_group, split_https_url,
        test_node,
    };
    use rustcord_proto::{ChannelId, Message};

    fn message(author: rustcord_proto::NodeId, ts: i64) -> Message {
        let mut msg = Message::new(ChannelId::from_bytes([1u8; 16]), author, "привет");
        msg.ts_unix_ms = ts;
        msg
    }

    #[test]
    fn grouping_same_author_within_five_minutes() {
        let author = test_node(7);
        let other = test_node(8);
        let first = message(author, 1_000_000);
        // Same author, 4 minutes later: grouped.
        assert!(should_group(
            Some(&first),
            &message(author, first.ts_unix_ms + 4 * 60_000)
        ));
        // Same author, 6 minutes later: not grouped.
        assert!(!should_group(
            Some(&first),
            &message(author, first.ts_unix_ms + 6 * 60_000)
        ));
        // Different author: not grouped.
        assert!(!should_group(
            Some(&first),
            &message(other, first.ts_unix_ms + 1_000)
        ));
        // Out-of-order arrival: not grouped.
        assert!(!should_group(
            Some(&first),
            &message(author, first.ts_unix_ms - 1_000)
        ));
        // First message in a list: not grouped.
        assert!(!should_group(None, &first));
    }

    #[test]
    fn hhmm_formatting() {
        assert_eq!(format_hhmm(0), "00:00");
        assert_eq!(format_hhmm(13 * 3_600_000 + 45 * 60_000), "13:45");
        assert_eq!(format_hhmm((23 * 3600 + 59 * 60) * 1000), "23:59");
        assert_eq!(format_hhmm(-1_000), "00:00");
        assert_eq!(format_hhmm(26 * 3_600_000), "02:00");
    }

    #[test]
    fn channel_name_sanitizing() {
        assert_eq!(sanitize_channel_name("  #My Channel  "), "my-channel");
        assert_eq!(sanitize_channel_name("#games"), "games");
        assert_eq!(sanitize_channel_name("a/b\\c"), "a-b-c");
        assert_eq!(sanitize_channel_name("   "), "");
        assert_eq!(sanitize_channel_name("--dashes--"), "dashes");
    }

    #[test]
    fn invite_extraction_from_pasted_text() {
        let uri = "rustcord://aaa@1.2.3.4:47811#bbb?s=ccc";
        assert_eq!(
            extract_invite("вот ссылка: rustcord://aaa@1.2.3.4:47811#bbb?s=ccc — жми"),
            Some(uri.to_string())
        );
        assert_eq!(extract_invite(uri), Some(uri.to_string()));
        assert_eq!(extract_invite("нет тут ничего"), None);
    }

    #[test]
    fn avatar_color_is_deterministic() {
        let a = "1111111111111111111111111111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222222222222222222222222222";
        assert_eq!(avatar_color(a), avatar_color(a));
        assert_eq!(avatar_color(b), avatar_color(b));
        for color in [avatar_color(a), avatar_color(b)] {
            let rgb = (color.r(), color.g(), color.b());
            assert!(super::AVATAR_PALETTE.contains(&rgb), "color not in palette");
        }
    }

    #[test]
    fn byte_size_formatting() {
        assert_eq!(format_size(500), "500 B");
        assert_eq!(format_size(2048), "2.0 KB");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_size(2 * 1024 * 1024 * 1024), "2.0 GB");
    }

    #[test]
    fn initials_caps_and_extensions() {
        assert_eq!(initials("Иван Петров"), "ИП");
        assert_eq!(initials(""), "?");
        assert_eq!(cap_lines("a\nb\nc\nd", 2), "a\nb");
        assert_eq!(ext_for_bytes(b"\x89PNG\r\n\x1a\nrest"), "png");
        assert_eq!(ext_for_bytes(b"GIF89a-x"), "gif");
        assert_eq!(ext_for_bytes(b"nope"), "bin");
        assert_eq!(ext_for_mime_string("image/gif"), "gif");
        assert_eq!(
            split_https_url("https://media.tenor.com/x.gif"),
            Some(("media.tenor.com", "/x.gif"))
        );
        assert_eq!(split_https_url("http://a/b"), None);
        assert_eq!(mime_for_name("photo.jpeg"), "image/jpeg");
        assert_eq!(mime_for_name("archive.zip"), "application/octet-stream");
    }
}
