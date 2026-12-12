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
    println!("cargo:rerun-if-changed=../../VERSION");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out = PathBuf::from(env::var("OUT_DIR").expect("out dir"));
    let ico = manifest_dir.join("../../assets/icon.ico");
    let ico = ico.canonicalize().unwrap_or(ico);
    let ico_text = ico.display().to_string().replace('\\', "/");

    let version = std::fs::read_to_string(manifest_dir.join("../../VERSION")).map_or_else(
        |_| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned()),
        |text| text.trim().to_owned(),
    );
    let mut parts = version
        .split('.')
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect::<Vec<_>>();
    while parts.len() < 4 {
        parts.push(0);
    }
    let version_commas = format!("{},{},{},{}", parts[0], parts[1], parts[2], parts[3]);

    let app_manifest = out.join("app.manifest");
    let manifest_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Cup-string-Cup" version="1.0.0.0"/>
  <description>Cup-string-Cup messenger</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
</assembly>
"#;
    let manifest_text = app_manifest.display().to_string().replace('\\', "/");

    let rc = out.join("cup.rc");
    let rc_text = format!(
        "1 ICON \"{ico_text}\"\n\
         1 24 \"{manifest_text}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {version_commas}\n\
         PRODUCTVERSION {version_commas}\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904b0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"Cup-string-Cup\"\n\
               VALUE \"FileDescription\", \"Cup-string-Cup messenger\"\n\
               VALUE \"FileVersion\", \"{version}\"\n\
               VALUE \"InternalName\", \"cup-string-cup\"\n\
               VALUE \"OriginalFilename\", \"cup-string-cup.exe\"\n\
               VALUE \"ProductName\", \"Cup-string-Cup\"\n\
               VALUE \"ProductVersion\", \"{version}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x409, 1200\n\
           END\n\
         END\n"
    );
    if std::fs::write(&app_manifest, manifest_xml).is_err() || std::fs::write(&rc, rc_text).is_err()
    {
        println!("cargo:warning=cup: cannot write resource script");
        return;
    }

    let obj = out.join("cup_icon.o");
    if embed_with_sdk(&rc, &obj) || embed_with_windres(&rc, &obj) {
        println!("cargo:rustc-link-arg={}", obj.display());
    } else {
        println!("cargo:warning=cup: no resource compiler; resources skipped");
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
