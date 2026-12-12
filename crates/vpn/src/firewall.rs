//! Windows integration: firewall rules and the private network profile.
//!
//! Radmin-like behaviour: the virtual adapter is a first-class network, and the
//! app, its UDP port, the virtual subnet and ICMP are allowed in Windows
//! Firewall. Everything requires an elevated process.

use std::path::Path;
use std::process::Command;

use crate::VpnError;

/// What was configured during [`ensure_firewall`].
#[derive(Debug, Clone, Default)]
pub struct FirewallReport {
    /// Rules successfully (re)created.
    pub applied: usize,
    /// Rules that failed, with a short reason.
    pub failed: Vec<String>,
    /// Whether the network profile was switched to Private.
    pub private_network: bool,
}

#[cfg(windows)]
fn run(program: &str, args: &[String]) -> std::io::Result<std::process::ExitStatus> {
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
}

/// True when the current process is elevated.
#[must_use]
#[cfg(windows)]
pub fn is_elevated() -> bool {
    run("net", &["session".to_owned()]).is_ok_and(|status| status.success())
}

/// Non-Windows stub.
#[must_use]
#[cfg(not(windows))]
pub fn is_elevated() -> bool {
    false
}

/// Creates/refreshes firewall rules for the app, UDP 47811, the virtual subnet
/// and ICMP, then marks the adapter's network profile as Private.
///
/// # Errors
/// Returns [`VpnError::Elevation`] when the process is not elevated.
#[cfg(windows)]
#[allow(clippy::too_many_lines)]
pub fn ensure_firewall(exe: &Path) -> Result<FirewallReport, VpnError> {
    if !is_elevated() {
        return Err(VpnError::Elevation(
            "нужен запуск от имени администратора".to_owned(),
        ));
    }

    let exe = exe.display().to_string();
    let rules: [(&str, Vec<String>); 5] = [
        (
            "Cup-string-Cup App IN",
            vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                "name=Cup-string-Cup App IN".into(),
                "dir=in".into(),
                "action=allow".into(),
                format!("program=\"{exe}\""),
                "enable=yes".into(),
                "profile=any".into(),
            ],
        ),
        (
            "Cup-string-Cup App OUT",
            vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                "name=Cup-string-Cup App OUT".into(),
                "dir=out".into(),
                "action=allow".into(),
                format!("program=\"{exe}\""),
                "enable=yes".into(),
                "profile=any".into(),
            ],
        ),
        (
            "Cup-string-Cup UDP 47811",
            vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                "name=Cup-string-Cup UDP 47811".into(),
                "dir=in".into(),
                "action=allow".into(),
                "protocol=UDP".into(),
                "localport=47811".into(),
                "enable=yes".into(),
                "profile=any".into(),
            ],
        ),
        (
            "Cup-string-Cup Subnet",
            vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                "name=Cup-string-Cup Subnet".into(),
                "dir=in".into(),
                "action=allow".into(),
                "remoteip=10.144.0.0/16".into(),
                "enable=yes".into(),
                "profile=any".into(),
            ],
        ),
        (
            "Cup-string-Cup ICMP",
            vec![
                "advfirewall".into(),
                "firewall".into(),
                "add".into(),
                "rule".into(),
                "name=Cup-string-Cup ICMP".into(),
                "dir=in".into(),
                "action=allow".into(),
                "protocol=icmpv4:8,any".into(),
                "remoteip=10.144.0.0/16".into(),
                "enable=yes".into(),
                "profile=any".into(),
            ],
        ),
    ];

    let mut report = FirewallReport::default();
    for (name, args) in rules {
        let _ = run(
            "netsh",
            &[
                "advfirewall".to_owned(),
                "firewall".to_owned(),
                "delete".to_owned(),
                "rule".to_owned(),
                format!("name={name}"),
            ],
        );
        match run("netsh", &args) {
            Ok(status) if status.success() => report.applied += 1,
            _ => report.failed.push(name.to_owned()),
        }
    }

    report.private_network = set_network_private("Cup-string-Cup");
    Ok(report)
}

/// Non-Windows stub.
///
/// # Errors
/// Always [`VpnError::Unsupported`].
#[cfg(not(windows))]
pub fn ensure_firewall(_exe: &Path) -> Result<FirewallReport, VpnError> {
    Err(VpnError::Unsupported)
}

/// Switches the adapter's Windows network profile to Private so it is treated
/// as a trusted local network. Best effort.
#[must_use]
#[cfg(windows)]
pub fn set_network_private(alias: &str) -> bool {
    let script = format!(
        "for ($i=0; $i -lt 6; $i++) {{ try {{ Set-NetConnectionProfile -InterfaceAlias '{alias}' -NetworkCategory Private -ErrorAction Stop; exit 0 }} catch {{ Start-Sleep -Milliseconds 500 }} }}; exit 1"
    );
    run(
        "powershell",
        &[
            "-NoProfile".to_owned(),
            "-ExecutionPolicy".to_owned(),
            "Bypass".to_owned(),
            "-Command".to_owned(),
            script,
        ],
    )
    .is_ok_and(|status| status.success())
}

/// Non-Windows stub.
#[must_use]
#[cfg(not(windows))]
pub fn set_network_private(_alias: &str) -> bool {
    false
}
