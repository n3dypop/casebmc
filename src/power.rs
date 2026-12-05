//! Power off and reboot through systemd-logind.
//!
//! casebmcd runs unprivileged; the packaged polkit rule lets the `casebmc`
//! user call logind's PowerOff/Reboot. Inhibitors (backups, upgrades) are
//! respected unless the battery is about to run out.

use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    PowerOff,
    Reboot,
}

pub fn command(kind: Kind, ignore_inhibitors: bool) -> Vec<String> {
    let mut c = vec![
        "systemctl".to_string(),
        match kind {
            Kind::PowerOff => "poweroff",
            Kind::Reboot => "reboot",
        }
        .to_string(),
        "--no-wall".to_string(),
    ];
    c.push(format!("--check-inhibitors={}", if ignore_inhibitors { "no" } else { "yes" }));
    c
}

/// Asks systemd to power off or reboot. Returns an error message if refused.
pub fn request(kind: Kind, ignore_inhibitors: bool, reason: &str, dry_run: bool) -> Result<(), String> {
    let argv = command(kind, ignore_inhibitors);
    log::warn!("{:?} requested ({}): {}", kind, reason, argv.join(" "));
    if dry_run {
        return Ok(());
    }
    let out = Command::new(&argv[0]).args(&argv[1..]).output().map_err(|e| format!("cannot run systemctl: {}", e))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(command(Kind::PowerOff, false).join(" "), "systemctl poweroff --no-wall --check-inhibitors=yes");
        assert_eq!(command(Kind::Reboot, true).join(" "), "systemctl reboot --no-wall --check-inhibitors=no");
    }
}
