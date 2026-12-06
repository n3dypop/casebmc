//! casebmc-server: Docker Compose stacks managed through systemd, each with
//! a monitor whose state casebmcd shows (see `services.rs`).
//!
//! Every stack is a directory `<server.stacks_dir>/<name>/` holding
//! `compose.yaml`, and optionally:
//!
//! - `hooks/pre-start`, `post-start`, `pre-stop`, `post-stop`: run as root
//!   with `sh`, with `STACK` and `STACK_DIR` set, around starting and
//!   stopping; a failing `pre-start` stops the start;
//! - `hooks/reload`: run by `casebmc stack reload` (re-read settings without
//!   stopping);
//! - `monitor.conf`: how the monitor checks the stack and what it runs when
//!   the state changes (see `monitor.rs`).
//!
//! `casebmc-stack@<name>.service` starts and stops a stack (after Docker and
//! the network, before them at shutdown); it pulls in
//! `casebmc-stack-monitor@<name>.service`, which stops first.

pub mod cli;
pub mod host;
pub mod monitor;
pub mod stack;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const STACK_UNIT: &str = "casebmc-stack@";
pub const MONITOR_UNIT: &str = "casebmc-stack-monitor@";

/// Where stacks and their states are.
#[derive(Debug, Clone)]
pub struct Dirs {
    pub stacks: PathBuf,
    pub state: PathBuf,
}

impl Dirs {
    pub fn from_config(c: &crate::config::ServerConfig) -> Dirs {
        Dirs { stacks: c.stacks_dir.clone().into(), state: c.state_dir.clone().into() }
    }

    pub fn stack(&self, name: &str) -> PathBuf {
        self.stacks.join(name)
    }

    pub fn state_file(&self, name: &str) -> PathBuf {
        self.state.join(format!("{}.json", name))
    }
}

/// Whether `s` can name a stack: the rule of service names (`services.rs`),
/// so that its state shows in casebmc, and a valid systemd instance name.
/// It may not start with `-`, so that it never reads as an option, and
/// `host-upgrade` is taken (`host.rs`).
pub fn is_stack_name(s: &str) -> bool {
    crate::services::is_service_name(s) && !s.starts_with('-') && s != host::SERVICE
}

/// The stack's directory, if `name` is valid and has a `compose.yaml`.
pub fn stack_dir(dirs: &Dirs, name: &str) -> Result<PathBuf, String> {
    if !is_stack_name(name) {
        return Err(format!("`{}` is not a stack name (1-32 of a-z, 0-9, _ and -)", name));
    }
    let d = dirs.stack(name);
    if !d.join("compose.yaml").is_file() {
        return Err(format!("no stack `{}` ({} is missing)", name, d.join("compose.yaml").display()));
    }
    Ok(d)
}

/// Every stack (directories with a `compose.yaml`), by name.
pub fn stack_names(dirs: &Dirs) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&dirs.stacks)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().map(String::from))
                .filter(|n| is_stack_name(n) && dirs.stack(n).join("compose.yaml").is_file())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `docker compose` for one stack.
pub fn compose(dir: &Path) -> Command {
    let mut c = Command::new("docker");
    c.arg("compose").arg("--project-directory").arg(dir).arg("-f").arg(dir.join("compose.yaml"));
    c
}

/// What a command did: success, its last line of output (for logs and the
/// state's `detail`) and its standard output.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub stdout: String,
}

/// Runs a command with its output captured, killing it (and everything it
/// started) after `timeout`.
pub fn run_captured(mut cmd: Command, timeout: Duration) -> Outcome {
    use std::os::unix::process::CommandExt;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome { ok: false, message: format!("cannot run: {}", e), stdout: String::new() },
    };
    let read = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(r) = r {
                let _ = r.take(1 << 20).read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = read(child.stdout.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let err = read(child.stderr.take().map(|r| Box::new(r) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) | Err(_) => {
                // SAFETY: kill(2) on the process group the child leads.
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                break None;
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let text = format!("{}\n{}", stdout, String::from_utf8_lossy(&err.join().unwrap_or_default()));
    let last = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("").to_string();
    let (ok, message) = match status {
        None => (false, "timed out".into()),
        Some(s) if s.success() => (true, last),
        Some(_) if !last.is_empty() => (false, last),
        Some(s) => (false, format!("exit status {}", s.code().map_or("?".into(), |c| c.to_string()))),
    };
    Outcome { ok, message, stdout }
}

/// `sh` with the environment of a stack's hooks and `monitor.conf`
/// commands: `STACK` and `STACK_DIR` (also as `CASEBMC_STACK` and
/// `CASEBMC_STACK_DIR`), in the stack's directory (if it is there).
pub fn stack_sh(dirs: &Dirs, name: &str) -> Command {
    let dir = dirs.stack(name);
    let mut c = Command::new("sh");
    c.env("STACK", name).env("STACK_DIR", &dir).env("CASEBMC_STACK", name).env("CASEBMC_STACK_DIR", &dir);
    if dir.is_dir() {
        c.current_dir(&dir);
    }
    c
}

/// The output of a command, trimmed, or empty when it fails to run.
pub fn output_of(cmd: &mut Command) -> String {
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_commands_and_timeouts() {
        let mut c = Command::new("sh");
        c.args(["-c", "echo one; echo two >&2; exit 0"]);
        assert_eq!(run_captured(c, Duration::from_secs(5)), Outcome { ok: true, message: "two".into(), stdout: "one\n".into() });
        let mut c = Command::new("sh");
        c.args(["-c", "exit 3"]);
        assert_eq!(run_captured(c, Duration::from_secs(5)).message, "exit status 3");
        // The timeout kills the whole group, children included.
        let mut c = Command::new("sh");
        c.args(["-c", "sleep 30 & sleep 30"]);
        let t = Instant::now();
        assert_eq!(run_captured(c, Duration::from_millis(300)).message, "timed out");
        assert!(t.elapsed() < Duration::from_secs(5));
        assert!(!run_captured(Command::new("/nonexistent/x"), Duration::from_secs(1)).ok);
    }

    #[test]
    fn vendor_dropin_shows_the_monitors() {
        let v: toml::Value = toml::from_str(include_str!("../../packaging/server/20-server.toml")).unwrap();
        let c = crate::config::Layers::from_file(v).build(crate::model::GENERIC.defaults).unwrap();
        assert_eq!(c.services.dirs, [crate::config::ServerConfig::default().state_dir]);
    }

    #[test]
    fn server_settings_from_readable_layers() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let paths = crate::config::Paths {
            config: d.path().join("etc/casebmc.toml"),
            state: d.path().join("state.toml"),
            vendor: d.path().join("vendor"),
        };
        std::fs::create_dir_all(d.path().join("etc/casebmc.d")).unwrap();
        std::fs::write(&paths.config, "[server]\nstate_dir = \"/run/x\"\n").unwrap();
        std::fs::write(d.path().join("etc/casebmc.d/50-site.toml"), "[server]\nstacks_dir = \"/opt/stacks\"\n").unwrap();
        std::fs::write(d.path().join("etc/casebmc.d/40-host.toml"), "[host.upgrade]\nenable = true\n").unwrap();
        let l = crate::config::load_server(&paths).unwrap();
        let s = &l.server;
        assert_eq!((s.stacks_dir.as_str(), s.state_dir.as_str(), l.skipped.len()), ("/opt/stacks", "/run/x", 0));
        assert!(l.host.upgrade.enable);
        // The main file unreadable (as for most users): the drop-in still counts.
        std::fs::set_permissions(&paths.config, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&paths.config).is_err() {
            let l = crate::config::load_server(&paths).unwrap();
            assert_eq!((l.server.stacks_dir.as_str(), l.server.state_dir.as_str()), ("/opt/stacks", "/run/casebmc-server"));
            assert_eq!(l.skipped, [paths.config.display().to_string()]);
        }
        std::fs::write(d.path().join("etc/casebmc.d/60-bad.toml"), "[server]\nstacks_dir = \"srv\"\n").unwrap();
        assert!(crate::config::load_server(&paths).unwrap_err().contains("absolute"));
    }

    #[test]
    fn stacks_are_found_by_compose_file() {
        let d = tempfile::tempdir().unwrap();
        let dirs = Dirs { stacks: d.path().into(), state: d.path().join("run") };
        for n in ["dns", "_template", "Bad", "empty"] {
            std::fs::create_dir_all(d.path().join(n)).unwrap();
        }
        for n in ["dns", "_template", "Bad"] {
            std::fs::write(d.path().join(n).join("compose.yaml"), "services: {}\n").unwrap();
        }
        assert_eq!(stack_names(&dirs), ["_template", "dns"]);
        assert!(stack_dir(&dirs, "dns").is_ok());
        assert!(stack_dir(&dirs, "empty").unwrap_err().contains("compose.yaml"));
        assert!(stack_dir(&dirs, "../dns").is_err());
        assert!(stack_dir(&dirs, "Bad").is_err());
        assert!(!is_stack_name("-x") && is_stack_name("x-1") && !is_stack_name("host-upgrade"));
    }
}
