//! The `secret` command: which of casebmcd's secrets are on this machine,
//! and putting one there. A value is asked for on the terminal without
//! being shown (or read from standard input), written to the file the
//! configuration names (0640, owner root, group casebmc) and never printed.
//! casebmcd reads these files each time it uses them, so a new value needs
//! no restart.

use crate::config::{Config, Layers, Paths};
use crate::util::{atomic_write_owned, local_datetime};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::UNIX_EPOCH;

/// The longest value read from standard input.
const MAX_INPUT: u64 = 64 * 1024;

/// One of casebmcd's secrets.
#[derive(Debug)]
pub struct Secret {
    /// The name on the command line.
    pub name: &'static str,
    /// What it is.
    pub what: &'static str,
    /// The config key that names the file.
    pub key: &'static str,
    /// The shortest value accepted.
    pub min_len: usize,
}

pub const SECRETS: [Secret; 4] = [
    Secret { name: "http", what: "HTTP API token", key: "http.token_file", min_len: 16 },
    Secret { name: "smtp", what: "SMTP password", key: "notify.email.password_file", min_len: 1 },
    Secret { name: "mqtt", what: "MQTT password", key: "mqtt.password_file", min_len: 1 },
    Secret { name: "influxdb", what: "InfluxDB token", key: "influxdb.token_file", min_len: 1 },
];

/// The file the configuration names for the secret (empty: none).
fn file_of(cfg: &Config, s: &Secret) -> String {
    match s.name {
        "http" => cfg.http.token_file.clone(),
        "smtp" => cfg.notify.email.password_file.clone(),
        "mqtt" => cfg.mqtt.password_file.clone(),
        _ => cfg.influxdb.token_file.clone(),
    }
}

fn find(name: &str) -> Result<&'static Secret, String> {
    SECRETS
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no secret `{}` (secrets: {})", name, SECRETS.iter().map(|s| s.name).collect::<Vec<_>>().join(", ")))
}

fn config(paths: &Paths) -> Result<Config, String> {
    Layers::load(paths)?.build(crate::model::GENERIC.defaults)
}

fn path(cfg: &Config, s: &Secret) -> Result<PathBuf, String> {
    let f = file_of(cfg, s);
    if f.is_empty() {
        return Err(format!("no file for the {}: set `{}` in the configuration first", s.what, s.key));
    }
    Ok(PathBuf::from(f))
}

/// Lists the secrets: where each is kept and whether it is set.
pub fn list(paths: &Paths) -> Result<(), String> {
    let cfg = config(paths)?;
    for s in &SECRETS {
        let f = file_of(&cfg, s);
        let state = if f.is_empty() {
            format!("no file ({} is not set)", s.key)
        } else {
            match std::fs::metadata(&f) {
                Ok(m) => {
                    let when = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|t| local_datetime(t.as_secs()));
                    format!("{}  set {}", f, when.unwrap_or_default())
                }
                Err(_) => format!("{}  not set", f),
            }
        };
        println!("{:<9} {:<15} {}", s.name, s.what, state);
    }
    println!("set one: sudo casebmc secret <name>");
    Ok(())
}

/// Puts a secret on this machine: asked for on the terminal, or read from
/// standard input.
pub fn set(paths: &Paths, name: &str) -> Result<(), String> {
    let s = find(name)?;
    let file = path(&config(paths)?, s)?;
    root()?;
    // SAFETY: isatty has no preconditions.
    let text = if unsafe { libc::isatty(0) } == 1 {
        let mut tty = File::options().read(true).write(true).open("/dev/tty").map_err(|e| format!("/dev/tty: {}", e))?;
        ask(&mut tty, &format!("{}: ", s.what))?
    } else {
        let mut t = String::new();
        io::stdin().take(MAX_INPUT + 1).read_to_string(&mut t).map_err(|e| format!("standard input: {}", e))?;
        if t.len() as u64 > MAX_INPUT {
            return Err(format!("standard input: more than {} bytes", MAX_INPUT));
        }
        t
    };
    let content = content_of(s, &text)?;
    let gid = group_id("casebmc").ok_or("no group casebmc (is the casebmc package installed?)")?;
    atomic_write_owned(&file, content.as_bytes(), 0o640, Some(gid)).map_err(|e| format!("{}: {}", file.display(), e))?;
    println!("{} set ({}, 0640 root:casebmc); casebmcd reads it the next time it needs it", s.what, file.display());
    Ok(())
}

/// Removes a secret's file.
pub fn remove(paths: &Paths, name: &str) -> Result<(), String> {
    let s = find(name)?;
    let file = path(&config(paths)?, s)?;
    root()?;
    match std::fs::remove_file(&file) {
        Ok(()) => {
            println!("{} removed ({})", s.what, file.display());
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(format!("{} is not set ({})", s.what, file.display())),
        Err(e) => Err(format!("{}: {}", file.display(), e)),
    }
}

fn root() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("run it with sudo (the file belongs to root)".into());
    }
    Ok(())
}

/// The id of a group, from its name.
pub fn group_id(name: &str) -> Option<libc::gid_t> {
    let g = std::ffi::CString::new(name).ok()?;
    // SAFETY: a valid C string; getgrnam returns null or static storage.
    unsafe {
        let gr = libc::getgrnam(g.as_ptr());
        (!gr.is_null()).then(|| (*gr).gr_gid)
    }
}

/// The file's content: the value on one line.
pub fn content_of(s: &Secret, text: &str) -> Result<String, String> {
    // Taken as it is, without the line's end.
    let v = text.strip_suffix('\n').unwrap_or(text);
    let v = v.strip_suffix('\r').unwrap_or(v);
    if v.is_empty() {
        Err(format!("no value given for the {}", s.what))
    } else if v.contains(['\n', '\r']) {
        Err(format!("the {} is one value on one line", s.what))
    } else if v.chars().count() < s.min_len {
        Err(format!("the {} needs at least {} characters", s.what, s.min_len))
    } else {
        Ok(format!("{}\n", v))
    }
}

/// The terminal's settings to put back if the user interrupts a question,
/// and the quiet ones to apply again when the question goes on after a
/// stop (the shell puts its own settings back meanwhile).
static mut SAVED: libc::termios = unsafe { std::mem::zeroed() };
static mut QUIET: libc::termios = unsafe { std::mem::zeroed() };
static SAVED_FD: AtomicI32 = AtomicI32::new(-1);
/// The signals that end a question.
const ENDING: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP];

extern "C" fn put_back(_: libc::c_int) {
    let fd = SAVED_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: tcsetattr and _exit are async-signal-safe; SAVED is
        // written before SAVED_FD is set and not while it is.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const SAVED) };
    }
    // SAFETY: _exit ends the process without running anything else.
    unsafe { libc::_exit(130) };
}

extern "C" fn quiet_again(_: libc::c_int) {
    let fd = SAVED_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        // SAFETY: as in put_back, for QUIET.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw const QUIET) };
    }
}

/// Reads one line from the terminal without showing it.
fn ask(tty: &mut File, prompt: &str) -> Result<String, String> {
    let fd = tty.as_raw_fd();
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: t is valid for tcgetattr to fill.
    if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
        return Err(format!("the terminal: {}", io::Error::last_os_error()));
    }
    let mut quiet = t;
    quiet.c_lflag &= !libc::ECHO;
    quiet.c_lflag |= libc::ECHONL;
    // SAFETY: SAVED_FD is -1 here, so the handlers read neither.
    unsafe {
        SAVED = t;
        QUIET = quiet;
    }
    SAVED_FD.store(fd, Ordering::SeqCst);
    let end = put_back as extern "C" fn(libc::c_int) as libc::sighandler_t;
    let cont = quiet_again as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handlers only call async-signal-safe functions.
    let old: Vec<_> = unsafe { ENDING.iter().map(|&s| libc::signal(s, end)).chain([libc::signal(libc::SIGCONT, cont)]).collect() };
    let _ = tty.write_all(prompt.as_bytes());
    // SAFETY: quiet is a valid termios.
    unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) };
    let mut line = String::new();
    let r = BufReader::new(&*tty).read_line(&mut line);
    // SAFETY: t is the terminal's settings from tcgetattr.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) };
    SAVED_FD.store(-1, Ordering::SeqCst);
    // SAFETY: the handlers that were there before.
    for (s, h) in ENDING.iter().chain([&libc::SIGCONT]).zip(old) {
        unsafe { libc::signal(*s, h) };
    }
    match r {
        Ok(0) => Err("no value given".into()),
        // The terminal keeps at most 4095 bytes of a line and drops the rest.
        Ok(n) if n >= 4095 => Err("too long for the terminal; give it on standard input".into()),
        Ok(_) => Ok(line.trim_end_matches(['\r', '\n']).to_string()),
        Err(e) => Err(format!("the terminal: {}", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_the_file() {
        let smtp = find("smtp").unwrap();
        assert_eq!(content_of(smtp, "hunter2\r\n").unwrap(), "hunter2\n");
        assert_eq!(content_of(smtp, "#a b").unwrap(), "#a b\n");
        assert!(content_of(smtp, "\n").unwrap_err().contains("no value"));
        assert!(content_of(smtp, "a\nb\n").unwrap_err().contains("one line"));
        assert!(content_of(find("http").unwrap(), "short\n").unwrap_err().contains("at least 16"));
        assert!(find("nope").unwrap_err().contains("http, smtp, mqtt, influxdb"));
    }

    #[test]
    fn files_come_from_the_config() {
        let d = tempfile::tempdir().unwrap();
        let config = d.path().join("casebmc.toml");
        std::fs::write(&config, "[mqtt]\npassword_file = \"/x/mqtt\"\n").unwrap();
        let p = Paths { config, state: d.path().join("state.toml"), vendor: d.path().join("none") };
        let cfg = config_for(&p);
        assert_eq!(path(&cfg, find("mqtt").unwrap()).unwrap(), PathBuf::from("/x/mqtt"));
        assert_eq!(path(&cfg, find("http").unwrap()).unwrap(), PathBuf::from("/etc/casebmc/api-token"));
        assert!(path(&cfg, find("influxdb").unwrap()).unwrap_err().contains("influxdb.token_file"));
        list(&p).unwrap();
    }

    fn config_for(p: &Paths) -> Config {
        config(p).unwrap()
    }
}
