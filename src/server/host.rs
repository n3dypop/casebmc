//! Upkeep of the host: the daily apt upgrade (`host.upgrade.enable`, off by
//! default), shown as the watched service `host-upgrade`.
//!
//! `casebmc-host-upgrade.timer` runs `__host-upgrade` every day: `apt-get
//! update`, then `upgrade --with-new-pkgs`, keeping changed configuration
//! files. Upgrades that remove packages (`full-upgrade`) are held back and
//! reported; nothing reboots. `casebmc-host-status.timer` renews the state
//! every 30 minutes, so a reboot needed by any upgrade (also
//! unattended-upgrades) shows within that time.

use super::{run_captured, Dirs};
use crate::util::{atomic_write, local_datetime, unix_secs};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The name of the state file, reserved among stack names.
pub const SERVICE: &str = "host-upgrade";
/// The result of the last upgrade, kept across reboots.
pub const LAST: &str = "/var/lib/casebmc-server/host-upgrade.json";
const REBOOT_REQUIRED: &str = "/run/reboot-required";
/// casebmc-host-status.timer renews the state every 30 minutes.
const STATE_STALE_AFTER: u64 = 3600;
/// No good upgrade for this long counts as a problem.
const OVERDUE: u64 = 3 * 86400;
const APT_OPTS: [&str; 7] =
    ["-q", "-o", "DPkg::Lock::Timeout=600", "-o", "Dpkg::Options::=--force-confdef", "-o", "Dpkg::Options::=--force-confold"];

/// What the last upgrade did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Last {
    pub time: u64,
    pub ok: bool,
    /// Time of the last upgrade that worked.
    pub last_ok: u64,
    pub upgraded: Vec<String>,
    /// Upgrades that would remove packages, left for `apt full-upgrade`.
    pub held: Vec<String>,
    pub message: String,
}

/// The packages `apt-get -s` would install (`Inst <name> ...` lines).
pub fn simulated(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.strip_prefix("Inst ")).filter_map(|l| l.split_whitespace().next()).map(String::from).collect()
}

fn apt(args: &[&str]) -> Command {
    let mut c = Command::new("apt-get");
    c.args(APT_OPTS).args(args).env("DEBIAN_FRONTEND", "noninteractive").stdin(Stdio::null());
    c
}

/// Runs apt with its output in ours (the journal).
fn apt_run(args: &[&str]) -> Result<(), String> {
    match apt(args).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("apt-get {} failed ({})", args.join(" "), s)),
        Err(e) => Err(format!("cannot run apt-get: {}", e)),
    }
}

fn apt_simulate(args: &[&str]) -> Result<Vec<String>, String> {
    let mut c = Command::new("apt-get");
    c.arg("-s").args(args).env("DEBIAN_FRONTEND", "noninteractive");
    let o = run_captured(c, Duration::from_secs(600));
    if o.ok {
        Ok(simulated(&o.stdout))
    } else {
        Err(format!("apt-get -s {}: {}", args.join(" "), o.message))
    }
}

/// Upgrades now; the result is kept in `last_path`.
pub fn upgrade(last_path: &Path) -> Last {
    let before = read_last(last_path).unwrap_or_default();
    let mut last = Last { time: unix_secs(), last_ok: before.last_ok, ..Last::default() };
    let r = (|| -> Result<(), String> {
        apt_run(&["update"])?;
        last.upgraded = apt_simulate(&["--with-new-pkgs", "upgrade"])?;
        if last.upgraded.is_empty() {
            println!("nothing to upgrade");
        } else {
            println!("upgrading: {}", last.upgraded.join(" "));
            apt_run(&["-y", "--with-new-pkgs", "upgrade"])?;
        }
        last.held = apt_simulate(&["full-upgrade"])?;
        if !last.held.is_empty() {
            println!("<4>held back, as they remove packages (run apt full-upgrade): {}", last.held.join(" "));
        }
        if let Err(e) = apt_run(&["-y", "autoclean"]) {
            println!("<4>{}", e);
        }
        Ok(())
    })();
    match r {
        Ok(()) => {
            last.ok = true;
            last.last_ok = last.time;
        }
        Err(e) => {
            println!("<3>{}", e);
            last.message = e;
        }
    }
    if let Some(pkgs) = reboot_required(Path::new(REBOOT_REQUIRED)) {
        println!("<4>a reboot is needed{}", if pkgs.is_empty() { String::new() } else { format!(": {}", pkgs) });
    }
    if let Some(dir) = last_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let body = serde_json::to_vec(&last).unwrap_or_default();
    if let Err(e) = atomic_write(last_path, &body, 0o644) {
        println!("<4>cannot write {}: {}", last_path.display(), e);
    }
    last
}

pub fn read_last(path: &Path) -> Option<Last> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `Some(packages)` when a reboot is needed (`/run/reboot-required`).
fn reboot_required(flag: &Path) -> Option<String> {
    if !flag.exists() {
        return None;
    }
    let pkgs = std::fs::read_to_string(flag.with_extension("pkgs")).unwrap_or_default();
    let mut v: Vec<&str> = pkgs.split_whitespace().collect();
    v.sort();
    v.dedup();
    Some(v.join(" "))
}

/// The state shown for the upgrades, and why.
pub fn judge(last: Option<&Last>, reboot: Option<&str>, now: u64) -> (&'static str, String) {
    let Some(last) = last else {
        return match reboot {
            Some(p) => ("down", format!("reboot needed {}", p).trim().to_string()),
            None => ("starting", "no upgrade yet".into()),
        };
    };
    if !last.ok {
        return ("down", format!("upgrade failed: {}", last.message));
    }
    if let Some(p) = reboot {
        return ("down", format!("reboot needed {}", p).trim().to_string());
    }
    if now.saturating_sub(last.last_ok) > OVERDUE {
        return ("down", format!("no upgrade for {} days", now.saturating_sub(last.last_ok) / 86400));
    }
    let when = local_datetime(last.time);
    let detail = if !last.held.is_empty() {
        format!("held back: {}", last.held.join(" "))
    } else if !last.upgraded.is_empty() {
        format!("{} upgraded {}", last.upgraded.len(), &when[..16])
    } else {
        format!("up to date {}", &when[..16])
    };
    ("up", detail)
}

/// Writes the state file, or removes it when upgrades are off.
pub fn refresh(dirs: &Dirs, enabled: bool, last_path: &Path) -> Result<(), String> {
    let path = dirs.state_file(SERVICE);
    if !enabled {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {}", path.display(), e)),
            _ => Ok(()),
        };
    }
    let now = unix_secs();
    let reboot = reboot_required(Path::new(REBOOT_REQUIRED));
    let (state, detail) = judge(read_last(last_path).as_ref(), reboot.as_deref(), now);
    let old: Option<Value> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let since = match old {
        Some(o) if o["state"].as_str() == Some(state) => o["since"].as_u64().unwrap_or(now),
        _ => now,
    };
    let body = json!({
        "state": state,
        "since": since,
        "checked": now,
        "stale_after": STATE_STALE_AFTER,
        "label": "upgrade",
        "detail": detail,
    });
    std::fs::create_dir_all(&dirs.state).map_err(|e| format!("{}: {}", dirs.state.display(), e))?;
    atomic_write(&path, body.to_string().as_bytes(), 0o644).map_err(|e| format!("{}: {}", path.display(), e))
}

/// `casebmc stack host status`.
pub fn status(enabled: bool, last_path: &Path) -> String {
    let mut out = format!("daily upgrade: {}\n", if enabled { "on" } else { "off (host.upgrade.enable)" });
    match read_last(last_path) {
        None => out.push_str("last upgrade: none\n"),
        Some(l) => {
            out.push_str(&format!(
                "last upgrade: {} ({})\n",
                local_datetime(l.time),
                if l.ok { "done".to_string() } else { format!("failed: {}", l.message) }
            ));
            if l.last_ok != 0 && l.last_ok != l.time {
                out.push_str(&format!("last good one: {}\n", local_datetime(l.last_ok)));
            }
            if !l.upgraded.is_empty() {
                out.push_str(&format!("upgraded: {}\n", l.upgraded.join(" ")));
            }
            if !l.held.is_empty() {
                out.push_str(&format!("held back (apt full-upgrade): {}\n", l.held.join(" ")));
            }
        }
    }
    match reboot_required(Path::new(REBOOT_REQUIRED)) {
        Some(p) => out.push_str(&format!("reboot needed{}\n", if p.is_empty() { String::new() } else { format!(": {}", p) })),
        None => out.push_str("no reboot needed\n"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulated_installs() {
        let out = "Reading package lists...\nInst libc6 [2.36-9] (2.36-9+deb12u10 Debian:12.11/stable [arm64])\n\
                   Conf libc6 (2.36-9+deb12u10 Debian:12.11/stable [arm64])\nInst docker-ce [5:28.0] (5:28.1 Docker [arm64])\n";
        assert_eq!(simulated(out), ["libc6", "docker-ce"]);
        assert!(simulated("0 upgraded, 0 newly installed\n").is_empty());
    }

    #[test]
    fn verdicts() {
        let now = 1_800_000_000;
        assert_eq!(judge(None, None, now).0, "starting");
        assert_eq!(judge(None, Some("linux-image"), now), ("down", "reboot needed linux-image".into()));
        let good = Last { time: now - 60, ok: true, last_ok: now - 60, ..Last::default() };
        assert_eq!(judge(Some(&good), None, now).0, "up");
        assert!(judge(Some(&good), None, now).1.starts_with("up to date "));
        assert_eq!(judge(Some(&good), Some(""), now), ("down", "reboot needed".into()));
        let held = Last { held: vec!["a".into(), "b".into()], ..good.clone() };
        assert_eq!(judge(Some(&held), None, now).1, "held back: a b");
        let failed = Last { ok: false, message: "apt-get update failed".into(), ..good.clone() };
        assert_eq!(judge(Some(&failed), None, now), ("down", "upgrade failed: apt-get update failed".into()));
        let old = Last { time: now - 4 * 86400, last_ok: now - 4 * 86400, ..good };
        assert_eq!(judge(Some(&old), None, now), ("down", "no upgrade for 4 days".into()));
    }

    #[test]
    fn state_file_follows_the_switch() {
        let d = tempfile::tempdir().unwrap();
        let dirs = Dirs { stacks: d.path().join("stacks"), state: d.path().join("run") };
        let last = d.path().join("last.json");
        refresh(&dirs, true, &last).unwrap();
        let raw = std::fs::read(dirs.state_file(SERVICE)).unwrap();
        let s = crate::services::parse(SERVICE, "f", Ok(&raw), None, unix_secs() + 3000, 60);
        // Its own stale_after keeps it fresh between the 30-minute renewals.
        assert_eq!((s.label.as_str(), s.error), ("upgrade", None));
        std::fs::write(&last, serde_json::to_vec(&Last { time: 1, ok: false, message: "x".into(), ..Last::default() }).unwrap()).unwrap();
        refresh(&dirs, true, &last).unwrap();
        assert!(std::fs::read_to_string(dirs.state_file(SERVICE)).unwrap().contains("upgrade failed: x"));
        refresh(&dirs, false, &last).unwrap();
        assert!(!dirs.state_file(SERVICE).exists());
        refresh(&dirs, false, &last).unwrap();
        assert!(status(false, &last).contains("failed: x"));
    }
}
