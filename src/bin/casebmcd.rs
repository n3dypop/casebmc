use clap::Parser;
use std::path::PathBuf;

/// casebmc daemon.
#[derive(Parser)]
#[command(name = "casebmcd", version)]
struct Args {
    /// Configuration file.
    #[arg(long, default_value = casebmc::config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,
    /// Runtime state file (changes made with `casebmc config set`).
    #[arg(long, default_value = casebmc::config::DEFAULT_STATE_PATH)]
    state: PathBuf,
    /// Drop-ins of other packages, read before the configuration file.
    #[arg(long, default_value = casebmc::config::DEFAULT_VENDOR_DIR)]
    vendor_dir: PathBuf,
    /// Control socket (overrides `api.socket`).
    #[arg(long)]
    socket: Option<String>,
    /// Model (overrides the config and detection).
    #[arg(long)]
    model: Option<String>,
    /// No hardware access: simulated temperature and UPS, no power off.
    #[arg(long)]
    simulate: bool,
    /// Start even if pironman5 is running.
    #[arg(long)]
    force: bool,
}

fn main() {
    let a = Args::parse();
    let opts = casebmc::daemon::Options {
        paths: casebmc::config::Paths { config: a.config, state: a.state, vendor: a.vendor_dir },
        simulate: a.simulate,
        model: a.model,
        socket: a.socket,
        force: a.force,
    };
    if let Err(e) = casebmc::daemon::run(opts) {
        eprintln!("casebmcd: {}", e);
        std::process::exit(1);
    }
}
