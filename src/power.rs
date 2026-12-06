//! Power off and reboot through systemd-logind, over D-Bus ([`crate::dbus`]).
//!
//! casebmcd runs unprivileged; the packaged polkit rule lets the `casebmc`
//! user call logind's PowerOff/Reboot. Inhibitors (backups, upgrades) are
//! respected unless the battery is about to run out: a lock that blocks
//! shutdown refuses the request, as `systemctl --check-inhibitors=yes` does.

use crate::dbus::{Arg, Connection, Value};
use std::path::Path;
use std::time::Duration;

const LOGIND: &str = "org.freedesktop.login1";
const LOGIND_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SYSTEM_BUS: &str = "/run/dbus/system_bus_socket";
/// logind's flag to go ahead despite inhibitors (`SD_LOGIND_SKIP_INHIBITORS`).
const SKIP_INHIBITORS: u64 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    PowerOff,
    Reboot,
}

impl Kind {
    fn method(self) -> &'static str {
        match self {
            Kind::PowerOff => "PowerOff",
            Kind::Reboot => "Reboot",
        }
    }
}

/// The inhibitors that block a shutdown, as `who (why)`, from logind's
/// `ListInhibitors` (`a(ssssuu)`: what, who, why, mode, uid, pid).
pub fn blocking(list: &Value) -> Vec<String> {
    let field = |i: &Value, n: usize| i.list().get(n).map_or("", Value::str).to_string();
    list.list()
        .iter()
        .filter(|i| field(i, 0).split(':').any(|w| w == "shutdown") && field(i, 3) == "block")
        .map(|i| format!("{} ({})", field(i, 1), field(i, 2)))
        .collect()
}

/// Asks logind to power off or reboot. Returns an error message if refused.
pub fn request(kind: Kind, ignore_inhibitors: bool, reason: &str, dry_run: bool) -> Result<(), String> {
    log::warn!("{:?} requested ({}){}", kind, reason, if ignore_inhibitors { ", inhibitors ignored" } else { "" });
    if dry_run {
        return Ok(());
    }
    // polkit may take a while to answer.
    let mut c = Connection::open(Path::new(SYSTEM_BUS), true, Some(Duration::from_secs(30))).map_err(|e| format!("system bus: {}", e))?;
    let mut call = |member: &str, args: &[Arg]| c.call(LOGIND, LOGIND_PATH, MANAGER, member, args);
    if !ignore_inhibitors {
        let list = call("ListInhibitors", &[]).map_err(|e| format!("logind: {}", e))?;
        let b = list.first().map(blocking).unwrap_or_default();
        if !b.is_empty() {
            return Err(format!("inhibited by {}", b.join(", ")));
        }
    }
    let with_flags = format!("{}WithFlags", kind.method());
    let flags = if ignore_inhibitors { SKIP_INHIBITORS } else { 0 };
    // `...WithFlags` is in logind 248 and later (Bookworm has 252).
    let r = match call(&with_flags, &[Arg::U64(flags)]) {
        // logind before 256 has no SKIP_INHIBITORS; it goes ahead anyway
        // when polkit allows the `...-ignore-inhibit` action.
        Err(e) if flags != 0 && e.name == "org.freedesktop.DBus.Error.InvalidArgs" => call(&with_flags, &[Arg::U64(0)]),
        r => r,
    };
    r.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_blocking_shutdown_inhibitors_refuse() {
        let inhibitor = |what: &str, who: &str, mode: &str| {
            Value::List(vec![
                Value::Str(what.into()),
                Value::Str(who.into()),
                Value::Str("why".into()),
                Value::Str(mode.into()),
                Value::U32(0),
                Value::U32(1),
            ])
        };
        let list = Value::List(vec![
            inhibitor("shutdown:sleep", "backup", "block"),
            inhibitor("shutdown", "NetworkManager", "delay"),
            inhibitor("sleep:idle", "player", "block"),
        ]);
        assert_eq!(blocking(&list), ["backup (why)"]);
        assert!(blocking(&Value::List(vec![])).is_empty());
        assert_eq!((Kind::PowerOff.method(), Kind::Reboot.method()), ("PowerOff", "Reboot"));
    }
}
