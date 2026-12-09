//! Network-dependent live tests. Run manually with
//! `cargo test -p rustcord-media -- --ignored`; they fail without
//! internet access and are never run in CI.

#[test]
#[ignore = "network-dependent: requires internet access"]
fn https_get_example_com() {
    let body = rustcord_media::http::http_get("example.com", "/").expect("https get example.com");
    let text = String::from_utf8(body).expect("utf8 body");
    assert!(
        text.contains("Example"),
        "expected example.com page content, got: {text}"
    );
}
