//! Tenor response mapping against a checked-in fixture, URL building and
//! client construction validation. No network access needed.

use rustcord_media::{TenorClient, build_query_path, parse_page, percent_encode};

const FIXTURE: &str = include_str!("fixtures/tenor_search.json");

#[test]
fn empty_api_key_is_rejected() {
    let err = TenorClient::new("").expect_err("empty key must fail");
    assert!(matches!(err, rustcord_media::MediaError::Config(_)));
    assert!(TenorClient::new(String::new()).is_err());
    assert!(TenorClient::new("   ").is_err());
}

#[test]
fn fixture_maps_three_results_and_next_cursor() {
    let page = parse_page(FIXTURE).expect("parse fixture");

    // The 4th fixture entry has no `gif` format and is skipped.
    assert_eq!(page.results.len(), 3);
    assert_eq!(page.next.as_deref(), Some("CABABCAFGRA"));

    let first = &page.results[0];
    assert_eq!(first.id, "1234567890123456789");
    assert_eq!(first.title, "Excited Cat Dance");
    assert_eq!(
        first.gif_url,
        "https://media.tenor.com/AbCdEfGhIjK/excited-cat-dance.gif"
    );
    assert_eq!(
        first.preview_url,
        "https://media.tenor.com/AbCdEfGhIjK/excited-cat-dance-tiny.gif"
    );
    assert_eq!((first.width, first.height), (498, 498));

    let second = &page.results[1];
    assert_eq!(second.id, "9876543210987654321");
    assert_eq!(
        second.preview_url,
        "https://media.tenor.com/QwErTyUiOp/thumbs-up-baby-tiny.gif"
    );
    assert_eq!((second.width, second.height), (498, 279));

    // Third result has no tinygif: preview falls back to the `preview`
    // format URL.
    let third = &page.results[2];
    assert_eq!(third.id, "5555555555555555555");
    assert_eq!(
        third.preview_url,
        "https://media.tenor.com/ZxCvBnMlKj/mind-blown-dog-preview.webp"
    );
    assert_eq!((third.width, third.height), (480, 270));
}

#[test]
fn url_builder_percent_encodes_values() {
    let path = build_query_path(
        "search",
        "SECRET-KEY_1.2~x",
        Some("cats & dogs/meow"),
        24,
        Some("CABABCAFGRA"),
    );
    assert_eq!(
        path,
        "/v2/search?key=SECRET-KEY_1.2~x&q=cats%20%26%20dogs%2Fmeow&limit=24&media_filter=gif,tinygif,preview&contentfilter=medium&pos=CABABCAFGRA"
    );
}

#[test]
fn url_builder_clamps_limit() {
    let low = build_query_path("search", "K", None, 0, None);
    assert!(low.contains("limit=1"), "limit 0 clamped to 1: {low}");
    let high = build_query_path("search", "K", None, 200, None);
    assert!(high.contains("limit=50"), "limit 200 clamped to 50: {high}");
}

#[test]
fn percent_encode_rfc3986_unreserved() {
    assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
    assert_eq!(percent_encode("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
}

#[test]
fn malformed_json_errors() {
    assert!(parse_page("not json").is_err());
    assert!(parse_page("{}").is_ok());
    assert_eq!(parse_page("{}").expect("empty page").results.len(), 0);
}
