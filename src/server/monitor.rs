//! The monitor of one stack (`casebmc-stack-monitor@<name>.service`): checks
//! the stack, runs commands when its state changes and writes the state in
//! the format of casebmc's services (`services.rs`).
//!
//! States: `starting` (just started, no verdict yet), `up`, `down`,
//! `stopping` (the monitor is ending) and `stopped` (ended with the stack).
//! The rules:
//!
//! - At start the stack counts as down: `ON_DOWN` runs once (until it
//!   succeeds), so the safe side holds until checks say otherwise.
//! - `UP_AFTER` passing checks in a row make it up and run `ON_UP`.
//! - `DOWN_AFTER` failing checks in a row make it down and run `ON_DOWN`
//!   (retried at the next check when it fails).
//! - A container of the stack being killed, stopped, dying, running out of
//!   memory or paused makes it down at once.
//! - When the monitor ends (the stack stopping, shutdown, or the monitor
//!   failing), `ON_DOWN` runs. The state left is `stopped` when the stack
//!   was stopped, `down` when the monitor or the stack failed.
//! - The one exception is a restart of the monitor alone (`systemctl
//!   restart`, or a package upgrade) while the stack keeps running and the
//!   state is `up`: the old monitor hands over without `ON_DOWN`, and the
//!   new one, started within `HANDOVER_WINDOW`, begins `up` without the
//!   `ON_DOWN` at start. Its checks and events then go on as usual.
//!
//! `<stack>/monitor.conf` (optional), `KEY=value` lines:
//!
//! - `CHECK`: a command; exit status 0 means healthy. Default: every
//!   container of the stack is running, and healthy if it has a health
//!   check. A container whose health check is still `starting` (just
//!   started, or Docker restarted) counts neither way.
//! - `ON_UP`, `ON_DOWN`: commands run when the state changes.
//! - `INTERVAL` (10 s), `UP_AFTER` (3), `DOWN_AFTER` (2),
//!   `RESTART_AFTER` (0: never): restart the stack after this many failing
//!   checks in a row.
//!
//! Commands run with `sh` as root (see `stack_sh`). The state file is
//! `<server.state_dir>/<name>.json`; its `checked` is renewed at every
//! check, so `INTERVAL` must stay well below casebmc's
//! `services.stale_after`.

use super::{compose, run_captured, stack_sh, Dirs};
use crate::util::{atomic_write, local_datetime, unix_secs};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Docker events that make a stack down at once.
const STOP_ACTIONS: [&str; 5] = ["kill", "stop", "die", "oom", "pause"];
const HOOK_TIMEOUT: Duration = Duration::from_secs(90);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
const DOCKER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long after a handover a new monitor may take it over.
const HANDOVER_WINDOW: u64 = 120;

#[derive(Debug, Clone, PartialEq)]
pub struct Conf {
    pub check: String,
    pub on_up: String,
    pub on_down: String,
    pub interval: u64,
    pub up_after: u32,
    pub down_after: u32,
    pub restart_after: u32,
}

impl Default for Conf {
    fn default() -> Self {
        Conf {
            check: String::new(),
            on_up: String::new(),
            on_down: String::new(),
            interval: 10,
            up_after: 3,
            down_after: 2,
            restart_after: 0,
        }
    }
}

/// Reads `monitor.conf`. Unknown keys and bad numbers are reported and
/// left at their defaults.
pub fn parse_conf(text: &str) -> (Conf, Vec<String>) {
    let mut c = Conf::default();
    let mut warnings = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            warnings.push(format!("line {}: not KEY=value", n + 1));
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        let mut num = |min: u64, max: u64| match v.parse::<u64>() {
            Ok(x) if (min..=max).contains(&x) => Some(x),
            _ => {
                warnings.push(format!("line {}: {} must be {}-{}", n + 1, k, min, max));
                None
            }
        };
        match k {
            "CHECK" => c.check = v.into(),
            "ON_UP" => c.on_up = v.into(),
            "ON_DOWN" => c.on_down = v.into(),
            "INTERVAL" => c.interval = num(1, 3600).unwrap_or(c.interval),
            "UP_AFTER" => c.up_after = num(1, 1000).map_or(c.up_after, |x| x as u32),
            "DOWN_AFTER" => c.down_after = num(1, 1000).map_or(c.down_after, |x| x as u32),
            "RESTART_AFTER" => c.restart_after = num(0, 1000).map_or(c.restart_after, |x| x as u32),
            _ => warnings.push(format!("line {}: unknown key {}", n + 1, k)),
        }
    }
    (c, warnings)
}

pub fn load_conf(dirs: &Dirs, name: &str) -> Conf {
    let path = dirs.stack(name).join("monitor.conf");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let (c, warnings) = parse_conf(&text);
    for w in warnings {
        println!("{}: {}", path.display(), w);
    }
    c
}

/// The result of one check.
#[derive(Debug, Clone, PartialEq)]
pub enum Check {
    Pass(String),
    Fail(String),
    /// Neither: a health check is still starting.
    Wait(String),
}

fn field<'a>(r: &[&'a str], i: usize) -> &'a str {
    r.get(i).copied().unwrap_or("")
}

/// The default check, from `docker ps --format '{{.Names}}\t{{.State}}\t{{.Status}}'`.
pub fn judge(ps: &str) -> Check {
    let rows: Vec<Vec<&str>> = ps.lines().filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').collect()).collect();
    if rows.is_empty() {
        return Check::Fail("no containers".into());
    }
    let bad: Vec<String> = rows
        .iter()
        .filter(|r| field(r, 1) != "running" || field(r, 2).contains("(unhealthy)"))
        .map(|r| format!("{}={}", field(r, 0), field(r, 1)))
        .collect();
    if !bad.is_empty() {
        return Check::Fail(bad.join(", "));
    }
    let starting: Vec<&str> = rows.iter().filter(|r| field(r, 2).contains("(health: starting)")).map(|r| field(r, 0)).collect();
    if !starting.is_empty() {
        return Check::Wait(format!("waiting for health checks: {}", starting.join(", ")));
    }
    Check::Pass(format!("{} running", if rows.len() == 1 { "1 container".to_string() } else { format!("{} containers", rows.len()) }))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Word {
    Starting,
    Up,
    Down,
    Stopping,
    Stopped,
}

impl Word {
    pub fn name(self) -> &'static str {
        match self {
            Word::Starting => "starting",
            Word::Up => "up",
            Word::Down => "down",
            Word::Stopping => "stopping",
            Word::Stopped => "stopped",
        }
    }
}

/// What the monitor knows, without the commands it runs (tested alone).
#[derive(Debug, Clone)]
pub struct Tracker {
    pub state: Word,
    pub since: u64,
    pub ok: u32,
    pub ng: u32,
    pub last: String,
    /// Down only as the safe side at start: shown as `starting` until a
    /// verdict.
    pub initial: bool,
    /// Set by a monitor that ended handing over to the next one (the time).
    pub handover: Option<u64>,
}

impl Tracker {
    pub fn new(now: u64) -> Tracker {
        Tracker { state: Word::Starting, since: now, ok: 0, ng: 0, last: String::new(), initial: true, handover: None }
    }

    /// Begins from the state a previous monitor handed over, if it did so
    /// `up` within `HANDOVER_WINDOW` of `now`.
    pub fn take_over(&mut self, prev: &Value, now: u64) -> bool {
        let at = prev["handover"].as_u64();
        let fresh = at.is_some_and(|t| t <= now && now - t <= HANDOVER_WINDOW);
        if !fresh || prev["state"].as_str() != Some("up") {
            return false;
        }
        self.state = Word::Up;
        self.initial = false;
        self.since = prev["since"].as_u64().unwrap_or(now);
        self.last = "taken over from the previous monitor".into();
        true
    }

    pub fn reported(&self) -> Word {
        if self.initial && self.state == Word::Down {
            Word::Starting
        } else {
            self.state
        }
    }

    /// Takes a check's result; returns the state to move to and whether to
    /// restart the stack.
    pub fn checked(&mut self, c: Check, conf: &Conf) -> (Option<Word>, bool) {
        match c {
            Check::Pass(m) => {
                self.ok += 1;
                self.ng = 0;
                self.last = m;
            }
            Check::Fail(m) => {
                self.ok = 0;
                self.ng += 1;
                self.last = m;
            }
            Check::Wait(m) => self.last = m,
        }
        if self.ng >= conf.down_after {
            self.initial = false;
        }
        let to = if self.ok >= conf.up_after && self.state != Word::Up {
            Some(Word::Up)
        } else if self.ng >= conf.down_after && self.state != Word::Down {
            Some(Word::Down)
        } else {
            None
        };
        let restart = conf.restart_after > 0 && self.ng > 0 && self.ng.is_multiple_of(conf.restart_after);
        (to, restart)
    }

    /// Takes a Docker event (`<action> <container>`); returns `Down` when it
    /// stops a container.
    pub fn event(&mut self, ev: &str) -> Option<Word> {
        if !STOP_ACTIONS.iter().any(|a| ev.starts_with(a)) {
            return None;
        }
        self.ok = 0;
        self.initial = false;
        self.last = format!("event: {}", ev);
        (self.state != Word::Down).then_some(Word::Down)
    }

    /// After the command of a move ran: the move holds only if it succeeded.
    pub fn moved(&mut self, to: Word, hook_ok: bool, now: u64) {
        self.initial = false;
        if hook_ok {
            self.state = to;
            self.since = now;
        }
    }

    pub fn to_json(&self, name: &str, now: u64) -> Value {
        let mut v = json!({
            "stack": name,
            "state": self.reported().name(),
            "since": self.since,
            "checked": now,
            "ok": self.ok,
            "ng": self.ng,
            "last": self.last,
            "detail": self.last,
        });
        if let Some(t) = self.handover {
            v["handover"] = json!(t);
        }
        v
    }
}

/// One stack's monitor at work.
struct Monitor<'a> {
    dirs: &'a Dirs,
    name: &'a str,
    conf: Conf,
    t: Tracker,
}

impl Monitor<'_> {
    fn save(&self) {
        let now = unix_secs();
        let path = self.dirs.state_file(self.name);
        let body = self.t.to_json(self.name, now).to_string();
        let r = std::fs::create_dir_all(&self.dirs.state).and_then(|_| atomic_write(&path, body.as_bytes(), 0o644));
        if let Err(e) = r {
            println!("cannot write {}: {}", path.display(), e);
        }
    }

    fn sh(&self, script: &str, timeout: Duration) -> super::Outcome {
        let mut c = stack_sh(self.dirs, self.name);
        c.arg("-c").arg(script);
        run_captured(c, timeout)
    }

    /// Runs `ON_UP` or `ON_DOWN`; nothing set counts as success.
    fn hook(&self, key: &str) -> bool {
        let script = if key == "ON_UP" { &self.conf.on_up } else { &self.conf.on_down };
        if script.is_empty() {
            return true;
        }
        let o = self.sh(script, HOOK_TIMEOUT);
        println!("{}: {} ({})", key, if o.ok { "done" } else { "failed" }, o.message);
        o.ok
    }

    fn go(&mut self, to: Word, reason: &str) {
        if to == self.t.state {
            return;
        }
        println!("{} -> {}: {}", self.t.state.name(), to.name(), reason);
        let ok = self.hook(if to == Word::Up { "ON_UP" } else { "ON_DOWN" });
        self.t.moved(to, ok, unix_secs());
        self.save();
    }

    fn check(&self, project: &str) -> Check {
        if !self.conf.check.is_empty() {
            let o = self.sh(&self.conf.check, CHECK_TIMEOUT);
            return if o.ok { Check::Pass(o.message) } else { Check::Fail(o.message) };
        }
        let mut c = Command::new("docker");
        c.args(["ps", "-a", "--filter", &format!("label=com.docker.compose.project={}", project)])
            .args(["--format", "{{.Names}}\t{{.State}}\t{{.Status}}"]);
        let o = run_captured(c, DOCKER_TIMEOUT);
        if !o.ok {
            return Check::Fail(format!("docker ps: {}", o.message));
        }
        judge(&o.stdout)
    }
}

/// The Compose project name of a stack (Compose drops some characters of
/// the directory name: `_template` becomes `template`).
pub fn project_name(dirs: &Dirs, name: &str) -> String {
    let mut c = compose(&dirs.stack(name));
    c.args(["config", "--format", "json"]);
    let o = run_captured(c, CHECK_TIMEOUT);
    if o.ok {
        if let Some(n) = serde_json::from_str::<Value>(&o.stdout).ok().and_then(|v| v["name"].as_str().map(String::from)) {
            return n;
        }
    }
    let n: String = name.chars().map(|c| c.to_ascii_lowercase()).filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_').collect();
    n.trim_start_matches(['-', '_']).to_string()
}

/// Feeds the stack's container events into `tx`, reconnecting to Docker
/// when the stream ends.
fn watch_events(project: String, tx: mpsc::Sender<String>) {
    loop {
        let child = Command::new("docker")
            .args(["events", "--filter", "type=container"])
            .args(["--filter", &format!("label=com.docker.compose.project={}", project)])
            .args(["--format", "{{.Action}} {{.Actor.Attributes.name}}"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn();
        match child {
            Ok(mut ch) => {
                if let Some(out) = ch.stdout.take() {
                    for line in BufReader::new(out).lines().map_while(Result::ok) {
                        if tx.send(line.trim().to_string()).is_err() {
                            let _ = ch.kill();
                            let _ = ch.wait();
                            return;
                        }
                    }
                }
                let _ = ch.wait();
            }
            Err(e) => println!("cannot read Docker events: {}", e),
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// `ExecStart` of the monitor's unit. Runs until stopped.
pub fn run(dirs: &Dirs, name: &str) -> Result<(), String> {
    super::stack_dir(dirs, name)?;
    let conf = load_conf(dirs, name);
    let interval = Duration::from_secs(conf.interval);
    let project = project_name(dirs, name);
    let mut m = Monitor { dirs, name, conf, t: Tracker::new(unix_secs()) };
    println!(
        "monitoring {} (project {}): {}, every {} s",
        name,
        project,
        if m.conf.check.is_empty() { "every container running and healthy" } else { &m.conf.check },
        m.conf.interval
    );
    let prev = read_state(dirs, name).unwrap_or(Value::Null);
    if m.t.take_over(&prev, unix_secs()) {
        println!("taken over from the previous monitor: up, no ON_DOWN");
        m.save();
    } else {
        m.save();
        // Down to begin with: the safe side.
        while !m.hook("ON_DOWN") {
            m.save();
            std::thread::sleep(interval);
        }
        m.t.state = Word::Down;
        m.save();
    }
    let (tx, rx) = mpsc::channel();
    {
        let project = project.clone();
        std::thread::spawn(move || watch_events(project, tx));
    }
    let mut next_check = Instant::now();
    loop {
        match rx.recv_timeout(next_check.saturating_duration_since(Instant::now())) {
            Ok(ev) => {
                if let Some(to) = m.t.event(&ev) {
                    println!("container event: {}", ev);
                    let reason = m.t.last.clone();
                    m.go(to, &reason);
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(next_check.saturating_duration_since(Instant::now())),
        }
        next_check = Instant::now() + interval;
        let c = m.check(&project);
        let (to, restart) = m.t.checked(c, &m.conf);
        if let Some(to) = to {
            let reason = m.t.last.clone();
            m.go(to, &reason);
        }
        if restart {
            println!("{} failed checks in a row: restarting the stack", m.t.ng);
            let _ = Command::new("systemctl").args(["restart", "--no-block", &super::stack::unit(name)]).stdin(Stdio::null()).status();
        }
        m.save();
    }
}

/// Why the monitor ended, and the state to leave: `stopped` when the stack
/// was stopped (or the host shuts down), `down` when the monitor itself or
/// the stack failed. systemd passes `SERVICE_RESULT` to `ExecStopPost`.
fn end_reason(name: &str) -> (Word, String) {
    let result = std::env::var("SERVICE_RESULT").unwrap_or_else(|_| "success".into());
    if result != "success" {
        return (Word::Down, format!("the monitor failed ({})", result));
    }
    let mut c = Command::new("systemctl");
    c.args(["show", "-P", "Result", &super::stack::unit(name)]);
    let o = run_captured(c, Duration::from_secs(10));
    if !o.ok {
        return (Word::Down, format!("cannot read the stack's state ({})", o.message));
    }
    match o.stdout.trim() {
        "success" | "" => (Word::Stopped, "the stack was stopped".into()),
        r => (Word::Down, format!("the stack failed ({})", r)),
    }
}

/// Whether the monitor ends only to start again while its stack keeps
/// running: `jobs` is `systemctl list-jobs --no-legend` (JOB UNIT TYPE
/// STATE), `stack_state` the stack unit's `ActiveState`.
pub fn restarting_alone(jobs: &str, monitor_unit: &str, stack_unit: &str, stack_state: &str) -> bool {
    let mut restart = false;
    for l in jobs.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        match (f.get(1), f.get(2)) {
            (Some(u), _) if *u == stack_unit => return false,
            (Some(u), Some(t)) if *u == monitor_unit => restart = matches!(*t, "restart" | "try-restart" | "reload-or-restart"),
            _ => {}
        }
    }
    restart && stack_state == "active"
}

/// Asks systemd whether this stop is a restart of the monitor alone (see
/// `restarting_alone`); any doubt counts as no.
fn handing_over(name: &str) -> bool {
    if std::env::var("SERVICE_RESULT").map_or(true, |r| r != "success") {
        return false;
    }
    let mut jobs = Command::new("systemctl");
    jobs.args(["list-jobs", "--no-legend", "--no-pager"]);
    let jobs = run_captured(jobs, Duration::from_secs(10));
    let mut state = Command::new("systemctl");
    state.args(["show", "-P", "ActiveState", &super::stack::unit(name)]);
    let state = run_captured(state, Duration::from_secs(10));
    jobs.ok && state.ok && restarting_alone(&jobs.stdout, &super::stack::monitor_unit(name), &super::stack::unit(name), state.stdout.trim())
}

/// `ExecStopPost` of the monitor's unit: runs `ON_DOWN` (6 tries, 5 s
/// apart), except when handing over `up` to the next monitor.
pub fn stop(dirs: &Dirs, name: &str) -> Result<(), String> {
    // Not stack_dir(): ON_DOWN must run even if the stack was removed meanwhile.
    if !super::is_stack_name(name) {
        return Err(format!("`{}` is not a stack name", name));
    }
    let prev = read_state(dirs, name);
    if prev.as_ref().and_then(|v| v["state"].as_str()) == Some("up") && handing_over(name) {
        let now = unix_secs();
        let mut t = Tracker::new(now);
        t.state = Word::Up;
        t.initial = false;
        t.since = prev.as_ref().and_then(|v| v["since"].as_u64()).unwrap_or(now);
        t.last = "the monitor is restarting; the stack keeps running".into();
        t.handover = Some(now);
        let m = Monitor { dirs, name, conf: Conf::default(), t };
        m.save();
        println!("handing over to the next monitor: up, no ON_DOWN");
        return Ok(());
    }
    let mut m = Monitor { dirs, name, conf: load_conf(dirs, name), t: Tracker::new(unix_secs()) };
    m.t.initial = false;
    m.t.state = Word::Stopping;
    m.t.last = "the monitor is stopping".into();
    m.save();
    let (end, why) = end_reason(name);
    for i in 0..6 {
        if i > 0 {
            std::thread::sleep(Duration::from_secs(5));
        }
        if m.hook("ON_DOWN") {
            m.t.state = end;
            m.t.last = why;
            m.save();
            return Ok(());
        }
    }
    m.t.state = Word::Down;
    m.t.last = format!("{} (ON_DOWN failed)", why);
    m.save();
    Err(format!("ON_DOWN of {} failed", name))
}

fn read_state(dirs: &Dirs, name: &str) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(dirs.state_file(name)).ok()?).ok()
}

/// The state word of a stack's monitor, `-` if none.
pub fn state_word(dirs: &Dirs, name: &str) -> String {
    read_state(dirs, name).and_then(|v| v["state"].as_str().map(String::from)).unwrap_or_else(|| "-".into())
}

/// One line per stack (every state file when `names` is empty).
pub fn status(dirs: &Dirs, names: &[String]) -> String {
    let mut names = names.to_vec();
    if names.is_empty() {
        names = std::fs::read_dir(&dirs.state)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(String::from))
                    .filter(|n| super::is_stack_name(n))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
    }
    let mut out = String::new();
    for name in names {
        match read_state(dirs, &name) {
            Some(v) => {
                let t = |k: &str| v[k].as_u64().map(local_datetime).unwrap_or_else(|| "?".into());
                out.push_str(&format!(
                    "{}: {} (since {}; last check {}: {})\n",
                    name,
                    v["state"].as_str().unwrap_or("?"),
                    t("since"),
                    t("checked"),
                    v["last"].as_str().unwrap_or("")
                ));
            }
            None => out.push_str(&format!("{}: no record (not monitored)\n", name)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conf_keys_numbers_and_warnings() {
        let (c, w) = parse_conf("# x\nCHECK = curl -fs http://127.0.0.1/ \nON_DOWN=a=b\nINTERVAL=5\nUP_AFTER=0\nFOO=1\nnope\n");
        assert_eq!(c.check, "curl -fs http://127.0.0.1/");
        assert_eq!(c.on_down, "a=b");
        assert_eq!(c.interval, 5);
        assert_eq!(c.up_after, 3);
        assert_eq!(w.len(), 3, "{:?}", w);
        assert_eq!(parse_conf("").0, Conf::default());
    }

    #[test]
    fn default_check_verdicts() {
        assert_eq!(judge(""), Check::Fail("no containers".into()));
        assert_eq!(judge("a\trunning\tUp 2 hours\nb\trunning\tUp 1 hour (healthy)\n"), Check::Pass("2 containers running".into()));
        assert_eq!(judge("a\texited\tExited (1)\nb\trunning\tUp (unhealthy)\n"), Check::Fail("a=exited, b=running".into()));
        assert!(matches!(judge("a\trunning\tUp 3 seconds (health: starting)\n"), Check::Wait(_)));
    }

    #[test]
    fn up_and_down_take_runs_of_checks() {
        let conf = Conf::default();
        let mut t = Tracker::new(0);
        t.state = Word::Down;
        assert_eq!(t.reported(), Word::Starting);
        let pass = || Check::Pass("ok".into());
        let fail = || Check::Fail("bad".into());
        assert_eq!(t.checked(pass(), &conf), (None, false));
        // A health check still starting does not break the run.
        assert_eq!(t.checked(Check::Wait("w".into()), &conf), (None, false));
        assert_eq!(t.checked(pass(), &conf), (None, false));
        assert_eq!(t.checked(pass(), &conf), (Some(Word::Up), false));
        t.moved(Word::Up, true, 5);
        assert_eq!((t.reported(), t.since), (Word::Up, 5));
        assert_eq!(t.checked(fail(), &conf), (None, false));
        assert_eq!(t.checked(fail(), &conf), (Some(Word::Down), false));
        // ON_DOWN failed: still up, and tried again at the next check.
        t.moved(Word::Down, false, 9);
        assert_eq!(t.state, Word::Up);
        assert_eq!(t.checked(fail(), &conf), (Some(Word::Down), false));
    }

    #[test]
    fn events_and_restarts() {
        let conf = Conf { restart_after: 2, ..Conf::default() };
        let mut t = Tracker::new(0);
        t.state = Word::Up;
        assert_eq!(t.event("start web-1"), None);
        assert_eq!(t.event("die web-1"), Some(Word::Down));
        assert_eq!(t.last, "event: die web-1");
        t.moved(Word::Down, true, 1);
        assert_eq!(t.event("kill web-1"), None);
        let fail = || Check::Fail("bad".into());
        assert_eq!(t.checked(fail(), &conf), (None, false));
        assert_eq!(t.checked(fail(), &conf), (None, true));
        assert_eq!(t.checked(fail(), &conf), (None, false));
        assert_eq!(t.checked(fail(), &conf), (None, true));
    }

    #[test]
    fn state_files_read_back() {
        let d = tempfile::tempdir().unwrap();
        let dirs = Dirs { stacks: d.path().join("stacks"), state: d.path().join("run") };
        std::fs::create_dir_all(dirs.stack("web")).unwrap();
        std::fs::write(dirs.stack("web").join("compose.yaml"), "services: {}\n").unwrap();
        let m = Monitor { dirs: &dirs, name: "web", conf: Conf::default(), t: Tracker::new(100) };
        m.save();
        assert_eq!(state_word(&dirs, "web"), "starting");
        assert_eq!(state_word(&dirs, "db"), "-");
        let raw = std::fs::read(dirs.state_file("web")).unwrap();
        let s = crate::services::parse("web", "web.json", Ok(&raw), None, unix_secs(), 60);
        assert_eq!(s.state, crate::services::State::Starting);
        assert!(status(&dirs, &[]).starts_with("web: starting (since "));
        assert!(status(&dirs, &["db".into()]).contains("no record"));
        // The hooks run in the stack's environment.
        let m = Monitor {
            dirs: &dirs,
            name: "web",
            conf: Conf { on_down: "test \"$STACK\" = web".into(), on_up: "exit 1".into(), ..Conf::default() },
            t: Tracker::new(0),
        };
        assert!(m.hook("ON_DOWN"));
        assert!(!m.hook("ON_UP"));
    }

    #[test]
    fn handover_only_on_a_restart_of_the_monitor_alone() {
        let (mon, stack) = ("casebmc-stack-monitor@web.service", "casebmc-stack@web.service");
        let restart = "123 casebmc-stack-monitor@web.service restart running\n";
        assert!(restarting_alone(restart, mon, stack, "active"));
        assert!(restarting_alone("9 casebmc-stack-monitor@web.service try-restart running\n", mon, stack, "active"));
        // Stopped (the stack stopping, shutdown), or no job seen: ON_DOWN.
        assert!(!restarting_alone("123 casebmc-stack-monitor@web.service stop running\n", mon, stack, "active"));
        assert!(!restarting_alone("", mon, stack, "active"));
        // The stack has a job of its own (restart, stop) or is not active.
        assert!(!restarting_alone(&format!("{}124 casebmc-stack@web.service restart waiting\n", restart), mon, stack, "active"));
        assert!(!restarting_alone(restart, mon, stack, "deactivating"));
        // Another stack's jobs do not count.
        assert!(restarting_alone(&format!("{}5 casebmc-stack@db.service stop running\n", restart), mon, stack, "active"));
        assert!(!restarting_alone("123 casebmc-stack-monitor@webx.service restart running\n", mon, stack, "active"));
    }

    #[test]
    fn take_over_needs_a_fresh_up_handover() {
        let mut t = Tracker::new(0);
        t.handover = Some(1000);
        let v = t.to_json("web", 1000);
        assert_eq!(v["handover"], 1000);
        let prev = json!({ "state": "up", "since": 50, "handover": 1000 });
        let mut n = Tracker::new(1010);
        assert!(n.take_over(&prev, 1010));
        assert_eq!((n.reported(), n.since, n.initial), (Word::Up, 50, false));
        assert!(n.to_json("web", 1010).get("handover").is_none());
        assert!(!Tracker::new(0).take_over(&prev, 1000 + HANDOVER_WINDOW + 1));
        assert!(!Tracker::new(0).take_over(&prev, 999));
        assert!(!Tracker::new(0).take_over(&json!({ "state": "down", "handover": 1000 }), 1000));
        assert!(!Tracker::new(0).take_over(&json!({ "state": "up", "since": 50 }), 1000));
        assert!(!Tracker::new(0).take_over(&Value::Null, 1000));
    }
}
