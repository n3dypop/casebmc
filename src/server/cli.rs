//! The `casebmc-stack` command (also `casebmc stack ...`).

use super::{host, monitor, stack, Dirs};
use crate::config::{self, Paths};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "casebmc-stack",
    version,
    about = "Docker Compose stacks started by systemd, each with a monitor whose state casebmc shows.",
    after_help = "A stack is <server.stacks_dir>/<name>/compose.yaml, with optional hooks/ and monitor.conf.\n\
                  up, down, restart and reload need root (sudo is used otherwise)."
)]
pub struct Cli {
    /// Directory of the stacks (default: server.stacks_dir of the casebmc configuration).
    #[arg(long, global = true)]
    stacks_dir: Option<PathBuf>,
    /// Directory of the monitors' states (default: server.state_dir).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Every stack: started at boot, running, monitor, containers.
    List,
    /// The units, the monitor and the containers of a stack.
    Status { name: String },
    /// The monitors' states (every stack when no name is given).
    Health { names: Vec<String> },
    /// Start a stack, now and at every boot.
    Up { name: String },
    /// Stop a stack, and no longer start it at boot.
    Down { name: String },
    /// Stop and start a stack (after changing an image version, say).
    Restart { name: String },
    /// Re-read a running stack's settings without stopping it (runs hooks/reload).
    Reload { name: String },
    /// Container logs (arguments go to `docker compose logs`).
    Logs {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The monitor's state word only (up, down, starting, stopping, stopped or -).
    State { name: String },
    /// Upkeep of the host: the daily apt upgrade (host.upgrade.enable).
    Host {
        #[command(subcommand)]
        c: HostCmd,
    },
    #[command(name = "__start", hide = true)]
    Start { name: String },
    #[command(name = "__stop", hide = true)]
    Stop { name: String },
    #[command(name = "__monitor", hide = true)]
    Monitor { name: String },
    #[command(name = "__monitor-stop", hide = true)]
    MonitorStop { name: String },
    #[command(name = "__host-upgrade", hide = true)]
    HostUpgrade,
    #[command(name = "__host-refresh", hide = true)]
    HostRefresh,
}

#[derive(Subcommand)]
enum HostCmd {
    /// The last upgrade, packages held back, whether a reboot is needed.
    Status,
    /// Upgrade the apt packages now (also when the daily upgrade is off).
    Upgrade,
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Runs this command again through sudo.
fn as_root() -> String {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().unwrap_or_else(|_| "/usr/sbin/casebmc-stack".into());
    let err = std::process::Command::new("sudo").arg("--").arg(exe).args(std::env::args_os().skip(1)).exec();
    format!("cannot run sudo: {}", err)
}

fn run(cli: Cli) -> Result<(), String> {
    let cmd = cli.cmd.unwrap_or(Cmd::List);
    let privileged =
        matches!(cmd, Cmd::Up { .. } | Cmd::Down { .. } | Cmd::Restart { .. } | Cmd::Reload { .. } | Cmd::Host { c: HostCmd::Upgrade });
    let internal = matches!(
        cmd,
        Cmd::Start { .. } | Cmd::Stop { .. } | Cmd::Monitor { .. } | Cmd::MonitorStop { .. } | Cmd::HostUpgrade | Cmd::HostRefresh
    );
    if !is_root() {
        if privileged {
            return Err(as_root());
        }
        if internal {
            return Err("this is run by systemd, as root".into());
        }
    }
    let settings = match (&cli.stacks_dir, &cli.state_dir) {
        (Some(_), Some(_)) => config::ServerSettings::default(),
        _ => config::load_server(&Paths::default())?,
    };
    let skipped = settings.skipped;
    let upgrades = settings.host.upgrade.enable;
    let dirs = Dirs {
        stacks: cli.stacks_dir.unwrap_or_else(|| settings.server.stacks_dir.into()),
        state: cli.state_dir.unwrap_or_else(|| settings.server.state_dir.into()),
    };
    let last = std::path::Path::new(host::LAST);
    let upgrade_now = || {
        let l = host::upgrade(last);
        host::refresh(&dirs, upgrades, last)?;
        if l.ok {
            Ok(())
        } else {
            Err(l.message)
        }
    };
    let r = match cmd {
        Cmd::List => {
            print!("{}", stack::list(&dirs));
            Ok(())
        }
        Cmd::Status { name } => stack::status(&dirs, &name),
        Cmd::Health { names } => {
            print!("{}", monitor::status(&dirs, &names));
            Ok(())
        }
        Cmd::Up { name } => stack::up(&dirs, &name),
        Cmd::Down { name } => stack::down(&dirs, &name),
        Cmd::Restart { name } => stack::restart(&dirs, &name),
        Cmd::Reload { name } => stack::reload(&dirs, &name),
        Cmd::Logs { name, args } => stack::logs(&dirs, &name, &args),
        Cmd::State { name } => {
            println!("{}", monitor::state_word(&dirs, &name));
            Ok(())
        }
        Cmd::Start { name } => stack::start(&dirs, &name),
        Cmd::Stop { name } => stack::stop(&dirs, &name),
        Cmd::Monitor { name } => monitor::run(&dirs, &name),
        Cmd::MonitorStop { name } => monitor::stop(&dirs, &name),
        Cmd::Host { c: HostCmd::Status } => {
            print!("{}", host::status(upgrades, last));
            Ok(())
        }
        Cmd::Host { c: HostCmd::Upgrade } => upgrade_now(),
        // casebmc-host-upgrade.timer: only when switched on.
        Cmd::HostUpgrade if upgrades => upgrade_now(),
        Cmd::HostUpgrade => {
            println!("the daily upgrade is off (host.upgrade.enable)");
            host::refresh(&dirs, false, last)
        }
        Cmd::HostRefresh => host::refresh(&dirs, upgrades, last),
    };
    r.map_err(|e| {
        if skipped.is_empty() {
            e
        } else {
            format!(
                "{}\n(not readable, so not used: {}; run as root or as a member of the casebmc group, \
                 or put server.* in a drop-in under /etc/casebmc/casebmc.d)",
                e,
                skipped.join(", ")
            )
        }
    })
}

pub fn main() -> i32 {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("casebmc-stack: {}", e);
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn arguments() {
        Cli::command().debug_assert();
        let c = Cli::try_parse_from(["casebmc-stack", "logs", "dns", "-f", "--tail", "5"]).unwrap();
        assert!(matches!(c.cmd, Some(Cmd::Logs { ref args, .. }) if args == &["-f", "--tail", "5"]));
        assert!(Cli::try_parse_from(["casebmc-stack"]).unwrap().cmd.is_none());
    }
}
