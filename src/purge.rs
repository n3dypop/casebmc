//! `casebmc pironman5 purge`: finds and removes what the SunFounder pironman5
//! installer (1.3.x, `install.sh` v1) left on the system.
//!
//! By default it only reports. With `apply` it changes the system; every
//! configuration file it edits is first copied to
//! `/var/backups/pironman5-purge-<time>/` (same layout). Optional parts
//! (UPS driver, InfluxDB, HDMI EDID, ...) are kept unless asked for.
//! With `root` set, every path is taken under that directory and no
//! external command runs (for tests).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Influx {
    #[default]
    Keep,
    DropDb,
    Purge,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub apply: bool,
    pub root: Option<PathBuf>,
    pub user: Option<String>,
    pub pipower5: bool,
    pub influx: Influx,
    pub hdmi_edid: bool,
    pub i2c_dev: bool,
    pub trixie_source: bool,
    pub lgpio_source: bool,
    pub autologin: bool,
    pub apt_packages: bool,
}

impl Options {
    pub fn all(&mut self) {
        self.pipower5 = true;
        self.influx = Influx::Purge;
        self.hdmi_edid = true;
        self.trixie_source = true;
        self.lgpio_source = true;
        self.autologin = true;
        self.apt_packages = true;
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub text: String,
    pub found: u32,
    pub changed: u32,
    pub warned: u32,
    pub backup_dir: Option<PathBuf>,
}

struct Purge<'a> {
    o: &'a Options,
    root: PathBuf,
    test: bool,
    backup_dir: PathBuf,
    r: Report,
}

const OVERLAYS: &[&str] = &["sunfounder-pironman5", "sunfounder-pironman5mini", "sunfounder-pironman5nas", "sunfounder-pironman5promax"];

impl Purge<'_> {
    fn p(&self, logical: &str) -> PathBuf {
        self.root.join(logical.trim_start_matches('/'))
    }

    fn logical(&self, real: &Path) -> String {
        match real.strip_prefix(&self.root) {
            Ok(rest) => format!("/{}", rest.display()),
            Err(_) => real.display().to_string(),
        }
    }

    fn exists(p: &Path) -> bool {
        fs::symlink_metadata(p).is_ok()
    }

    fn say(&mut self, s: &str) {
        self.r.text.push_str(s);
        self.r.text.push('\n');
    }

    fn section(&mut self, s: &str) {
        let _ = write!(self.r.text, "\n== {}\n", s);
    }

    fn found(&mut self, s: &str) {
        self.r.found += 1;
        self.say(&format!("  [found] {}", s));
    }

    fn keep(&mut self, s: &str) {
        self.say(&format!("  [kept]  {}", s));
    }

    fn warn(&mut self, s: &str) {
        self.r.warned += 1;
        self.say(&format!("  [check] {}", s));
    }

    fn done(&mut self, s: &str) {
        self.r.changed += 1;
        self.say(&format!("  [done]  {}", s));
    }

    fn run(&mut self, argv: &[&str]) -> bool {
        if self.o.apply && !self.test {
            let mut cmd = Command::new(argv[0]);
            if argv[0] == "apt-get" {
                // Wait for a running apt (unattended upgrades, PackageKit) instead of failing.
                cmd.args(["-o", "DPkg::Lock::Timeout=300"]);
            }
            let out = cmd.args(&argv[1..]).env("DEBIAN_FRONTEND", "noninteractive").output();
            let (ok, why) = match out {
                Ok(o) if o.status.success() => (true, String::new()),
                Ok(o) => {
                    let e = String::from_utf8_lossy(&o.stderr);
                    (false, e.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string())
                }
                Err(e) => (false, e.to_string()),
            };
            if !ok {
                self.warn(&format!("failed: {}{}", argv.join(" "), if why.is_empty() { String::new() } else { format!(" ({})", why) }));
            }
            ok
        } else {
            self.say(&format!("      $ {}", argv.join(" ")));
            true
        }
    }

    fn has_cmd(&self, name: &str) -> bool {
        !self.test && std::env::var_os("PATH").map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file())).unwrap_or(false)
    }

    fn capture(&self, argv: &[&str]) -> Option<String> {
        if self.test {
            return None;
        }
        let o = Command::new(argv[0]).args(&argv[1..]).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).to_string())
    }

    fn backup(&mut self, real: &Path) -> std::io::Result<()> {
        if !real.exists() {
            return Ok(());
        }
        let dst = self.backup_dir.join(self.logical(real).trim_start_matches('/'));
        if let Some(d) = dst.parent() {
            fs::create_dir_all(d)?;
        }
        if real.is_dir() {
            copy_dir(real, &dst)
        } else {
            fs::copy(real, &dst).map(|_| ())
        }
    }

    fn remove_path(&mut self, logical: &str, what: &str) {
        let p = self.p(logical);
        if !Self::exists(&p) {
            return;
        }
        self.found(&format!("{}: {}", what, logical));
        if self.o.apply {
            let r =
                if fs::symlink_metadata(&p).map(|m| m.is_dir()).unwrap_or(false) { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
            match r {
                Ok(()) => self.done(&format!("removed {}", logical)),
                Err(e) => self.warn(&format!("cannot remove {}: {}", logical, e)),
            }
        }
    }

    /// Removes the lines matching `pred`, atomically, after a backup.
    fn edit_lines(&mut self, logical: &str, pred: impl Fn(&str) -> bool, what: &str) {
        let f = self.p(logical);
        // A link (in a user's home, say) is not followed by root.
        let Ok(meta) = fs::symlink_metadata(&f) else { return };
        if !meta.is_file() {
            if meta.file_type().is_symlink() {
                self.warn(&format!("{} is a link; not followed, check it by hand", logical));
            }
            return;
        }
        let Ok(text) = fs::read_to_string(&f) else { return };
        let hits: Vec<(usize, &str)> = text.lines().enumerate().filter(|(_, l)| pred(l)).collect();
        if hits.is_empty() {
            return;
        }
        self.found(&format!("{}: {}", what, logical));
        let shown: Vec<String> = hits.iter().map(|(i, l)| format!("        {}:{}", i + 1, l)).collect();
        for s in shown {
            self.say(&s);
        }
        if !self.o.apply {
            return;
        }
        let mut out: String = text.lines().filter(|l| !pred(l)).collect::<Vec<_>>().join("\n");
        if text.ends_with('\n') && !out.is_empty() {
            out.push('\n');
        }
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o7777
        };
        let r = self.backup(&f).and_then(|_| crate::util::atomic_write(&f, out.as_bytes(), mode)).and_then(|_| {
            // The new file keeps the old one's owner (a user's own file stays theirs).
            use std::os::unix::fs::MetadataExt;
            std::os::unix::fs::lchown(&f, Some(meta.uid()), Some(meta.gid()))
        });
        match r {
            Ok(()) => self.done(&format!("removed the lines from {}", logical)),
            Err(e) => self.warn(&format!("could not rewrite {} ({}); left unchanged", logical, e)),
        }
    }

    fn read(&self, logical: &str) -> Option<String> {
        fs::read_to_string(self.p(logical)).ok()
    }

    fn is_ours_git(&self, real: &Path, repo: &str) -> bool {
        fs::read_to_string(real.join(".git/config")).is_ok_and(|c| {
            c.lines().any(|l| {
                let l = l.trim();
                l.starts_with("url") && (l.ends_with(&format!("sunfounder/{}", repo)) || l.ends_with(&format!("sunfounder/{}.git", repo)))
            })
        })
    }

    fn group_members(&self, group: &str) -> Option<Vec<String>> {
        self.read("/etc/group")?.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.first() == Some(&group)).then(|| f.get(3).unwrap_or(&"").split(',').filter(|s| !s.is_empty()).map(String::from).collect())
        })
    }

    fn home_of(&self, user: &str) -> Option<String> {
        self.read("/etc/passwd")?.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.first() == Some(&user)).then(|| f.get(5).unwrap_or(&"").to_string())
        })
    }

    /// The copy of an overlay that a kernel package ships (the running kernel's
    /// first, else the last by name). Raspberry Pi OS copies these to the boot
    /// partition on every kernel update.
    fn kernel_overlay(&self, file: &str) -> Option<PathBuf> {
        if let Some(rel) = self.read("/proc/sys/kernel/osrelease") {
            let p = self.p(&format!("/usr/lib/modules/{}/dtb/overlays/{}", rel.trim(), file));
            if p.is_file() {
                return Some(p);
            }
        }
        let mut found: Vec<PathBuf> = Vec::new();
        if let Ok(rd) = fs::read_dir(self.p("/usr/lib")) {
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("linux-image-") {
                    found.push(e.path().join("overlays").join(file));
                }
            }
        }
        if let Ok(rd) = fs::read_dir(self.p("/usr/lib/modules")) {
            for e in rd.flatten() {
                found.push(e.path().join("dtb/overlays").join(file));
            }
        }
        found.retain(|p| p.is_file());
        found.sort();
        found.pop()
    }

    /// A boot overlay that the kernel package also ships is not removed (the next
    /// kernel update would bring it back); a SunFounder copy over it is replaced
    /// by the kernel's.
    fn restore_kernel_overlay(&mut self, logical: &str, kernel: &Path) {
        let p = self.p(logical);
        if fs::read(&p).ok() == fs::read(kernel).ok() {
            self.keep(&format!("{} (shipped with the kernel package; not loaded once the dtoverlay line is gone)", logical));
            return;
        }
        let from = self.logical(kernel);
        self.found(&format!("overlay {} differs from the kernel package's {}", logical, from));
        if self.o.apply {
            match self.backup(&p).and_then(|_| fs::copy(kernel, &p).map(|_| ())) {
                Ok(()) => self.done(&format!("restored {} from {}", logical, from)),
                Err(e) => self.warn(&format!("cannot restore {}: {}", logical, e)),
            }
        }
    }

    /// The installer runs `sudo pip` with the user's HOME, which leaves a
    /// root-owned `~/.cache` (and pip's cache in it).
    fn root_owned_cache(&mut self, home: &str) {
        use std::os::unix::fs::MetadataExt;
        let cache = format!("{}/.cache", home);
        // Not followed if it is a link: root must not touch where it points.
        let Ok(meta) = fs::symlink_metadata(self.p(&cache)) else { return };
        if !meta.is_dir() {
            return;
        }
        let Ok(owner) = fs::metadata(self.p(home)) else { return };
        if owner.uid() == 0 {
            return;
        }
        let mut names: Vec<String> = fs::read_dir(self.p(&cache))
            .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
            .unwrap_or_default();
        names.sort();
        for n in names {
            let logical = format!("{}/{}", cache, n);
            let p = self.p(&logical);
            if !fs::symlink_metadata(&p).is_ok_and(|m| m.uid() == 0) {
                continue;
            }
            let empty_dir = fs::read_dir(&p).is_ok_and(|mut rd| rd.next().is_none());
            if n == "pip" || empty_dir {
                self.remove_path(&logical, "root-owned cache left by the installer's sudo pip");
            } else {
                self.warn(&format!("{} is owned by root; check and remove or chown it by hand", logical));
            }
        }
        if meta.uid() == 0 {
            self.found(&format!("{} is owned by root (created by the installer); programs of the user cannot write it", cache));
            if self.o.apply {
                match std::os::unix::fs::lchown(self.p(&cache), Some(owner.uid()), Some(owner.gid())) {
                    Ok(()) => self.done(&format!("gave {} back to uid {}", cache, owner.uid())),
                    Err(e) => self.warn(&format!("cannot chown {}: {}", cache, e)),
                }
            }
        }
    }

    fn has_account(&self, file: &str, name: &str) -> bool {
        self.read(file).is_some_and(|t| t.lines().any(|l| l.starts_with(&format!("{}:", name))))
    }
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let t = e.file_type()?;
        let to = dst.join(e.file_name());
        if t.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else if t.is_file() {
            fs::copy(e.path(), to)?;
        }
    }
    Ok(())
}

/// Whether `line` is a `dtoverlay=` line for one of `names`.
pub fn is_overlay_line(line: &str, names: &[&str]) -> bool {
    let Some(rest) = line.trim_start().strip_prefix("dtoverlay=") else { return false };
    let name = rest.split([',', ' ', '\t', '#']).next().unwrap_or("").trim();
    names.contains(&name)
}

/// One transaction of `/var/log/apt/history.log`.
#[derive(Debug, Default, PartialEq)]
pub struct AptTx {
    pub cmdline: String,
    /// Newly installed packages and whether apt marked them automatic.
    pub installed: Vec<(String, bool)>,
}

pub fn parse_apt_history(text: &str) -> Vec<AptTx> {
    let mut out = Vec::new();
    let mut cur: Option<AptTx> = None;
    for line in text.lines() {
        if line.starts_with("Start-Date:") {
            out.extend(cur.take());
            cur = Some(AptTx::default());
        } else if let Some(t) = cur.as_mut() {
            if let Some(c) = line.strip_prefix("Commandline:") {
                t.cmdline = c.trim().to_string();
            } else if let Some(list) = line.strip_prefix("Install:") {
                // name:arch (version), name:arch (version, automatic), ...
                for part in list.split(')') {
                    let part = part.trim_start_matches(',').trim();
                    let Some((name, rest)) = part.split_once(" (") else { continue };
                    let name = name.split(':').next().unwrap_or(name).trim();
                    if !name.is_empty() {
                        t.installed.push((name.to_string(), rest.contains("automatic")));
                    }
                }
            }
        }
    }
    out.extend(cur);
    out
}

/// Packages `install.sh` asks apt for (v1 1.3.x), plus what its helpers install.
const INSTALLER_APT: &[&str] = &[
    "python3-pip",
    "python3-venv",
    "git",
    "curl",
    "python3-dev",
    "influxdb",
    "libjpeg-dev",
    "libfreetype6-dev",
    "libopenjp2-7",
    "kmod",
    "i2c-tools",
    "build-essential",
    "gcc",
    "g++",
    "python3-gpiozero",
    "liblgpio-dev",
    "python3-lgpio",
];
/// A command line naming only installer packages counts as the installer's when
/// it names one of these (so a user's own `apt-get install -y git` does not).
const INSTALLER_MARKERS: &[&str] = &["influxdb", "python3-gpiozero", "liblgpio-dev", "python3-lgpio", "python3-venv"];

#[derive(Debug, PartialEq, Eq)]
pub enum TxOwner {
    Other,
    Installer,
    /// dkms and kernel headers for the PiPower 5 driver.
    Pipower5,
}

pub fn tx_owner(cmdline: &str) -> TxOwner {
    let words: Vec<&str> = cmdline.split_whitespace().collect();
    let Some(i) = words.windows(2).position(|w| w[0].rsplit('/').next() == Some("apt-get") && w[1] == "install") else {
        return TxOwner::Other;
    };
    let mut pkgs = Vec::new();
    let mut skip = false;
    for w in &words[i + 2..] {
        if skip {
            skip = false;
        } else if *w == "-o" {
            skip = true;
        } else if !w.starts_with('-') {
            pkgs.push(*w);
        }
    }
    if pkgs.is_empty() {
        return TxOwner::Other;
    }
    if pkgs.iter().all(|p| *p == "dkms" || p.starts_with("linux-headers-")) {
        return TxOwner::Pipower5;
    }
    if pkgs.iter().all(|p| INSTALLER_APT.contains(p)) && pkgs.iter().any(|p| INSTALLER_MARKERS.contains(p)) {
        return TxOwner::Installer;
    }
    TxOwner::Other
}

/// Packages the installer's apt transactions newly installed. InfluxDB has its own section.
pub fn installer_packages(txs: &[AptTx], pipower5: bool) -> Vec<String> {
    let mut v: Vec<String> = txs
        .iter()
        .filter(|t| match tx_owner(&t.cmdline) {
            TxOwner::Installer => true,
            TxOwner::Pipower5 => pipower5,
            TxOwner::Other => false,
        })
        .flat_map(|t| t.installed.iter().map(|(n, _)| n.clone()))
        .filter(|n| n != "influxdb" && n != "influxdata-archive-keyring")
        .collect();
    v.sort();
    v.dedup();
    v
}

/// Section of `run`: apt packages added by the installer. Only packages nothing
/// else needs are purged: the installer's manual packages are marked automatic,
/// apt's own autoremove simulation picks what is unneeded, and only those that
/// the installer added are purged. The rest go back to manual.
/// Packages `apt-get autoremove --purge` would remove now (simulated).
fn autoremove_candidates(x: &Purge) -> Vec<String> {
    let sim = x.capture(&["apt-get", "-s", "autoremove", "--purge"]).unwrap_or_default();
    sim.lines()
        .filter_map(|l| l.strip_prefix("Purg ").or_else(|| l.strip_prefix("Remv ")))
        .filter_map(|l| l.split_whitespace().next())
        .map(String::from)
        .collect()
}

fn apt_packages(x: &mut Purge) {
    if x.test {
        return;
    }
    let mut text = x.read("/var/log/apt/history.log").unwrap_or_default();
    let mut rotated: Vec<String> = fs::read_dir(x.p("/var/log/apt"))
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("history.log.")).collect())
        .unwrap_or_default();
    rotated.sort();
    for f in rotated {
        let p = format!("/var/log/apt/{}", f);
        let more = if f.ends_with(".gz") { x.capture(&["zcat", &p]) } else { x.read(&p) };
        match more {
            Some(t) => text = t + "\n" + &text,
            None => x.warn(&format!("cannot read {}; packages installed then are not considered", p)),
        }
    }
    let wanted = installer_packages(&parse_apt_history(&text), x.o.pipower5);
    if wanted.is_empty() {
        x.say("  apt history shows no packages added by the installer.");
        return;
    }
    let mut installed = Vec::new();
    for p in &wanted {
        if x.capture(&["dpkg-query", "-W", "-f", "${db:Status-Abbrev}", p]).is_some_and(|s| s.starts_with("ii")) {
            installed.push(p.clone());
        }
    }
    if installed.is_empty() {
        return;
    }
    if !x.o.apt_packages {
        x.keep(&format!("apt packages the installer added: {} (--apt-packages purges those nothing else needs)", installed.join(" ")));
        return;
    }
    let auto: Vec<String> =
        x.capture(&["apt-mark", "showauto"]).map(|s| s.lines().map(|l| l.trim().to_string()).collect()).unwrap_or_default();
    // Automatic packages that apt would not autoremove are needed by something else.
    let orphans = autoremove_candidates(x);
    let (needed, installed): (Vec<String>, Vec<String>) =
        installed.into_iter().partition(|p| auto.contains(p) && !orphans.iter().any(|o| o == p));
    if !needed.is_empty() {
        x.keep(&format!("installer packages other packages need: {}", needed.join(" ")));
    }
    if installed.is_empty() {
        return;
    }
    x.found(&format!("apt packages the installer added: {}", installed.join(" ")));
    let manual: Vec<&String> = installed.iter().filter(|p| !auto.contains(p)).collect();
    if !x.o.apply {
        x.say("    removed only if no other package depends on or recommends them (checked with apt when applying)");
        return;
    }
    let mut mark = vec!["apt-mark", "auto"];
    mark.extend(manual.iter().map(|s| s.as_str()));
    if manual.is_empty() || x.capture(&mark).is_some() {
        let unneeded_owned = autoremove_candidates(x);
        let unneeded: Vec<&str> = unneeded_owned.iter().map(|s| s.as_str()).collect();
        let purge: Vec<&str> = installed.iter().map(|s| s.as_str()).filter(|p| unneeded.contains(p)).collect();
        let keep: Vec<&String> = manual.iter().copied().filter(|p| !purge.contains(&p.as_str())).collect();
        if !keep.is_empty() {
            let mut back = vec!["apt-mark", "manual"];
            back.extend(keep.iter().map(|s| s.as_str()));
            x.run(&back);
        }
        let still: Vec<&String> = installed.iter().filter(|p| !purge.contains(&p.as_str())).collect();
        if !still.is_empty() {
            x.keep(&format!("still needed by other packages: {}", still.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(" ")));
        }
        if !purge.is_empty() {
            let mut cmd = vec!["apt-get", "purge", "-y"];
            cmd.extend(purge.iter());
            if x.run(&cmd) {
                x.done(&format!("purged {}", purge.join(" ")));
            }
        }
        let other: Vec<&str> = unneeded.iter().copied().filter(|p| !installed.iter().any(|i| i == p)).collect();
        if !other.is_empty() {
            x.say(&format!("    apt would also autoremove (not touched): {}", other.join(" ")));
        }
    } else {
        x.warn("apt-mark failed; no packages removed");
    }
}

fn is_i2c_dev(line: &str) -> bool {
    line.trim() == "i2c-dev"
}

const TRIXIE_SOURCE: &str = "Types: deb\nURIs: http://deb.debian.org/debian/\nSuites: trixie trixie-updates\nComponents: main contrib non-free non-free-firmware\nSigned-By: /usr/share/keyrings/debian-archive-keyring.pgp\n";

pub fn run(o: &Options) -> Result<Report, String> {
    let test = o.root.is_some();
    let root = o.root.clone().unwrap_or_else(|| PathBuf::from("/"));
    // SAFETY: geteuid has no preconditions.
    if !test && unsafe { libc::geteuid() } != 0 {
        return Err("run as root (sudo casebmc pironman5 purge ...)".into());
    }
    let stamp = {
        let (t, d) = crate::oled::pages::local_time();
        format!("{}-{}", d.replace('-', ""), t.replace(':', ""))
    };
    let backup_dir = root.join(format!("var/backups/pironman5-purge-{}", stamp));
    let mut x = Purge { o, root, test, backup_dir, r: Report::default() };
    let mode = if o.apply { "apply" } else { "report only" };
    x.say(&format!(
        "casebmc pironman5 purge - mode: {}{}",
        mode,
        if test { format!(" (test root {})", x.root.display()) } else { String::new() }
    ));
    x.say(&format!(
        "options: pipower5={} influxdb={:?} hdmi-edid={} i2c-dev={} trixie-source={} lgpio-source={} autologin={} apt-packages={}",
        o.pipower5, o.influx, o.hdmi_edid, o.i2c_dev, o.trixie_source, o.lgpio_source, o.autologin, o.apt_packages
    ));

    // The user who ran the installer (for traces under the home directory).
    let user = o
        .user
        .clone()
        .or_else(|| if test { None } else { std::env::var("SUDO_USER").ok() })
        .or_else(|| x.group_members("pironman5").and_then(|m| m.into_iter().find(|u| u != "pironman5")));
    let home = user.as_deref().and_then(|u| x.home_of(u)).filter(|h| !h.is_empty());
    x.say(&format!(
        "installer user: {} {}",
        user.as_deref().unwrap_or("(unknown)"),
        home.as_deref().map(|h| format!("({})", h)).unwrap_or_default()
    ));
    if o.apply {
        fs::create_dir_all(&x.backup_dir).map_err(|e| format!("{}: {}", x.backup_dir.display(), e))?;
        x.r.backup_dir = Some(x.backup_dir.clone());
    }
    let variant = x.read("/opt/pironman5/.variant").map(|s| s.trim().to_string());
    let custom = x.read("/opt/pironman5/.custom_module").map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
    x.say(&format!(
        "variant: {}  extra modules: {}",
        variant.as_deref().unwrap_or("(none recorded)"),
        custom.as_deref().filter(|s| !s.is_empty()).unwrap_or("none")
    ));
    if o.apply {
        let cfg = x.p("/opt/pironman5/config.json");
        if cfg.exists() {
            // Kept for `casebmc pironman5 migrate --from <backup>`.
            let _ = x.backup(&cfg);
        }
        let p = x.p("/opt/pironman5/.variant");
        let _ = x.backup(&p);
    }

    // 1. Services
    x.section("1. Services");
    for unit in ["pironman5.service", "pipower5.service"] {
        let logical = format!("/etc/systemd/system/{}", unit);
        let present = x.p(&logical).exists();
        if unit == "pipower5.service" && !o.pipower5 {
            if present {
                x.keep(&format!("{} (old standalone PiPower 5; --pipower5 removes it)", unit));
            }
            continue;
        }
        if present {
            x.found(&format!("systemd unit: {}", logical));
            if !o.apply || x.has_cmd("systemctl") {
                x.run(&["systemctl", "stop", unit]);
                x.run(&["systemctl", "disable", unit]);
            }
            if o.apply {
                match fs::remove_file(x.p(&logical)) {
                    Ok(()) => x.done(&format!("removed {}", logical)),
                    Err(e) => x.warn(&format!("cannot remove {}: {}", logical, e)),
                }
            }
        }
    }
    if o.apply && x.has_cmd("systemctl") {
        x.run(&["systemctl", "daemon-reload"]);
        x.run(&["systemctl", "reset-failed"]);
    }
    if !test {
        let procs = crate::daemon::pironman5_processes();
        if !procs.is_empty() {
            x.found(&format!("running processes: {}", procs.iter().take(3).cloned().collect::<Vec<_>>().join("; ")));
            if o.apply {
                for p in &procs {
                    if let Some(pid) = p.split_whitespace().next().and_then(|s| s.parse::<i32>().ok()) {
                        // SAFETY: plain kill(2) on a pid we just listed.
                        unsafe { libc::kill(pid, libc::SIGTERM) };
                    }
                }
                x.done("sent SIGTERM to the pironman5 processes");
            }
        }
    }

    // 2. config.txt and overlay files
    x.section("2. dtoverlay lines in config.txt and overlay files");
    let mut names: Vec<&str> = OVERLAYS.to_vec();
    if o.pipower5 {
        names.push("sunfounder-pipower5");
    }
    for cfg in ["/boot/firmware/config.txt", "/boot/firmware/current/config.txt", "/boot/config.txt"] {
        let n = names.clone();
        x.edit_lines(cfg, move |l| is_overlay_line(l, &n), "dtoverlay lines");
    }
    if !o.pipower5 {
        for cfg in ["/boot/firmware/config.txt", "/boot/config.txt"] {
            if x.read(cfg).is_some_and(|t| t.lines().any(|l| is_overlay_line(l, &["sunfounder-pipower5"]))) {
                x.keep(&format!("dtoverlay=sunfounder-pipower5 ({})", cfg));
            }
        }
    }
    x.say("  note: the sunfounder-pironman5 overlays also enabled i2c1 and spi0. casebmc needs them too:");
    x.say("        run `casebmc bootcfg check` after this, and `casebmc bootcfg apply` if lines are missing.");
    let dirs = [
        "/boot/firmware/overlays",
        "/boot/firmware/current/overlays",
        "/boot/firmware/old/overlays",
        "/boot/overlays",
        "/lib/firmware",
        "/boot/dtb/overlays",
        "/usr/local/share/sunfounder/overlays",
    ];
    let mut seen: Vec<PathBuf> = Vec::new();
    for d in dirs {
        // /boot/overlays is often a link to /boot/firmware/overlays.
        let Ok(real) = fs::canonicalize(x.p(d)) else { continue };
        if seen.contains(&real) {
            continue;
        }
        seen.push(real);
        let Ok(rd) = fs::read_dir(x.p(d)) else { continue };
        let mut entries: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        entries.sort();
        for f in entries {
            let Some(stem) = f.strip_suffix(".dtbo") else { continue };
            if OVERLAYS.contains(&stem) || (o.pipower5 && stem == "sunfounder-pipower5") {
                let logical = format!("{}/{}", d, f);
                if d.starts_with("/boot") {
                    if let Some(k) = x.kernel_overlay(&f) {
                        x.restore_kernel_overlay(&logical, &k);
                        continue;
                    }
                }
                x.remove_path(&logical, "overlay");
            } else if stem == "sunfounder-pipower5" {
                x.keep(&format!("{}/{}", d, f));
            }
        }
    }
    let persist = x.p("/usr/local/share/sunfounder/overlays");
    let others = fs::read_dir(&persist)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".dtbo"))
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    let stem = n.trim_end_matches(".dtbo");
                    !(OVERLAYS.contains(&stem) || (o.pipower5 && stem == "sunfounder-pipower5"))
                })
                .count()
        })
        .unwrap_or(0);
    if others > 0 {
        x.keep("/etc/kernel/postinst.d/sunfounder-dtbos (other overlays remain: another SunFounder product, or the kept pipower5)");
    } else {
        x.remove_path("/etc/kernel/postinst.d/sunfounder-dtbos", "kernel update hook");
        if persist.is_dir() {
            if o.apply {
                if fs::remove_dir(&persist).is_ok() {
                    let _ = fs::remove_dir(x.p("/usr/local/share/sunfounder"));
                }
            } else {
                x.found("removed when empty: /usr/local/share/sunfounder/overlays");
            }
        }
    }

    // 3. Files and commands
    x.section("3. Files and commands");
    x.remove_path("/opt/pironman5", "working directory (venv, settings, state)");
    x.remove_path("/var/log/pironman5", "logs");
    let cmd = x.p("/usr/local/bin/pironman5");
    if Purge::exists(&cmd) {
        let ours = fs::read_link(&cmd).is_ok_and(|t| t.starts_with("/opt/pironman5/"));
        if ours {
            x.remove_path("/usr/local/bin/pironman5", "command link");
        } else {
            x.warn("/usr/local/bin/pironman5 does not point into /opt/pironman5 (1.2.x or older?); check and remove it by hand");
        }
    }
    x.remove_path("/etc/bash_completion.d/pironman5", "bash completion");
    x.remove_path("/tmp/installer-tools", "installer framework (sourced as root)");
    x.remove_path("/tmp/install.log", "installer log");
    x.remove_path("/tmp/cmd_output.log", "installer log");
    if let Some(h) = &home {
        let clone = x.p(&format!("{}/pironman5", h));
        if x.is_ours_git(&clone, "pironman5") {
            x.remove_path(&format!("{}/pironman5", h), "source cloned by the installer");
        } else if clone.exists() {
            x.warn(&format!("{}/pironman5 does not look like a clone of sunfounder/pironman5; kept", h));
        }
        if x.read(&format!("{}/installer.sh", h)).is_some_and(|t| t.contains("installer")) {
            x.found(&format!("downloaded installer: {}/installer.sh (check and remove by hand)", h));
        }
        x.root_owned_cache(h);
    }

    // 4. Users, groups, sudoers
    x.section("4. Users, groups and sudoers");
    if let Some(s) = x.read("/etc/sudoers.d/pironman5") {
        if s.lines().any(|l| l.starts_with("pironman5 ALL=")) {
            x.remove_path("/etc/sudoers.d/pironman5", "sudoers (NOPASSWD including systemctl)");
        } else {
            x.warn("/etc/sudoers.d/pironman5 has unexpected content; check and remove it by hand");
        }
    }
    if x.has_account("/etc/passwd", "pironman5") {
        x.found("system user pironman5");
        if o.apply {
            x.run(&["userdel", "pironman5"]);
            if !test {
                x.done("userdel pironman5");
            }
        }
    }
    if x.has_account("/etc/group", "pironman5") {
        let members = x.group_members("pironman5").unwrap_or_default().join(",");
        x.found(&format!("group pironman5 (members: {})", members));
        if o.apply {
            x.run(&["groupdel", "pironman5"]);
            if !test {
                x.done("groupdel pironman5");
            }
        }
    }
    x.say("  note: gpio, spi, i2c, input and video groups are shared with the OS and other software; kept (the influxdb account goes with --influxdb purge).");

    // 5. i2c-dev autoload
    x.section("5. Kernel module autoload (i2c-dev)");
    let mut mc = "/etc/modules-load.d/modules.conf".to_string();
    if fs::symlink_metadata(x.p(&mc)).is_ok_and(|m| m.file_type().is_symlink()) {
        mc = "/etc/modules".into();
    }
    if let Some(t) = x.read(&mc) {
        let n = t.lines().filter(|l| is_i2c_dev(l)).count();
        if o.i2c_dev && n > 0 {
            x.edit_lines(&mc, is_i2c_dev, "i2c-dev lines (all)");
        } else if n > 1 {
            x.found(&format!("i2c-dev listed {} times (added by every install): {}", n, mc));
            if o.apply {
                let mut seen = false;
                let mut out = String::new();
                for l in t.lines() {
                    if is_i2c_dev(l) {
                        if seen {
                            continue;
                        }
                        seen = true;
                    }
                    out.push_str(l);
                    out.push('\n');
                }
                let f = x.p(&mc);
                match x.backup(&f).and_then(|_| crate::util::atomic_write(&f, out.as_bytes(), 0o644)) {
                    Ok(()) => x.done("i2c-dev reduced to one line"),
                    Err(e) => x.warn(&format!("could not rewrite {}: {}", mc, e)),
                }
            }
        } else if n == 1 {
            x.keep("one i2c-dev line (raspi-config may have added it; --i2c-dev removes it; casebmc needs i2c-dev)");
        }
    }

    // 6. Pro Max display
    x.section("6. Pro Max autostart, autologin and HDMI EDID");
    if let Some(h) = &home {
        x.remove_path(&format!("{}/.config/autostart/pironman5-dashboard.desktop", h), "dashboard autostart");
        x.edit_lines(&format!("{}/.config/labwc/autostart", h), |l| l.contains("pironman5"), "labwc autostart line");
    }
    x.remove_path("/root/.config/autostart/pironman5-dashboard.desktop", "dashboard autostart (root)");
    for f in ["/etc/gdm3/custom.conf", "/etc/lightdm/lightdm.conf"] {
        let bak = x.p(&format!("{}.bak", f));
        if !bak.is_file() {
            continue;
        }
        if o.autologin {
            x.found(&format!("autologin change ({}; original in {}.bak)", f, f));
            if o.apply {
                let cur = x.p(f);
                let r = x.backup(&cur).and_then(|_| fs::copy(&bak, &cur).map(|_| ()));
                match r {
                    Ok(()) => x.done(&format!("{} restored from .bak", f)),
                    Err(e) => x.warn(&format!("cannot restore {}: {}", f, e)),
                }
            }
        } else {
            x.keep(&format!("{}.bak exists (the installer may have enabled autologin; --autologin restores it)", f));
        }
    }
    let edid_bin = x.p("/usr/local/bin/hdmi-edid");
    if edid_bin.is_file() || x.p("/etc/systemd/system/hdmi-edid-boot.service").is_file() {
        if o.hdmi_edid {
            x.found("pi-hdmi-edid (cmdline.txt, config.txt, initramfs, services)");
            if o.apply {
                for c in ["/boot/firmware/current/cmdline.txt", "/boot/firmware/cmdline.txt", "/boot/cmdline.txt"] {
                    let p = x.p(c);
                    let _ = x.backup(&p);
                }
            }
            if edid_bin.is_file() {
                let b = edid_bin.display().to_string();
                x.run(&[b.as_str(), "uninstall"]);
            }
            x.say("    `hdmi-edid uninstall` may leave (check afterwards): /usr/local/bin/hdmi-edid*, /etc/initramfs-tools/hooks/edid,");
            x.say("    /etc/systemd/system/hdmi-edid-boot.service, /lib/firmware/edid-hdmi-audio.bin, vc4.force_hotplug=1 and");
            x.say("    drm.edid_firmware=... in cmdline.txt, hdmi_force_hotplug=1 in config.txt, ~/.config/systemd/user/hdmi-edid-user.service;");
            x.say("    then run update-initramfs -u.");
        } else {
            x.keep("pi-hdmi-edid (for the Pro Max screen; --hdmi-edid removes it)");
        }
    }

    // 7. PiPower 5 / UPS driver
    x.section("7. PiPower 5 / UPS driver");
    let usr_src_has = fs::read_dir(x.p("/usr/src"))
        .map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().starts_with("pipower5-")))
        .unwrap_or(false);
    let pp = x.p("/sys/module/pipower5").is_dir()
        || usr_src_has
        || x.p("/etc/udev/rules.d/99-pipower5.rules").is_file()
        || x.p("/opt/pipower5").is_dir();
    if !pp {
        x.say("  not found");
    } else if !o.pipower5 {
        x.keep("PiPower 5 driver set (it shuts down on low battery by itself; casebmc can use it or replace it. --pipower5 removes it)");
    } else {
        x.found("PiPower 5 driver set");
        x.run(&["modprobe", "-r", "pipower5"]);
        x.run(&["modprobe", "-r", "pipower5_driver"]);
        if x.has_cmd("dkms") {
            x.run(&["dkms", "remove", "-m", "pipower5", "--all"]);
            x.run(&["dkms", "remove", "-m", "pipower5_driver", "--all"]);
        }
        if let Ok(rd) = fs::read_dir(x.p("/usr/src")) {
            let mut v: Vec<String> =
                rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("pipower5-")).collect();
            v.sort();
            for n in v {
                x.remove_path(&format!("/usr/src/{}", n), "DKMS source");
            }
        }
        if let Ok(rd) = fs::read_dir(x.p("/lib/modules")) {
            let kernels: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
            for k in kernels {
                for sub in ["extra", "updates", "updates/dkms", "kernel/drivers/misc"] {
                    let dir = format!("/lib/modules/{}/{}", k, sub);
                    let Ok(rd) = fs::read_dir(x.p(&dir)) else { continue };
                    let files: Vec<String> = rd
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .filter(|n| n.starts_with("pipower5.ko") || n.starts_with("pipower5_driver.ko"))
                        .collect();
                    for f in files {
                        x.remove_path(&format!("{}/{}", dir, f), "module");
                    }
                }
            }
        }
        if let Ok(rd) = fs::read_dir(x.p("/etc/modules-load.d")) {
            let files: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("pipower5") && n.ends_with(".conf"))
                .collect();
            for f in files {
                x.remove_path(&format!("/etc/modules-load.d/{}", f), "module autoload");
            }
        }
        x.remove_path("/etc/modprobe.d/pipower5.conf", "module options (battery capacity)");
        x.remove_path("/etc/pipower5", "buzzer sequences");
        x.remove_path("/etc/udev/rules.d/99-pipower5.rules", "udev rule (e-mail)");
        x.remove_path("/opt/pipower5", "old standalone PiPower 5");
        x.remove_path("/var/log/pipower5", "old standalone PiPower 5 logs");
        x.remove_path("/usr/local/bin/pipower5", "command link");
        x.remove_path("/root/.config/pipower5", "CLI settings (SMTP password in plain text)");
        if let Some(h) = &home {
            x.remove_path(&format!("{}/.config/pipower5", h), "CLI settings (SMTP password in plain text)");
            let clone = x.p(&format!("{}/pipower5", h));
            if x.is_ours_git(&clone, "pipower5") {
                x.remove_path(&format!("{}/pipower5", h), "source cloned by the installer");
            }
        }
        if x.has_account("/etc/group", "pipower5") {
            x.found("group pipower5");
            if o.apply {
                x.run(&["groupdel", "pipower5"]);
            }
        }
        if o.apply {
            if x.has_cmd("depmod") {
                x.run(&["depmod", "-a"]);
            }
            if x.has_cmd("udevadm") {
                x.run(&["udevadm", "control", "--reload-rules"]);
            }
        }
    }

    // 8. InfluxDB
    x.section("8. InfluxDB");
    let is_ours_db = |n: &str| {
        n == "pipower5" || n == "pironman5" || (n.starts_with("pironman5-") && n[10..].chars().all(|c| c.is_ascii_lowercase() || c == '-'))
    };
    let all_dbs: Vec<String> = if x.has_cmd("influx") {
        x.capture(&["influx", "-execute", "SHOW DATABASES", "-format", "csv"])
            .map(|t| t.lines().skip(1).filter_map(|l| l.split(',').nth(1)).map(String::from).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let ours: Vec<String> = all_dbs.iter().filter(|d| is_ours_db(d)).cloned().collect();
    match o.influx {
        Influx::Keep => {
            if x.has_cmd("influx") {
                x.keep(&format!(
                    "InfluxDB and databases: {} (--influxdb drop-db / purge)",
                    if ours.is_empty() { "(none from pironman5)".into() } else { ours.join(", ") }
                ));
            }
            if test {
                x.keep("InfluxDB (not inspected in test mode)");
            }
        }
        Influx::DropDb | Influx::Purge => {
            for db in &ours {
                x.found(&format!("database {}", db));
                let q = format!("DROP DATABASE \"{}\"", db);
                x.run(&["influx", "-execute", &q]);
            }
            let others: Vec<String> = all_dbs.iter().filter(|d| !is_ours_db(d) && d.as_str() != "_internal").cloned().collect();
            if o.influx == Influx::Purge {
                if !others.is_empty() {
                    x.warn(&format!("InfluxDB holds other databases ({}); InfluxDB itself is kept", others.join(" ")));
                } else {
                    let installed = x.capture(&["dpkg", "-s", "influxdb"]).is_some_and(|s| s.contains("Status: install ok installed"));
                    if installed {
                        // influxd runs as the influxdb user; stop it first so the account can go too.
                        x.run(&["systemctl", "disable", "--now", "influxdb.service"]);
                        x.found("package influxdb (apt purge)");
                        x.run(&["apt-get", "purge", "-y", "influxdb"]);
                    }
                    if x.capture(&["dpkg", "-s", "influxdata-archive-keyring"]).is_some_and(|s| s.contains("Status: install ok installed"))
                    {
                        x.found("package influxdata-archive-keyring (apt purge)");
                        x.run(&["apt-get", "purge", "-y", "influxdata-archive-keyring"]);
                    }
                    // The package leaves its system account behind.
                    if x.has_account("/etc/passwd", "influxdb") {
                        x.found("system user influxdb");
                        x.run(&["userdel", "influxdb"]);
                    }
                    if x.has_account("/etc/group", "influxdb") {
                        x.found("group influxdb");
                        x.run(&["groupdel", "influxdb"]);
                    }
                    x.remove_path("/var/lib/influxdb", "InfluxDB data");
                    x.remove_path("/etc/influxdb", "InfluxDB settings (including .pironman5.bak)");
                    if x.read("/etc/apt/sources.list.d/influxdata.list").is_some_and(|t| t.contains("repos.influxdata.com")) {
                        x.remove_path("/etc/apt/sources.list.d/influxdata.list", "InfluxData apt source");
                    }
                    x.remove_path("/etc/apt/keyrings/influxdata-archive.gpg", "InfluxData key");
                    x.remove_path(
                        "/etc/apt/sources.list.d/influxdata.list.ucf-dist",
                        "InfluxData apt source template (left by the keyring package)",
                    );
                    if x.p("/etc/apt/sources.list.d/influxdata.sources").is_file() {
                        x.keep("/etc/apt/sources.list.d/influxdata.sources (from influxdata-archive-keyring; apt purge it if unused)");
                    }
                }
            }
        }
    }

    // 9. apt sources and source builds
    x.section("9. apt sources and source builds");
    if let Some(t) = x.read("/etc/apt/sources.list.d/debian-trixie.sources") {
        let codename = x
            .read("/etc/os-release")
            .and_then(|s| s.lines().find_map(|l| l.strip_prefix("VERSION_CODENAME=").map(|v| v.trim_matches('"').to_string())))
            .unwrap_or_else(|| "?".into());
        if t == TRIXIE_SOURCE {
            if codename != "trixie" {
                x.warn(&format!("the OS is {} but a Debian trixie apt source is configured (added by the installer)", codename));
            }
            if o.trixie_source {
                x.remove_path("/etc/apt/sources.list.d/debian-trixie.sources", "trixie apt source");
                if o.apply && x.has_cmd("apt-get") {
                    x.run(&["apt-get", "update"]);
                }
                x.say("    packages installed from trixie stay; review with: apt list --installed 2>/dev/null | grep -i trixie");
            } else {
                x.keep("debian-trixie.sources (--trixie-source removes it)");
            }
        } else {
            x.keep("debian-trixie.sources (content differs from what the installer writes; not touched)");
        }
    }
    let lgpio: Vec<String> = fs::read_dir(x.p("/usr/local/lib"))
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with("liblgpio")).collect())
        .unwrap_or_default();
    if !lgpio.is_empty() {
        if o.lgpio_source {
            for f in lgpio {
                x.remove_path(&format!("/usr/local/lib/{}", f), "lgpio (built from source)");
            }
            x.remove_path("/usr/local/include/lgpio.h", "lgpio (built from source)");
            if o.apply && x.has_cmd("ldconfig") {
                x.run(&["ldconfig"]);
            }
        } else {
            x.keep("/usr/local/lib/liblgpio* (built from source by the installer; --lgpio-source if nothing else uses it)");
        }
    }
    apt_packages(&mut x);

    // 10. Display only
    x.section("10. Other possible leftovers (report only)");
    x.keep("journald messages of pironman5.service: journald ages them out; `journalctl --vacuum-time=...` would remove every unit's logs, so they are left");
    if x.has_cmd("pip3") {
        for pkg in ["pironman5", "pm_auto", "pm-dashboard", "pm_dashboard", "sf_rpi_status", "pipower5"] {
            if x.capture(&["pip3", "show", pkg]).is_some() {
                x.warn(&format!("system Python has {} (1.2.x or older); pip3 uninstall {} --break-system-packages", pkg, pkg));
            }
        }
    }
    if x.p("/etc/udev/rules.d/99-com.rules").is_file() {
        x.keep("/etc/udev/rules.d/99-com.rules (maybe added for Umbrel; remove it if identical to /lib/udev/rules.d/99-com.rules)");
    }
    if x.has_cmd("docker") {
        if let Some(out) = x.capture(&["docker", "ps", "-a", "--format", "{{.Image}} {{.Names}}"]) {
            let names: Vec<&str> =
                out.lines().filter(|l| l.contains("sunfounder/pironman5")).filter_map(|l| l.split_whitespace().nth(1)).collect();
            if !names.is_empty() {
                x.warn(&format!("containers of the Docker edition: {}", names.join(" ")));
            }
        }
    }

    x.say("");
    if o.apply {
        let b = x.logical(&x.backup_dir.clone());
        x.say(&format!("done: {} changes, {} to check. Backups: {}", x.r.changed, x.r.warned, b));
        x.say("Overlay changes take effect after a reboot. Afterwards run this again without --apply to confirm nothing is left.");
    } else {
        x.say(&format!("report only: {} found, {} to check. Run again with --apply to remove them.", x.r.found, x.r.warned));
    }
    Ok(x.r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, p: &str, s: &str) {
        let f = root.join(p.trim_start_matches('/'));
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, s).unwrap();
    }

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        write(
            r,
            "/boot/firmware/config.txt",
            "dtparam=audio=on\ndtoverlay=sunfounder-pironman5\n[all]\ndtoverlay=sunfounder-pipower5\ndtoverlay=gpio-ir,gpio_pin=13\n",
        );
        write(r, "/boot/firmware/overlays/sunfounder-pironman5.dtbo", "x");
        write(r, "/boot/firmware/overlays/sunfounder-pipower5.dtbo", "x");
        write(r, "/boot/firmware/overlays/other.dtbo", "x");
        write(r, "/usr/local/share/sunfounder/overlays/sunfounder-pironman5.dtbo", "x");
        write(r, "/etc/kernel/postinst.d/sunfounder-dtbos", "#!/bin/sh\n");
        write(r, "/etc/systemd/system/pironman5.service", "[Unit]\n");
        write(r, "/opt/pironman5/config.json", "{\"system\":{}}");
        write(r, "/opt/pironman5/.variant", "max\n");
        write(r, "/var/log/pironman5/pironman5.log", "log");
        write(r, "/etc/sudoers.d/pironman5", "pironman5 ALL=(ALL) NOPASSWD: /usr/bin/systemctl\n");
        write(
            r,
            "/etc/passwd",
            "root:x:0:0::/root:/bin/bash\npi:x:1000:1000::/home/pi:/bin/bash\npironman5:x:990:990::/:/usr/sbin/nologin\n",
        );
        write(r, "/etc/group", "pironman5:x:990:pi,pironman5\n");
        write(r, "/etc/modules-load.d/modules.conf", "i2c-dev\nfoo\ni2c-dev\n i2c-dev \n");
        write(r, "/home/pi/pironman5/.git/config", "[remote \"origin\"]\n\turl = https://github.com/sunfounder/pironman5.git\n");
        write(r, "/home/pi/.config/labwc/autostart", "wf-panel-pi &\npironman5 launch-browser &\n");
        write(r, "/etc/apt/sources.list.d/debian-trixie.sources", TRIXIE_SOURCE);
        write(r, "/etc/os-release", "VERSION_CODENAME=bookworm\n");
        d
    }

    #[test]
    fn report_changes_nothing() {
        let d = tree();
        let o = Options { root: Some(d.path().into()), ..Default::default() };
        let r = run(&o).unwrap();
        assert!(r.found >= 8, "{}", r.text);
        assert!(d.path().join("opt/pironman5").exists());
        assert!(r.text.contains("installer user: pi"));
        assert!(r.text.contains("the OS is bookworm"));
    }

    #[test]
    fn apply_removes_and_backs_up() {
        let d = tree();
        let r0 = d.path();
        let o = Options { apply: true, root: Some(r0.into()), ..Default::default() };
        let rep = run(&o).unwrap();
        let cfg = fs::read_to_string(r0.join("boot/firmware/config.txt")).unwrap();
        assert!(!cfg.contains("sunfounder-pironman5"), "{}", cfg);
        assert!(cfg.contains("sunfounder-pipower5"), "pipower5 kept by default");
        assert!(cfg.contains("gpio-ir"));
        assert!(!r0.join("boot/firmware/overlays/sunfounder-pironman5.dtbo").exists());
        assert!(r0.join("boot/firmware/overlays/sunfounder-pipower5.dtbo").exists());
        assert!(r0.join("boot/firmware/overlays/other.dtbo").exists());
        assert!(!r0.join("opt/pironman5").exists());
        assert!(!r0.join("etc/sudoers.d/pironman5").exists());
        assert!(!r0.join("etc/kernel/postinst.d/sunfounder-dtbos").exists());
        assert!(!r0.join("home/pi/pironman5").exists());
        assert_eq!(fs::read_to_string(r0.join("etc/modules-load.d/modules.conf")).unwrap(), "i2c-dev\nfoo\n");
        assert_eq!(fs::read_to_string(r0.join("home/pi/.config/labwc/autostart")).unwrap(), "wf-panel-pi &\n");
        assert!(r0.join("etc/apt/sources.list.d/debian-trixie.sources").exists(), "kept without --trixie-source");
        let b = rep.backup_dir.unwrap();
        assert!(b.join("boot/firmware/config.txt").is_file());
        assert!(b.join("opt/pironman5/config.json").is_file());
        // A second report finds nothing removable left in these areas.
        let again = run(&Options { root: Some(r0.into()), ..Default::default() }).unwrap();
        assert!(!again.text.contains("[found] overlay"), "{}", again.text);
    }

    #[test]
    fn kernel_shipped_overlay_is_restored_not_removed() {
        let d = tree();
        let r0 = d.path();
        write(r0, "/usr/lib/modules/6.18.65+rpt-rpi-2712/dtb/overlays/sunfounder-pironman5.dtbo", "kernel");
        write(r0, "/usr/lib/modules/6.18.65+rpt-rpi-v8/dtb/overlays/sunfounder-pironman5.dtbo", "v8");
        write(
            r0,
            "/proc/sys/kernel/osrelease",
            "6.18.65+rpt-rpi-2712
",
        );
        std::os::unix::fs::symlink("firmware/overlays", r0.join("boot/overlays")).unwrap();
        let rep = run(&Options { apply: true, root: Some(r0.into()), ..Default::default() }).unwrap();
        let boot = r0.join("boot/firmware/overlays/sunfounder-pironman5.dtbo");
        assert_eq!(fs::read_to_string(&boot).unwrap(), "kernel", "{}", rep.text);
        assert_eq!(fs::read_to_string(rep.backup_dir.unwrap().join("boot/firmware/overlays/sunfounder-pironman5.dtbo")).unwrap(), "x");
        assert!(!r0.join("usr/local/share/sunfounder/overlays/sunfounder-pironman5.dtbo").exists());
        let again = run(&Options { root: Some(r0.into()), ..Default::default() }).unwrap();
        assert!(again.text.contains("shipped with the kernel package"), "{}", again.text);
        assert_eq!(again.text.matches("shipped with the kernel package").count(), 1, "/boot/overlays is the same directory");
        assert!(!again.text.contains("[found] overlay"), "{}", again.text);
    }

    const HISTORY: &str = "
Start-Date: 2026-12-05  14:47:30
Commandline: apt install -y git rsync dosfstools parted
Requested-By: pi (1000)
Install: git:arm64 (1:2.47.3-0+deb13u1), liberror-perl:arm64 (0.17030-1, automatic)
End-Date: 2026-12-05  14:47:33

Start-Date: 2026-12-05  15:03:04
Commandline: apt-get install -y python3-pip python3-venv git curl
Install: python3-pip:arm64 (25.1.1+dfsg-1+rpt1), python3-wheel:arm64 (0.46.1-2, automatic)
End-Date: 2026-12-05  15:03:10

Start-Date: 2026-12-05  15:03:21
Commandline: apt-get install -y -o Dpkg::Options::=--force-confdef -o Dpkg::Options::=--force-confold influxdb
Install: influxdata-archive-keyring:arm64 (2026.01.09, automatic), influxdb:arm64 (1.13.2-1)
End-Date: 2026-12-05  15:03:25

Start-Date: 2026-12-05  15:03:34
Commandline: apt-get install -y build-essential g++ gcc i2c-tools influxdb kmod libfreetype6-dev libjpeg-dev libopenjp2-7 python3-dev python3-gpiozero
Install: i2c-tools:arm64 (4.4-2), libi2c0:arm64 (4.4-2, automatic), libjpeg-dev:arm64 (1:2.1.5-4)
End-Date: 2026-12-05  15:03:36

Start-Date: 2026-12-05  15:04:00
Commandline: apt-get install -y dkms
Install: dkms:arm64 (3.2.0-1)
End-Date: 2026-12-05  15:04:10

Start-Date: 2026-12-05  17:52:20
Commandline: apt-get install -y rustup
Install: rustup:arm64 (1.27.1-3+b1)
End-Date: 2026-12-05  17:52:25
";

    #[test]
    fn apt_history() {
        let txs = parse_apt_history(HISTORY);
        assert_eq!(txs.len(), 6);
        assert_eq!(txs[0].installed, vec![("git".to_string(), false), ("liberror-perl".to_string(), true)]);
        assert_eq!(tx_owner(&txs[0].cmdline), TxOwner::Other);
        assert_eq!(tx_owner(&txs[1].cmdline), TxOwner::Installer);
        assert_eq!(tx_owner(&txs[2].cmdline), TxOwner::Installer);
        assert_eq!(tx_owner(&txs[3].cmdline), TxOwner::Installer);
        assert_eq!(tx_owner(&txs[4].cmdline), TxOwner::Pipower5);
        assert_eq!(tx_owner(&txs[5].cmdline), TxOwner::Other);
        assert_eq!(tx_owner("apt-get install -y git curl"), TxOwner::Other);
        assert_eq!(installer_packages(&txs, false), ["i2c-tools", "libi2c0", "libjpeg-dev", "python3-pip", "python3-wheel"]);
        assert!(installer_packages(&txs, true).contains(&"dkms".to_string()));
    }

    #[test]
    fn overlay_lines() {
        assert!(is_overlay_line("dtoverlay=sunfounder-pironman5", OVERLAYS));
        assert!(is_overlay_line("  dtoverlay=sunfounder-pironman5nas,foo=1", OVERLAYS));
        assert!(!is_overlay_line("dtoverlay=sunfounder-pironman5x", OVERLAYS));
        assert!(!is_overlay_line("#dtoverlay=sunfounder-pironman5", OVERLAYS));
    }
}
