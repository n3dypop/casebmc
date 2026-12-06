//! Starting, stopping and listing stacks. Starting and stopping go through
//! systemd (`casebmc-stack@<name>.service`), which runs `__start` and
//! `__stop` below; that keeps the order at boot and shutdown.

use super::{compose, output_of, stack_dir, stack_names, stack_sh, Dirs, MONITOR_UNIT, STACK_UNIT};
use std::process::{Command, Stdio};

const HOOKS: [&str; 5] = ["pre-start", "post-start", "pre-stop", "post-stop", "reload"];

/// How long `docker compose up --wait` waits for the containers to be
/// running and healthy.
const WAIT_TIMEOUT_SECS: u32 = 180;

pub fn unit(name: &str) -> String {
    format!("{}{}.service", STACK_UNIT, name)
}

pub fn monitor_unit(name: &str) -> String {
    format!("{}{}.service", MONITOR_UNIT, name)
}

fn systemctl(args: &[&str]) -> Command {
    let mut c = Command::new("systemctl");
    c.args(args);
    c
}

/// Runs a command with its output going to ours (the journal under
/// systemd).
fn run(mut cmd: Command, what: &str) -> Result<(), String> {
    match cmd.stdin(Stdio::null()).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{} failed ({})", what, s)),
        Err(e) => Err(format!("cannot run {}: {}", what, e)),
    }
}

/// Runs `hooks/<hook>` of a stack with `sh`, if it is there.
fn run_hook(dirs: &Dirs, name: &str, hook: &str) -> Result<(), String> {
    debug_assert!(HOOKS.contains(&hook));
    let path = dirs.stack(name).join("hooks").join(hook);
    if !path.is_file() {
        return Ok(());
    }
    println!("casebmc-stack: {}: running {}", name, hook);
    let mut c = stack_sh(dirs, name);
    c.arg(&path);
    run(c, &format!("the {} hook of {}", hook, name))
}

/// `ExecStart` of the stack's unit: `pre-start`, then the containers (and
/// their health checks), then `post-start`.
pub fn start(dirs: &Dirs, name: &str) -> Result<(), String> {
    let dir = stack_dir(dirs, name)?;
    run_hook(dirs, name, "pre-start")?;
    let mut c = compose(&dir);
    c.args(["up", "-d", "--remove-orphans", "--wait", "--wait-timeout", &WAIT_TIMEOUT_SECS.to_string()]);
    run(c, &format!("docker compose up of {}", name))?;
    run_hook(dirs, name, "post-start")
}

/// `ExecStopPost` of the stack's unit (after a stop and after a failed
/// start): `pre-stop`, removing the containers, `post-stop`. A failing hook
/// does not keep the containers running.
pub fn stop(dirs: &Dirs, name: &str) -> Result<(), String> {
    let dir = stack_dir(dirs, name)?;
    if let Err(e) = run_hook(dirs, name, "pre-stop") {
        eprintln!("casebmc-stack: {} (stopping anyway)", e);
    }
    let mut c = compose(&dir);
    c.args(["down", "--remove-orphans"]);
    let down = run(c, &format!("docker compose down of {}", name));
    let post = run_hook(dirs, name, "post-stop");
    down.and(post)
}

/// Starts the stack now and at every boot.
pub fn up(dirs: &Dirs, name: &str) -> Result<(), String> {
    stack_dir(dirs, name)?;
    run(systemctl(&["enable", "--now", &unit(name)]), "systemctl enable")
}

/// Stops the stack and no longer starts it at boot.
pub fn down(dirs: &Dirs, name: &str) -> Result<(), String> {
    stack_dir(dirs, name)?;
    run(systemctl(&["disable", "--now", &unit(name)]), "systemctl disable")
}

pub fn restart(dirs: &Dirs, name: &str) -> Result<(), String> {
    stack_dir(dirs, name)?;
    run(systemctl(&["restart", &unit(name)]), "systemctl restart")
}

/// Runs `hooks/reload` of a running stack: re-reading settings without
/// stopping it.
pub fn reload(dirs: &Dirs, name: &str) -> Result<(), String> {
    let dir = stack_dir(dirs, name)?;
    if !dir.join("hooks/reload").is_file() {
        return Err(format!("{} cannot reload (it has no hooks/reload); use restart", name));
    }
    if !is_active(&unit(name)) {
        return Err(format!("{} is not running", name));
    }
    run_hook(dirs, name, "reload")
}

fn is_active(unit: &str) -> bool {
    systemctl(&["is-active", "--quiet", unit]).stdin(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn unit_word(verb: &str, unit: &str, otherwise: &str) -> String {
    let w = output_of(systemctl(&[verb, unit]).stdin(Stdio::null()));
    let w = w.lines().next().unwrap_or("").trim().to_string();
    if w.is_empty() {
        otherwise.into()
    } else {
        w
    }
}

/// One line per stack: whether it starts at boot, whether it runs, the
/// monitor's state and the containers.
pub fn list(dirs: &Dirs) -> String {
    let mut out = format!("{:<16} {:<9} {:<9} {:<9} {}\n", "NAME", "ENABLED", "ACTIVE", "MONITOR", "CONTAINERS");
    for name in stack_names(dirs) {
        let enabled = unit_word("is-enabled", &unit(&name), "disabled");
        let active = unit_word("is-active", &unit(&name), "inactive");
        let monitor = if is_active(&monitor_unit(&name)) { super::monitor::state_word(dirs, &name) } else { "-".into() };
        let mut c = compose(&dirs.stack(&name));
        c.args(["ps", "-a", "--format", "{{.Service}}:{{.State}}"]);
        let containers = output_of(&mut c).split_whitespace().collect::<Vec<_>>().join(" ");
        out.push_str(&format!(
            "{:<16} {:<9} {:<9} {:<9} {}\n",
            name,
            enabled,
            active,
            monitor,
            if containers.is_empty() { "-" } else { &containers }
        ));
    }
    out
}

/// The units, the monitor and the containers of one stack, printed.
pub fn status(dirs: &Dirs, name: &str) -> Result<(), String> {
    let dir = stack_dir(dirs, name)?;
    let _ = systemctl(&["status", "--no-pager", "--lines=5", &unit(name), &monitor_unit(name)]).stdin(Stdio::null()).status();
    println!();
    print!("{}", super::monitor::status(dirs, &[name.to_string()]));
    println!();
    let mut c = compose(&dir);
    c.args(["ps", "-a"]);
    run(c, "docker compose ps")
}

/// `docker compose logs` of a stack, with its arguments.
pub fn logs(dirs: &Dirs, name: &str, args: &[String]) -> Result<(), String> {
    let dir = stack_dir(dirs, name)?;
    let mut c = compose(&dir);
    c.arg("logs").args(args);
    run(c, "docker compose logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(hooks: &[(&str, &str)]) -> (tempfile::TempDir, Dirs) {
        let d = tempfile::tempdir().unwrap();
        let dirs = Dirs { stacks: d.path().into(), state: d.path().join("run") };
        std::fs::create_dir_all(d.path().join("web/hooks")).unwrap();
        std::fs::write(d.path().join("web/compose.yaml"), "services: {}\n").unwrap();
        for (h, body) in hooks {
            std::fs::write(d.path().join("web/hooks").join(h), body).unwrap();
        }
        (d, dirs)
    }

    #[test]
    fn hooks_get_the_stack_environment() {
        let (d, dirs) = stack(&[("pre-start", "echo \"$STACK $CASEBMC_STACK $(pwd)\" > \"$STACK_DIR/out\"\n")]);
        run_hook(&dirs, "web", "pre-start").unwrap();
        let out = std::fs::read_to_string(d.path().join("web/out")).unwrap();
        let dir = std::fs::canonicalize(d.path().join("web")).unwrap();
        assert_eq!(out.trim(), format!("web web {}", dir.display()));
        // A missing hook is fine; a failing one is an error.
        run_hook(&dirs, "web", "post-start").unwrap();
        let (_d, dirs) = stack(&[("pre-start", "exit 4\n")]);
        assert!(run_hook(&dirs, "web", "pre-start").unwrap_err().contains("pre-start"));
    }

    #[test]
    fn reload_needs_the_hook() {
        let (_d, dirs) = stack(&[]);
        assert!(reload(&dirs, "web").unwrap_err().contains("hooks/reload"));
        assert!(reload(&dirs, "nope").unwrap_err().contains("no stack"));
    }
}
