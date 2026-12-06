//! casebmc: a BMC-style management daemon for Raspberry Pi 5 cases.
//!
//! The library holds everything the binaries share: `casebmcd` (the daemon),
//! `casebmc` (the command line tool that talks to it over a Unix socket) and
//! `casebmc-stack` (Docker Compose stacks, in the casebmc-server package).

#[cfg(not(target_os = "linux"))]
compile_error!("casebmc only supports Linux");

pub mod bootcfg;
pub mod button;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod doctor;
pub mod events;
pub mod export;
pub mod fan;
pub mod history;
pub mod http;
pub mod hw;
pub mod ipc;
pub mod kiosk;
pub mod logger;
pub mod metrics;
pub mod migrate;
pub mod model;
pub mod mqtt;
pub mod notify;
pub mod nut;
pub mod oled;
pub mod power;
pub mod purge;
pub mod rgb;
pub mod sensors;
pub mod server;
pub mod services;
pub mod ups;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
