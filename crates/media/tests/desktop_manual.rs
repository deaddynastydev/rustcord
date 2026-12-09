//! Manual desktop tests that need an interactive GUI session (clipboard,
//! monitors). Run manually with
//! `cargo test -p rustcord-media -- --ignored`; CI only compiles them.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

#[test]
#[ignore = "manual: opens the real system clipboard"]
fn clipboard_text_round_trip() {
    let mut clipboard = rustcord_media::Clipboard::new().expect("open clipboard");
    clipboard.write_text("rustcord").expect("write text");
    assert_eq!(
        clipboard.read_text().expect("read text").as_deref(),
        Some("rustcord")
    );
}

#[test]
#[ignore = "manual: requires an interactive desktop session"]
fn list_monitors_and_capture_first() {
    let monitors = rustcord_media::Screenshot::monitors().expect("list monitors");
    assert!(!monitors.is_empty(), "at least one monitor expected");
    for monitor in &monitors {
        assert!(monitor.width > 0 && monitor.height > 0);
        assert!(monitor.scale > 0.0);
    }
    let first = monitors[0].id;
    let shot = rustcord_media::Screenshot::capture_monitor(first).expect("capture monitor");
    assert_eq!(rustcord_media::sniff_mime(&shot.bytes), Some("image/png"));
    assert_eq!(
        (shot.width, shot.height),
        (monitors[0].width, monitors[0].height)
    );
}
