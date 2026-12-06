//! Moving from pironman5, the vendor's software: finding it running,
//! importing its settings (`migrate`) and removing it (`purge`).

pub mod migrate;
pub mod purge;

use crate::doctor::{c, Check, Level};
use std::path::Path;

/// The `casebmc doctor` line: running (casebmcd refuses to start), left
/// installed, or gone.
pub fn doctor_check() -> Check {
    let procs = processes();
    if !procs.is_empty() {
        c(
            "pironman5",
            Level::Fail,
            format!("running: {}", procs.join("; ")),
            Some("sudo systemctl disable --now pironman5; sudo casebmc pironman5 purge"),
        )
    } else if Path::new("/opt/pironman5").exists() || Path::new("/etc/systemd/system/pironman5.service").exists() {
        c("pironman5", Level::Warn, "installed but not running", Some("sudo casebmc pironman5 purge (report), then --apply"))
    } else {
        c("pironman5", Level::Ok, "not installed", None)
    }
}

/// pironman5 processes that would fight over the same hardware.
pub fn processes() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else { return out };
    for e in dir.flatten() {
        let name = e.file_name();
        let Some(pid) = name.to_str().filter(|s| s.chars().all(|c| c.is_ascii_digit())) else { continue };
        // The vendor service runs as root; anyone else's process (an editor
        // with a vendor file open, say) is not it.
        let root_owned = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(e.path()).is_ok_and(|m| m.uid() == 0)
        };
        if !root_owned {
            continue;
        }
        let Ok(cmd) = std::fs::read(e.path().join("cmdline")) else { continue };
        let cmd = String::from_utf8_lossy(&cmd).to_string();
        if is_pironman5_cmdline(&cmd) {
            out.push(format!("{} {}", pid, cmd.replace('\0', " ").trim()));
        }
    }
    out
}

/// Whether a NUL-separated command line is the pironman5 program: run by
/// name, or as the script given to an interpreter, from its install path.
fn is_pironman5_cmdline(cmd: &str) -> bool {
    let args: Vec<&str> = cmd.split('\0').filter(|a| !a.is_empty()).take(2).collect();
    let is_it = |a: &str| a.starts_with("/opt/pironman5/") || a == "pironman5" || a.ends_with("/pironman5");
    match args.as_slice() {
        [first, ..] if is_it(first) => true,
        [first, second] => first.rsplit('/').next().is_some_and(|n| n.starts_with("python")) && is_it(second),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_command_lines() {
        assert!(is_pironman5_cmdline("/opt/pironman5/venv/bin/python3\0/opt/pironman5/venv/bin/pironman5\0start\0"));
        assert!(is_pironman5_cmdline("pironman5\0start\0"));
        assert!(is_pironman5_cmdline("/usr/bin/python3\0/usr/local/bin/pironman5\0"));
        assert!(!is_pironman5_cmdline("vim\0/opt/pironman5/config.json\0"));
        assert!(!is_pironman5_cmdline("sleep\0infinity\0/opt/pironman5/\0"));
        assert!(!is_pironman5_cmdline(""));
    }
}
