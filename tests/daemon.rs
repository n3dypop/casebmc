//! casebmcd in simulation, driven over its control socket: runtime settings,
//! the state file, and what happens when the configuration file is broken.

use casebmc::ipc::{self, Request, Response};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Daemon {
    child: Child,
    dir: tempfile::TempDir,
    socket: String,
}

impl Daemon {
    /// Starts casebmcd with its files in a new directory. `config` and
    /// `state` are written there first (None: no file).
    fn start(config: Option<&str>, state: Option<&str>) -> Daemon {
        let dir = tempfile::tempdir().unwrap();
        if let Some(c) = config {
            std::fs::write(dir.path().join("casebmc.toml"), c).unwrap();
        }
        if let Some(s) = state {
            std::fs::write(dir.path().join("state.toml"), s).unwrap();
        }
        let socket = dir.path().join("sock").display().to_string();
        let child = Command::new(env!("CARGO_BIN_EXE_casebmcd"))
            .arg("--simulate")
            .arg("--config")
            .arg(dir.path().join("casebmc.toml"))
            .arg("--state")
            .arg(dir.path().join("state.toml"))
            .arg("--vendor-dir")
            .arg(dir.path().join("vendor"))
            .arg("--socket")
            .arg(&socket)
            .env_remove("NOTIFY_SOCKET")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let d = Daemon { child, dir, socket };
        let deadline = Instant::now() + Duration::from_secs(20);
        while d.try_call(Request::Ping).is_err() {
            assert!(Instant::now() < deadline, "casebmcd did not answer");
            std::thread::sleep(Duration::from_millis(50));
        }
        d
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn try_call(&self, req: Request) -> Result<Response, String> {
        ipc::call(&self.socket, &req, Duration::from_secs(10))
    }

    /// The answer's data, or its error.
    fn call(&self, req: Request) -> Result<Value, String> {
        let r = self.try_call(req).unwrap();
        if r.ok {
            Ok(r.data.unwrap_or(Value::Null))
        } else {
            Err(r.error.unwrap_or_default())
        }
    }

    fn get(&self, key: &str) -> Value {
        self.call(Request::ConfigGet { key: Some(key.into()), origin: false }).unwrap()
    }

    fn set(&self, key: &str, value: &str) -> Result<Value, String> {
        self.call(Request::ConfigSet { key: key.into(), value: value.into() })
    }

    fn state(&self) -> String {
        std::fs::read_to_string(self.path("state.toml")).unwrap_or_default()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // SAFETY: kill has no memory preconditions.
        unsafe { libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.child.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

#[test]
fn runtime_settings_are_kept_in_the_state_file() {
    let d = Daemon::start(Some("[rgb]\nbrightness = 30\n"), None);
    assert_eq!(d.get("rgb.brightness"), 30);

    let r = d.set("rgb.brightness", "70").unwrap();
    assert_eq!(r["restart_needed"], false);
    assert_eq!(d.get("rgb.brightness"), 70);
    assert!(d.state().contains("brightness = 70"), "{}", d.state());

    // Checked before anything is saved.
    assert!(d.set("rgb.style", "sparkle").unwrap_err().contains("sparkle"));
    assert_eq!(d.get("rgb.style"), "breathing");
    assert!(d.set("events.vibration", "explode").is_err());
    assert!(d.set("api.socket", "/tmp/elsewhere").unwrap_err().contains("config file"));
    assert!(!d.state().contains("sparkle"));

    // Upstream action names are accepted and stored as written.
    d.set("events.vibration", "oled_wake_page_next").unwrap();
    assert_eq!(d.get("events.vibration"), "oled_wake_next");
    assert!(d.state().contains("oled_wake_page_next"), "{}", d.state());

    assert_eq!(d.set("button.grab", "true").unwrap()["restart_needed"], true);

    let r = d.call(Request::ConfigUnset { key: "rgb.brightness".into() }).unwrap();
    assert_eq!(r["restart_needed"], false);
    assert_eq!(d.get("rgb.brightness"), 30);
    assert!(!d.state().contains("brightness"), "{}", d.state());
    assert!(d.call(Request::ConfigUnset { key: "rgb.brightness".into() }).is_err());
}

#[test]
fn a_broken_file_keeps_the_runtime_settings() {
    let d = Daemon::start(Some("[rgb\n"), Some("[rgb]\nbrightness = 40\n"));
    // Started with the defaults and the state, which is not overwritten.
    assert_eq!(d.get("rgb.brightness"), 40);
    d.set("rgb.speed", "10").unwrap();
    let state = d.state();
    assert!(state.contains("brightness = 40") && state.contains("speed = 10"), "{}", state);

    assert!(d.call(Request::ConfigReload).is_err());
    write(&d.path("casebmc.toml"), "[rgb]\nbrightness = 20\nspeed = 90\n");
    let r = d.call(Request::ConfigReload).unwrap();
    assert_eq!(r["restart_needed"], serde_json::json!([]));
    assert_eq!(d.get("rgb.brightness"), 40, "the state wins over the file");

    // A broken file on reload leaves the running settings alone.
    write(&d.path("casebmc.toml"), "[oled]\ncontrast = \"high\"\n");
    let e = d.call(Request::ConfigReload).unwrap_err();
    assert!(e.contains("casebmc.toml"), "{}", e);
    assert_eq!(d.get("rgb.speed"), 10);
    d.set("rgb.speed", "20").unwrap();
    assert!(d.state().contains("speed = 20"));

    write(&d.path("casebmc.toml"), "[http]\nlisten = \"127.0.0.1:1\"\n");
    let r = d.call(Request::ConfigReload).unwrap();
    assert_eq!(r["restart_needed"], serde_json::json!(["http"]));
}

#[test]
fn the_line_limit_is_per_request() {
    let d = Daemon::start(None, None);
    let s = UnixStream::connect(&d.socket).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut w = s.try_clone().unwrap();
    let mut r = BufReader::new(s);
    // More than 1 MiB in all over one connection, each line well under it.
    let line = format!("{{\"cmd\":\"ping\"}}{}\n", " ".repeat(4000));
    let mut answer = String::new();
    for _ in 0..300 {
        w.write_all(line.as_bytes()).unwrap();
        answer.clear();
        r.read_line(&mut answer).unwrap();
        let resp: Response = serde_json::from_str(&answer).unwrap();
        assert!(resp.ok, "{}", answer);
    }
    // One line over the limit ends the connection.
    let long = "x".repeat((1 << 20) + 10);
    let _ = w.write_all(long.as_bytes());
    answer.clear();
    let n = r.read_line(&mut answer).unwrap_or(0);
    assert_eq!(n, 0, "{}", answer);
    // The daemon still serves new connections.
    assert_eq!(d.call(Request::Ping).unwrap(), "pong");
}
