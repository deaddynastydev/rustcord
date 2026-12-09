//! Embeds the application icon into the Windows executable.
//!
//! The runtime window/taskbar icon is set from `assets/icon.png` in `main.rs`;
//! this build script additionally compiles `assets/icon.ico` into a COFF
//! resource object and links it, so Explorer shows the logo on the `.exe`.
//!
//! It prefers the Windows SDK `rc.exe` (which needs no C preprocessor) and
//! converts the resulting `.res` with `cvtres.exe`; when the SDK is missing it
//! falls back to GNU `windres`.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let ico = manifest.join("../../assets/icon.ico");
    let ico = ico.canonicalize().unwrap_or(ico);
    let ico_text = ico.display().to_string().replace('\\', "/");

    let rc = out.join("rustcord.rc");
    if std::fs::write(&rc, format!("1 ICON \"{ico_text}\"\n")).is_err() {
        println!("cargo:warning=rustcord: cannot write icon resource script");
        return;
    }

    let obj = out.join("rustcord_icon.o");
    if embed_with_sdk(&rc, &obj) || embed_with_windres(&rc, &obj) {
        println!("cargo:rustc-link-arg={}", obj.display());
    } else {
        println!("cargo:warning=rustcord: no resource compiler; exe icon skipped");
    }
}

/// `rc.exe` from the Windows SDK, then `windres -J res` (or .NET `cvtres`)
/// to turn the `.res` into a COFF object.
fn embed_with_sdk(rc_script: &Path, obj: &Path) -> bool {
    let Some(rc_exe) = find_in_kits("rc.exe") else {
        return false;
    };
    let res = obj.with_extension("res");

    let compiled = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg(rc_script)
        .status();
    if !matches!(compiled, Ok(status) if status.success()) || !res.exists() {
        return false;
    }

    if let Some(windres) = find_windres() {
        let tools = windres.parent().map(Path::to_path_buf).unwrap_or_default();
        let path = env::var("PATH").unwrap_or_default();
        let converted = Command::new(&windres)
            .env("PATH", format!("{};{path}", tools.display()))
            .arg("-J")
            .arg("res")
            .arg("-O")
            .arg("coff")
            .arg("-i")
            .arg(&res)
            .arg("-o")
            .arg(obj)
            .status();
        if matches!(converted, Ok(status) if status.success()) && obj.exists() {
            return true;
        }
    }

    let Some(cvtres) = find_cvtres() else {
        return false;
    };
    let converted = Command::new(&cvtres)
        .arg("/nologo")
        .arg("/machine:x64")
        .arg(format!("/out:{}", obj.display()))
        .arg(&res)
        .status();
    matches!(converted, Ok(status) if status.success()) && obj.exists()
}

fn find_cvtres() -> Option<PathBuf> {
    let candidates = [
        r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\cvtres.exe",
        r"C:\Windows\Microsoft.NET\Framework\v4.0.30319\cvtres.exe",
    ];
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|path| path.exists())
}

/// GNU `windres` fallback (needs `as.exe` and a working preprocessor on PATH).
fn embed_with_windres(rc_script: &Path, obj: &Path) -> bool {
    let Some(windres) = find_windres() else {
        return false;
    };
    let tools = windres.parent().map(Path::to_path_buf).unwrap_or_default();
    let path = env::var("PATH").unwrap_or_default();
    let path_with_tools = format!("{};{path}", tools.display());

    let status = Command::new(&windres)
        .env("PATH", path_with_tools)
        .arg("-O")
        .arg("coff")
        .arg("-i")
        .arg(rc_script)
        .arg("-o")
        .arg(obj)
        .status();
    matches!(status, Ok(status) if status.success()) && obj.exists()
}

fn find_in_kits(tool: &str) -> Option<PathBuf> {
    let mut roots = vec![
        PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin"),
        PathBuf::from(r"C:\Program Files\Windows Kits\10\bin"),
    ];
    if let Ok(dir) = env::var("ProgramFiles(x86)") {
        roots.push(
            PathBuf::from(dir)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    }
    if let Ok(dir) = env::var("ProgramFiles") {
        roots.push(
            PathBuf::from(dir)
                .join("Windows Kits")
                .join("10")
                .join("bin"),
        );
    }
    for root in roots {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut versions: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for version in versions {
            let candidate = version.join("x64").join(tool);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

fn find_windres() -> Option<PathBuf> {
    if let Ok(path) = env::var("WINDRES") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Some(path);
        }
    }
    let home = env::var("USERPROFILE").ok()?;
    let candidate = PathBuf::from(home).join(".rustcord-tools/bin/windres.exe");
    candidate.exists().then_some(candidate)
}
