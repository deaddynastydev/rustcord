//! Cup-string-Cup installer: a single self-contained `setup.exe`.
//!
//! * per-user install into `%LOCALAPPDATA%\Programs\Cup-string-Cup` (no UAC);
//! * Start-menu and desktop shortcuts;
//! * an entry in "Apps & features" (`HKCU\...\Uninstall`);
//! * `--uninstall` removes everything again (the setup copies itself into the
//!   install directory as `uninstall.exe`).
//!
//! `--silent` and `--dir <path>` exist for automated tests: they skip every
//! dialog and install exactly where asked.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(
    clippy::missing_errors_doc,
    clippy::must_use_candidate,
    clippy::module_name_repetitions,
    clippy::too_many_lines,
    clippy::doc_markdown
)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const APP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cup-string-cup.exe"));
const WINTUN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wintun.dll"));
const README: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/README.md"));
const UNBLOCK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/UNBLOCK.cmd"));
const RUN_ADMIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/RUN-AS-ADMIN.cmd"));
const VERSION: &str = include_str!(concat!(env!("OUT_DIR"), "/version.txt"));

const APP_NAME: &str = "Cup-string-Cup";
const EXE_NAME: &str = "cup-string-cup.exe";

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let silent = args.iter().any(|arg| arg == "--silent");
    let dir = arg_value(&args, "--dir").map_or_else(default_dir, PathBuf::from);

    if args.iter().any(|arg| arg == "--uninstall") {
        uninstall(&dir, silent);
        return;
    }

    let portable = args.iter().any(|arg| arg == "--portable");

    if !silent
        && !ask(
            &format!(
                "Установить {APP_NAME} {VERSION} в\n{}\n\nНачать установку?",
                dir.display()
            ),
            true,
        )
    {
        return;
    }

    let result = if portable {
        extract(&dir)
    } else {
        install(&dir)
    };
    match result {
        Ok(()) => {
            if !silent {
                let run = ask(
                    &format!(
                        "{APP_NAME} {VERSION} установлен.\n\nЗапустить сейчас?\n\nПапка: {}",
                        dir.display()
                    ),
                    true,
                );
                if run {
                    let _ = Command::new(dir.join(EXE_NAME)).spawn();
                }
            }
        }
        Err(err) => {
            if !silent {
                ask(&format!("Не удалось установить:\n{err}"), false);
            }
            std::process::exit(1);
        }
    }
}

/// Full install: files, shortcuts, registry and an uninstaller copy.
fn install(dir: &Path) -> Result<(), String> {
    extract(dir)?;

    let self_exe =
        env::current_exe().map_err(|err| format!("не удалось найти установщик: {err}"))?;
    if self_exe != dir.join("uninstall.exe") {
        fs::copy(&self_exe, dir.join("uninstall.exe"))
            .map_err(|err| format!("uninstaller: {err}"))?;
    }

    let exe = dir.join(EXE_NAME);
    run_ps(&shortcut_script(&exe, dir));
    register(dir);
    Ok(())
}

/// Writes the application files; nothing is registered anywhere.
fn extract(dir: &Path) -> Result<(), String> {
    if APP.is_empty() || WINTUN.is_empty() {
        return Err(
            "payload missing: rebuild with `cargo build --release -p rustcord-app` first"
                .to_owned(),
        );
    }
    fs::create_dir_all(dir)
        .map_err(|err| format!("не удалось создать {}: {err}", dir.display()))?;

    write(&dir.join(EXE_NAME), APP)?;
    write(&dir.join("wintun.dll"), WINTUN)?;
    if !README.is_empty() {
        write(&dir.join("README.md"), README)?;
    }
    write(&dir.join("UNBLOCK.cmd"), UNBLOCK)?;
    write(&dir.join("RUN-AS-ADMIN.cmd"), RUN_ADMIN)
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|err| format!("{}: {err}", path.display()))
}

/// Where the app goes by default: per-user, so no elevation is required.
fn default_dir() -> PathBuf {
    env::var("LOCALAPPDATA").map_or_else(
        |_| PathBuf::from(r"C:\Cup-string-Cup"),
        |base| install_dir(&base),
    )
}

fn install_dir(local_app_data: &str) -> PathBuf {
    Path::new(local_app_data).join("Programs").join(APP_NAME)
}

/// PowerShell that (re)creates the desktop and Start-menu shortcuts.
fn shortcut_script(exe: &Path, dir: &Path) -> String {
    let exe = escape_ps(&exe.display().to_string());
    let dir = escape_ps(&dir.display().to_string());
    format!(
        "$ws = New-Object -ComObject WScript.Shell; \
         $paths = @(\"$env:USERPROFILE\\Desktop\\{APP_NAME}.lnk\", \
         \"$env:APPDATA\\Microsoft\\Windows\\Start Menu\\Programs\\{APP_NAME}.lnk\"); \
         foreach ($p in $paths) {{ \
           $s = $ws.CreateShortcut($p); \
           $s.TargetPath = '{exe}'; \
           $s.WorkingDirectory = '{dir}'; \
           $s.IconLocation = '{exe},0'; \
           $s.Description = '{APP_NAME}'; \
           $s.Save() }}"
    )
}

/// PowerShell that writes the "Apps & features" entry for the current user.
fn registry_script(dir: &Path) -> String {
    let key = r"HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Cup-string-Cup";
    let dir_text = escape_ps(&dir.display().to_string());
    let exe = escape_ps(&dir.join(EXE_NAME).display().to_string());
    let uninstall = escape_ps(&format!(
        "\"{}\" --uninstall",
        dir.join("uninstall.exe").display()
    ));
    let version = VERSION.trim();
    format!(
        "$k = '{key}'; New-Item -Path $k -Force | Out-Null; \
         Set-ItemProperty -Path $k -Name DisplayName -Value '{APP_NAME}'; \
         Set-ItemProperty -Path $k -Name DisplayVersion -Value '{version}'; \
         Set-ItemProperty -Path $k -Name Publisher -Value '{APP_NAME}'; \
         Set-ItemProperty -Path $k -Name InstallLocation -Value '{dir_text}'; \
         Set-ItemProperty -Path $k -Name DisplayIcon -Value '{exe}'; \
         Set-ItemProperty -Path $k -Name UninstallString -Value '{uninstall}'; \
         Set-ItemProperty -Path $k -Name QuietUninstallString -Value '{uninstall}'; \
         Set-ItemProperty -Path $k -Name NoModify -Value 1 -Type DWord; \
         Set-ItemProperty -Path $k -Name NoRepair -Value 1 -Type DWord; \
         Set-ItemProperty -Path $k -Name EstimatedSize -Value 24000 -Type DWord"
    )
}

fn register(dir: &Path) {
    run_ps(&registry_script(dir));
}

fn uninstall(dir: &Path, silent: bool) {
    if !silent
        && !ask(
            &format!(
                "Удалить {APP_NAME}?\n\nПапка: {}\n\nСообщения и настройки останутся.",
                dir.display()
            ),
            true,
        )
    {
        return;
    }

    let _ = run(&[
        "taskkill".to_owned(),
        "/IM".to_owned(),
        EXE_NAME.to_owned(),
        "/F".to_owned(),
    ]);
    run_ps(&format!(
        "Remove-Item -LiteralPath \"$env:USERPROFILE\\Desktop\\{APP_NAME}.lnk\", \
         \"$env:APPDATA\\Microsoft\\Windows\\Start Menu\\Programs\\{APP_NAME}.lnk\" \
         -ErrorAction SilentlyContinue"
    ));
    run_ps(
        "Remove-Item -Path 'HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Cup-string-Cup' -Recurse -Force -ErrorAction SilentlyContinue",
    );

    // The uninstaller cannot delete the directory it runs from: let a detached
    // shell wait for this process to exit, then remove it.
    let _ = Command::new("cmd")
        .args([
            "/C",
            "timeout",
            "/t",
            "2",
            ">nul",
            "&",
            "rmdir",
            "/s",
            "/q",
            &dir.display().to_string(),
        ])
        .spawn();

    if !silent {
        ask(&format!("{APP_NAME} удалён."), false);
    }
}

/// Yes/No (or OK) dialog; `default_yes` only affects the wording.
fn ask(text: &str, yes_no: bool) -> bool {
    let flags = if yes_no { "YesNo" } else { "OK" };
    let icon = if yes_no { "Question" } else { "Information" };
    let text = escape_ps(text);
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         $r = [System.Windows.Forms.MessageBox]::Show('{text}', '{APP_NAME}', '{flags}', '{icon}'); \
         Write-Output $r"
    );
    run_ps_capture(&script).trim().eq_ignore_ascii_case("yes")
}

fn run_ps(script: &str) {
    let _ = run_ps_capture(script);
}

fn run_ps_capture(script: &str) -> String {
    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .creation_flags_no_window()
        .output();
    output
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
}

fn run(command: &[String]) -> bool {
    let Some((program, args)) = command.split_first() else {
        return false;
    };
    Command::new(program)
        .args(args)
        .creation_flags_no_window()
        .status()
        .is_ok_and(|status| status.success())
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|arg| arg == flag)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn escape_ps(text: &str) -> String {
    text.replace('\'', "''")
}

#[cfg(windows)]
trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

#[cfg(windows)]
impl NoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

#[cfg(not(windows))]
trait NoWindow {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

#[cfg(not(windows))]
impl NoWindow for Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_path_is_per_user() {
        let dir = install_dir(r"C:\Users\me\AppData\Local");
        assert!(dir.ends_with(r"Programs\Cup-string-Cup"));
    }

    #[test]
    fn shortcuts_target_the_app() {
        let script = shortcut_script(
            Path::new(r"C:\Apps\Cup\cup-string-cup.exe"),
            Path::new(r"C:\Apps\Cup"),
        );
        assert!(script.contains("Cup-string-Cup.lnk"));
        assert!(script.contains(r"C:\Apps\Cup\cup-string-cup.exe"));
        assert!(script.contains("Start Menu"));
    }

    #[test]
    fn registry_mentions_uninstaller_and_version() {
        let script = registry_script(Path::new(r"C:\Apps\Cup"));
        assert!(script.contains("DisplayVersion"));
        assert!(script.contains(VERSION.trim()));
        assert!(script.contains("uninstall.exe"));
        assert!(script.contains("--uninstall"));
        assert!(script.contains("HKCU:\\Software"));
    }

    #[test]
    fn payload_is_embedded() {
        assert!(APP.len() > 1_000_000, "app payload is {} bytes", APP.len());
        assert!(WINTUN.len() > 100_000, "wintun payload");
    }

    #[test]
    fn quotes_are_escaped_for_powershell() {
        assert_eq!(escape_ps("it's"), "it''s");
    }
}
