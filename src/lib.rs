//! casebmc: a BMC-style management daemon for Raspberry Pi 5 cases.
//!
//! The library holds everything the two binaries share: `casebmcd` (the daemon)
//! and `casebmc` (the command line tool that talks to it over a Unix socket).

#[cfg(not(target_os = "linux"))]
compile_error!("casebmc only supports Linux");

pub mod bootcfg;
pub mod button;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod dbus;
pub mod doctor;
pub mod events;
pub mod fan;
pub mod history;
pub mod http;
pub mod hw;
pub mod influx;
pub mod ipc;
pub mod kiosk;
pub mod logger;
pub mod metrics;
pub mod model;
pub mod mqtt;
pub mod notify;
pub mod nut;
pub mod oled;
pub mod outbound;
pub mod pironman5;
pub mod power;
pub mod rgb;
pub mod secret;
pub mod sensors;
pub mod services;
pub mod sync;
pub mod ups;
pub mod util;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
