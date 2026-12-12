//! Embeds the release build of the messenger and its runtime DLL into the
//! installer, so `cup-string-cup-setup.exe` is a single self-contained file.
//!
//! The payload is taken from `target/release`; when it is missing (fresh clone,
//! debug `cargo check`) an empty stub is embedded and the installer reports it
//! at runtime instead of failing to compile.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=../../VERSION");

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let target = manifest.join("../../target/release");

    for (name, required) in [("cup-string-cup.exe", true), ("wintun.dll", true)] {
        println!("cargo:rerun-if-changed={}", target.join(name).display());
        let src = target.join(name);
        let dst = out.join(name);
        if copy(&src, &dst).is_err() {
            if required {
                println!(
                    "cargo:warning=cup-setup: {} is missing; build rustcord-app --release first",
                    src.display()
                );
            }
            let _ = fs::write(&dst, b"");
        }
    }

    // Extras shipped next to the app come from the repository, not the target
    // directory, so they are always present.
    for (src, dst) in [
        (manifest.join("../../README.md"), "README.md"),
        (manifest.join("../../release/UNBLOCK.cmd"), "UNBLOCK.cmd"),
        (
            manifest.join("../../release/RUN-AS-ADMIN.cmd"),
            "RUN-AS-ADMIN.cmd",
        ),
    ] {
        println!("cargo:rerun-if-changed={}", src.display());
        if copy(&src, &out.join(dst)).is_err() {
            let _ = fs::write(out.join(dst), b"");
        }
    }

    let version = fs::read_to_string(manifest.join("../../VERSION"))
        .map_or_else(|_| "0.0.0".to_owned(), |text| text.trim().to_owned());
    let _ = fs::write(out.join("version.txt"), version);
}

fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::copy(src, dst).map(|_| ())
}
