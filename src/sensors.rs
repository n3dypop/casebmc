//! System readings from procfs and sysfs only: no child processes, no
//! locale-dependent parsing, and nothing that wakes a sleeping disk.

use crate::util::{read_i64, read_trim};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Snapshot {
    pub time: f64,
    pub cpu_count: usize,
    pub cpu_percent: f64,
    pub cpu_per_core: Vec<f64>,
    pub cpu_freq_mhz: Option<f64>,
    pub cpu_freq_min_mhz: Option<f64>,
    pub cpu_freq_max_mhz: Option<f64>,
    pub cpu_temperature: Option<f64>,
    pub nvme_temperature: Option<f64>,
    pub memory_total: u64,
    pub memory_available: u64,
    pub memory_used: u64,
    pub memory_percent: f64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub swap_percent: f64,
    pub load: [f64; 3],
    pub processes: u32,
    pub uptime: f64,
    pub boot_time: f64,
    /// `cpu_some_avg10` etc. (percent), when the kernel has PSI.
    pub pressure: BTreeMap<String, f64>,
    pub throttle: Option<Throttle>,
    pub net: Vec<NetIf>,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    pub disks: Vec<Disk>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub struct Throttle {
    pub raw: u32,
    pub undervoltage: bool,
    pub freq_capped: bool,
    pub throttled: bool,
    pub soft_temp_limit: bool,
    pub undervoltage_occurred: bool,
    pub freq_capped_occurred: bool,
    pub throttled_occurred: bool,
    pub soft_temp_limit_occurred: bool,
}

impl Throttle {
    pub fn from_raw(raw: u32) -> Throttle {
        let b = |n: u32| raw & (1 << n) != 0;
        Throttle {
            raw,
            undervoltage: b(0),
            freq_capped: b(1),
            throttled: b(2),
            soft_temp_limit: b(3),
            undervoltage_occurred: b(16),
            freq_capped_occurred: b(17),
            throttled_occurred: b(18),
            soft_temp_limit_occurred: b(19),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NetIf {
    pub name: String,
    /// `wired`, `wireless` or `other`.
    pub kind: &'static str,
    pub up: bool,
    pub mac: Option<String>,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub rx_bps: f64,
    pub tx_bps: f64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Disk {
    pub name: String,
    /// `nvme`, `sd` (SD card), `usb`, `hd` (SATA etc.), `raid`.
    pub kind: &'static str,
    pub size: u64,
    pub mounted: bool,
    pub mountpoints: Vec<String>,
    /// Filesystem totals over the mounted partitions.
    pub fs_total: u64,
    pub fs_used: u64,
    pub fs_avail: u64,
    pub percent: f64,
    pub temperature: Option<f64>,
}

// ---------------------------------------------------------------------------
// Pure parsers (unit tested)

pub fn parse_cpu_stat(text: &str) -> Vec<(u64, u64)> {
    // (busy, total) for "cpu" then each "cpuN".
    text.lines()
        .filter(|l| l.starts_with("cpu"))
        .map(|l| {
            let v: Vec<u64> = l.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
            let total: u64 = v.iter().take(8).sum();
            let idle = v.get(3).copied().unwrap_or(0) + v.get(4).copied().unwrap_or(0);
            (total.saturating_sub(idle), total)
        })
        .collect()
}

pub fn percent_between(prev: (u64, u64), cur: (u64, u64)) -> f64 {
    let busy = cur.0.saturating_sub(prev.0) as f64;
    let total = cur.1.saturating_sub(prev.1) as f64;
    if total <= 0.0 {
        0.0
    } else {
        (busy / total * 100.0).clamp(0.0, 100.0)
    }
}

/// The lines of /proc/meminfo casebmc uses, in bytes.
#[derive(Debug, Default, PartialEq)]
pub struct Meminfo {
    pub total: u64,
    pub available: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

pub fn parse_meminfo(text: &str) -> Meminfo {
    let mut m = Meminfo::default();
    for l in text.lines() {
        let Some((k, rest)) = l.split_once(':') else { continue };
        let slot = match k {
            "MemTotal" => &mut m.total,
            "MemAvailable" => &mut m.available,
            "SwapTotal" => &mut m.swap_total,
            "SwapFree" => &mut m.swap_free,
            _ => continue,
        };
        *slot = rest.split_whitespace().next().and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024;
    }
    m
}

pub fn parse_psi(kind: &str, text: &str, out: &mut BTreeMap<String, f64>) {
    for line in text.lines() {
        let mut it = line.split_whitespace();
        let Some(scope) = it.next() else { continue };
        if kind == "cpu" && scope == "full" {
            continue;
        }
        for kv in it {
            if let Some((k, v)) = kv.split_once('=') {
                if k.starts_with("avg") {
                    if let Ok(v) = v.parse() {
                        out.insert(format!("{}_{}_{}", kind, scope, k), v);
                    }
                }
            }
        }
    }
}

/// `maj:min` -> mount points, and source device -> mount points.
pub fn parse_mountinfo(text: &str) -> (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) {
    let mut by_dev: HashMap<String, Vec<String>> = HashMap::new();
    let mut by_src: HashMap<String, Vec<String>> = HashMap::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        let Some(sep) = f.iter().position(|x| *x == "-") else { continue };
        if f.len() < 5 || f.len() < sep + 3 {
            continue;
        }
        let mp = unescape_mount(f[4]);
        by_dev.entry(f[2].to_string()).or_default().push(mp.clone());
        let src = f[sep + 2];
        if let Some(name) = src.strip_prefix("/dev/") {
            by_src.entry(name.to_string()).or_default().push(mp);
        }
    }
    (by_dev, by_src)
}

fn unescape_mount(s: &str) -> String {
    // mountinfo escapes space, tab, newline and backslash as \ooo.
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c)) {
            let v = (b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0');
            out.push(v);
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn disk_kind(name: &str, sys_path: &str) -> Option<&'static str> {
    if name.starts_with("nvme") {
        Some("nvme")
    } else if name.starts_with("mmcblk") {
        Some("sd")
    } else if name.starts_with("md") {
        Some("raid")
    } else if name.starts_with("sd") || name.starts_with("hd") || name.starts_with("vd") {
        Some(if sys_path.contains("/usb") { "usb" } else { "hd" })
    } else {
        None
    }
}

pub fn skip_block(name: &str) -> bool {
    ["loop", "ram", "zram", "dm-", "sr", "fd", "mtdblock", "nbd"].iter().any(|p| name.starts_with(p))
        || (name.starts_with("mmcblk") && (name.contains("boot") || name.contains("rpmb")))
}

/// Physical interfaces only, unless listed in `include`.
pub fn is_shown_interface(name: &str, has_device: bool, include: &[String], exclude: &[String]) -> bool {
    if name == "lo" || exclude.iter().any(|e| e == name) {
        return false;
    }
    if include.iter().any(|i| i == name) {
        return true;
    }
    const VIRTUAL: [&str; 10] = ["docker", "br-", "veth", "virbr", "tun", "tap", "wg", "zt", "tailscale", "cni"];
    has_device && !VIRTUAL.iter().any(|p| name.starts_with(p))
}

pub fn rate(prev: u64, cur: u64, dt: f64) -> f64 {
    if dt <= 0.0 || cur < prev {
        0.0 // counter reset or wrapped: skip one sample
    } else {
        (cur - prev) as f64 / dt
    }
}

// ---------------------------------------------------------------------------
// Readers

pub fn cpu_temperature() -> Option<f64> {
    let mut fallback = None;
    for i in 0..16 {
        let base = format!("/sys/class/thermal/thermal_zone{}", i);
        let Ok(ty) = read_trim(format!("{}/type", base)) else {
            if i > 0 {
                break;
            }
            continue;
        };
        let t = read_i64(format!("{}/temp", base)).map(|m| m as f64 / 1000.0);
        if ty == "cpu-thermal" || ty.contains("cpu") {
            return t;
        }
        if i == 0 {
            fallback = t;
        }
    }
    fallback
}

/// Remembers paths found by scanning sysfs directories, and scans again
/// after a minute (devices and modules come and go rarely).
struct PathCache<T> {
    value: std::sync::Mutex<Option<(Instant, T)>>,
}

impl<T: Clone> PathCache<T> {
    const fn new() -> Self {
        PathCache { value: std::sync::Mutex::new(None) }
    }

    fn get(&self, scan: impl FnOnce() -> T) -> T {
        let mut g = self.value.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((at, v)) if at.elapsed() < std::time::Duration::from_secs(60) => v.clone(),
            _ => {
                let v = scan();
                *g = Some((Instant::now(), v.clone()));
                v
            }
        }
    }
}

static NVME_HWMON: PathCache<Vec<PathBuf>> = PathCache::new();
static THROTTLE_SOURCE: PathCache<Option<(bool, PathBuf)>> = PathCache::new();

/// Highest NVMe composite temperature from the nvme hwmon (kernel 5.5+).
pub fn nvme_temperature() -> Option<f64> {
    let files = NVME_HWMON.get(|| {
        let mut out = Vec::new();
        let Ok(dir) = fs::read_dir("/sys/class/nvme") else { return out };
        for ctrl in dir.flatten() {
            let Ok(sub) = fs::read_dir(ctrl.path()) else { continue };
            for h in sub.flatten() {
                if h.file_name().to_string_lossy().starts_with("hwmon") {
                    out.push(h.path().join("temp1_input"));
                }
            }
        }
        out
    });
    files.iter().filter_map(read_i64).map(|m| m as f64 / 1000.0).reduce(f64::max)
}

pub fn throttle() -> Option<Throttle> {
    // (true, get_throttled) from the firmware, or (false, in0_lcrit_alarm)
    // of the rpi_volt hwmon, which reports only the live undervoltage alarm.
    let src = THROTTLE_SOURCE.get(|| {
        for p in [
            "/sys/devices/platform/soc/soc:firmware/get_throttled",
            "/sys/devices/platform/soc@107c000000/soc@107c000000:firmware/get_throttled",
        ] {
            if crate::util::read_u64_any(p).is_some() {
                return Some((true, PathBuf::from(p)));
            }
        }
        let dir = fs::read_dir("/sys/class/hwmon").ok()?;
        for h in dir.flatten() {
            if read_trim(h.path().join("name")).is_ok_and(|n| n == "rpi_volt") {
                return Some((false, h.path().join("in0_lcrit_alarm")));
            }
        }
        None
    });
    match src? {
        (true, p) => crate::util::read_u64_any(p).map(|v| Throttle::from_raw(v as u32)),
        (false, p) => Some(Throttle { undervoltage: read_i64(p)? != 0, ..Default::default() }),
    }
}

fn disk_temperature(sys: &Path) -> Option<f64> {
    for pat in ["device/hwmon", "device"] {
        let Ok(dir) = fs::read_dir(sys.join(pat)) else { continue };
        for h in dir.flatten() {
            if h.file_name().to_string_lossy().starts_with("hwmon") {
                if let Some(m) = read_i64(h.path().join("temp1_input")) {
                    return Some(m as f64 / 1000.0);
                }
            }
        }
    }
    None
}

pub struct FsUsage {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
}

pub fn statvfs(path: &str) -> Option<FsUsage> {
    let c = std::ffi::CString::new(path).ok()?;
    // SAFETY: zeroed statvfs is a valid out-parameter.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is NUL-terminated, s is writable.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    let f = s.f_frsize as u64;
    Some(FsUsage {
        total: s.f_blocks as u64 * f,
        used: (s.f_blocks as u64).saturating_sub(s.f_bfree as u64) * f,
        avail: s.f_bavail as u64 * f,
    })
}

pub fn read_disks(exclude: &[String]) -> Vec<Disk> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let (by_dev, by_src) = parse_mountinfo(&mountinfo);
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/block") else { return out };
    let mut names: Vec<String> = dir.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    for name in names {
        if skip_block(&name) || exclude.contains(&name) {
            continue;
        }
        let sys = PathBuf::from("/sys/block").join(&name);
        let real = fs::canonicalize(&sys).map(|p| p.display().to_string()).unwrap_or_default();
        let Some(kind) = disk_kind(&name, &real) else { continue };
        let size = read_i64(sys.join("size")).unwrap_or(0).max(0) as u64 * 512;
        if size == 0 {
            continue; // empty card reader slot
        }
        // The disk itself and its partitions.
        let mut parts = vec![name.clone()];
        if let Ok(sub) = fs::read_dir(&sys) {
            for e in sub.flatten() {
                if e.path().join("partition").exists() {
                    parts.push(e.file_name().to_string_lossy().into_owned());
                }
            }
        }
        let mut mountpoints = Vec::new();
        let (mut total, mut used, mut avail) = (0u64, 0u64, 0u64);
        for p in &parts {
            let dev = read_trim(format!("/sys/class/block/{}/dev", p)).unwrap_or_default();
            let mps: Vec<String> = by_dev.get(&dev).or_else(|| by_src.get(p)).cloned().unwrap_or_default();
            if let Some(first) = mps.first() {
                // One filesystem may be mounted several times: count it once.
                if let Some(u) = statvfs(first) {
                    total += u.total;
                    used += u.used;
                    avail += u.avail;
                }
            }
            mountpoints.extend(mps);
        }
        let percent = if used + avail > 0 { used as f64 / (used + avail) as f64 * 100.0 } else { 0.0 };
        out.push(Disk {
            name,
            kind,
            size,
            mounted: !mountpoints.is_empty(),
            mountpoints,
            fs_total: total,
            fs_used: used,
            fs_avail: avail,
            percent,
            temperature: disk_temperature(&sys),
        });
    }
    out
}

/// IPv4 and IPv6 addresses per interface (getifaddrs).
pub fn addresses() -> HashMap<String, (Vec<String>, Vec<String>)> {
    let mut out: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs allocates a list that we free below.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return out;
    }
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: cur points into the list returned by getifaddrs.
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;
        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: ifa_name is a NUL-terminated string owned by the list.
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
        // SAFETY: sa_family is valid for any sockaddr.
        let fam = unsafe { (*ifa.ifa_addr).sa_family } as i32;
        if fam == libc::AF_INET {
            // SAFETY: family says this is a sockaddr_in.
            let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
            let ip = std::net::Ipv4Addr::from(u32::from_be(sa.sin_addr.s_addr));
            out.entry(name).or_default().0.push(ip.to_string());
        } else if fam == libc::AF_INET6 {
            // SAFETY: family says this is a sockaddr_in6.
            let sa = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
            let ip = std::net::Ipv6Addr::from(sa.sin6_addr.s6_addr);
            if !ip.is_loopback() {
                out.entry(name).or_default().1.push(ip.to_string());
            }
        }
    }
    // SAFETY: head came from getifaddrs.
    unsafe { libc::freeifaddrs(head) };
    out
}

// ---------------------------------------------------------------------------
// Collector: keeps the previous counters between readings.

/// A network interface shown, with what rarely changes about it.
struct Iface {
    name: String,
    kind: &'static str,
    mac: Option<String>,
}

/// Readings that change rarely, read at the disk cadence (`disks.interval`)
/// rather than every second.
#[derive(Default)]
struct Slow {
    at: Option<Instant>,
    freq_min_mhz: Option<f64>,
    freq_max_mhz: Option<f64>,
    pressure: BTreeMap<String, f64>,
    addresses: HashMap<String, (Vec<String>, Vec<String>)>,
    ifaces: Vec<Iface>,
    disks: Vec<Disk>,
}

impl Slow {
    fn read(cfg: &crate::config::Config, now: Instant) -> Slow {
        let khz = |f: &str| read_i64(format!("/sys/devices/system/cpu/cpu0/cpufreq/{}", f)).map(|k| k as f64 / 1000.0);
        let mut pressure = BTreeMap::new();
        for kind in ["cpu", "memory", "io"] {
            if let Ok(t) = fs::read_to_string(format!("/proc/pressure/{}", kind)) {
                parse_psi(kind, &t, &mut pressure);
            }
        }
        let mut names: Vec<String> = fs::read_dir("/sys/class/net")
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        let mut ifaces = Vec::new();
        for name in names {
            let base = PathBuf::from("/sys/class/net").join(&name);
            let has_device = base.join("device").exists();
            if !is_shown_interface(&name, has_device, &cfg.network.include, &cfg.network.exclude) {
                continue;
            }
            let kind = if base.join("wireless").exists() || base.join("phy80211").exists() {
                "wireless"
            } else if has_device {
                "wired"
            } else {
                "other"
            };
            ifaces.push(Iface { kind, mac: read_trim(base.join("address")).ok(), name });
        }
        Slow {
            at: Some(now),
            freq_min_mhz: khz("scaling_min_freq"),
            freq_max_mhz: khz("scaling_max_freq"),
            pressure,
            addresses: addresses(),
            ifaces,
            disks: read_disks(&cfg.disks.exclude),
        }
    }
}

pub struct Collector {
    prev_cpu: Vec<(u64, u64)>,
    prev_net: HashMap<String, (u64, u64)>,
    prev_time: Option<Instant>,
    slow: Slow,
}

impl Default for Collector {
    fn default() -> Self {
        Self::new()
    }
}

impl Collector {
    pub fn new() -> Self {
        Collector { prev_cpu: Vec::new(), prev_net: HashMap::new(), prev_time: None, slow: Slow::default() }
    }

    /// One reading. `cpu_temperature` is a CPU temperature just read
    /// elsewhere (the fan loop), used instead of reading it again.
    pub fn collect(&mut self, cfg: &crate::config::Config, cpu_temperature: Option<f64>) -> Snapshot {
        let now = Instant::now();
        let dt = self.prev_time.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        self.prev_time = Some(now);
        if self.slow.at.is_none_or(|t| now.duration_since(t).as_secs() >= cfg.disks.interval) {
            self.slow = Slow::read(cfg, now);
        }
        let mut s = Snapshot { time: crate::util::unix_time(), ..Default::default() };

        let cpu = parse_cpu_stat(&fs::read_to_string("/proc/stat").unwrap_or_default());
        if let Some(&first) = cpu.first() {
            if let Some(&p) = self.prev_cpu.first() {
                s.cpu_percent = percent_between(p, first);
            }
            s.cpu_per_core = cpu[1..]
                .iter()
                .enumerate()
                .map(|(i, &c)| self.prev_cpu.get(i + 1).map(|&p| percent_between(p, c)).unwrap_or(0.0))
                .collect();
            s.cpu_count = cpu.len() - 1;
        }
        self.prev_cpu = cpu;
        s.cpu_freq_mhz = read_i64("/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq").map(|k| k as f64 / 1000.0);
        s.cpu_freq_min_mhz = self.slow.freq_min_mhz;
        s.cpu_freq_max_mhz = self.slow.freq_max_mhz;
        s.cpu_temperature = cpu_temperature.or_else(self::cpu_temperature);
        s.nvme_temperature = nvme_temperature();

        let mem = parse_meminfo(&fs::read_to_string("/proc/meminfo").unwrap_or_default());
        s.memory_total = mem.total;
        s.memory_available = mem.available;
        s.memory_used = s.memory_total.saturating_sub(s.memory_available);
        s.memory_percent = if s.memory_total > 0 { s.memory_used as f64 / s.memory_total as f64 * 100.0 } else { 0.0 };
        s.swap_total = mem.swap_total;
        s.swap_used = s.swap_total.saturating_sub(mem.swap_free);
        s.swap_percent = if s.swap_total > 0 { s.swap_used as f64 / s.swap_total as f64 * 100.0 } else { 0.0 };

        if let Ok(l) = fs::read_to_string("/proc/loadavg") {
            let f: Vec<&str> = l.split_whitespace().collect();
            for (i, slot) in s.load.iter_mut().enumerate() {
                *slot = f.get(i).and_then(|x| x.parse().ok()).unwrap_or(0.0);
            }
            s.processes = f.get(3).and_then(|x| x.split('/').nth(1)).and_then(|x| x.parse().ok()).unwrap_or(0);
        }
        s.uptime = fs::read_to_string("/proc/uptime").ok().and_then(|u| u.split_whitespace().next()?.parse().ok()).unwrap_or(0.0);
        s.boot_time = s.time - s.uptime;
        s.pressure = self.slow.pressure.clone();
        s.throttle = throttle();

        // Network: the counters and link state now, the rest from `slow`.
        let mut prev_net = HashMap::new();
        for iface in &self.slow.ifaces {
            let name = &iface.name;
            let base = PathBuf::from("/sys/class/net").join(name);
            let rx = read_i64(base.join("statistics/rx_bytes")).unwrap_or(0).max(0) as u64;
            let tx = read_i64(base.join("statistics/tx_bytes")).unwrap_or(0).max(0) as u64;
            let (rx_bps, tx_bps) = match self.prev_net.get(name) {
                Some(&(prx, ptx)) => (rate(prx, rx, dt), rate(ptx, tx, dt)),
                None => (0.0, 0.0),
            };
            prev_net.insert(name.clone(), (rx, tx));
            let (v4, v6) = self.slow.addresses.get(name).cloned().unwrap_or_default();
            s.net_rx_bps += rx_bps;
            s.net_tx_bps += tx_bps;
            s.net.push(NetIf {
                up: read_trim(base.join("operstate")).map(|o| o == "up").unwrap_or(false),
                mac: iface.mac.clone(),
                ipv4: v4,
                ipv6: v6,
                rx_bytes: rx,
                tx_bytes: tx,
                rx_bps,
                tx_bps,
                kind: iface.kind,
                name: name.clone(),
            });
        }
        self.prev_net = prev_net;
        s.disks = self.slow.disks.clone();
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu() {
        let a = parse_cpu_stat("cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 50 0 50 400 0 0 0 0 0 0\nintr 1\n");
        let b = parse_cpu_stat("cpu  150 0 150 900 0 0 0 0 0 0\ncpu0 100 0 50 450 0 0 0 0 0 0\n");
        assert_eq!(a.len(), 2);
        assert!((percent_between(a[0], b[0]) - 50.0).abs() < 1e-9);
        assert!((percent_between(a[1], b[1]) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn meminfo() {
        let m = parse_meminfo("MemTotal:        8000 kB\nMemAvailable:    2000 kB\nHugePages_Total:       0\nSwapFree: 10 kB\n");
        assert_eq!(m, Meminfo { total: 8000 * 1024, available: 2000 * 1024, swap_total: 0, swap_free: 10 * 1024 });
    }

    #[test]
    fn psi() {
        let mut out = BTreeMap::new();
        parse_psi("cpu", "some avg10=1.50 avg60=0.20 avg300=0.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n", &mut out);
        assert_eq!(out["cpu_some_avg10"], 1.5);
        assert!(!out.contains_key("cpu_full_avg10"));
    }

    #[test]
    fn mountinfo() {
        let t = "22 1 179:2 / / rw,noatime shared:1 - ext4 /dev/mmcblk0p2 rw\n\
                 30 22 0:45 /@home /home rw shared:2 - btrfs /dev/sda1 rw\n\
                 31 22 259:1 / /mnt/my\\040disk rw - ext4 /dev/nvme0n1p1 rw\n";
        let (by_dev, by_src) = parse_mountinfo(t);
        assert_eq!(by_dev["179:2"], vec!["/"]);
        assert_eq!(by_src["sda1"], vec!["/home"]);
        assert_eq!(by_dev["259:1"], vec!["/mnt/my disk"]);
    }

    #[test]
    fn kinds() {
        assert_eq!(disk_kind("nvme0n1", ""), Some("nvme"));
        assert_eq!(disk_kind("mmcblk0", ""), Some("sd"));
        assert_eq!(disk_kind("sda", "/sys/devices/platform/axi/1000120000.pcie/usb2/2-1/host0"), Some("usb"));
        assert_eq!(disk_kind("sda", "/sys/devices/platform/ahci/ata1/host0"), Some("hd"));
        assert_eq!(disk_kind("md0", ""), Some("raid"));
        assert!(skip_block("dm-0") && skip_block("loop3") && skip_block("mmcblk0boot0") && !skip_block("sda"));
    }

    #[test]
    fn interfaces() {
        assert!(is_shown_interface("eth0", true, &[], &[]));
        assert!(!is_shown_interface("veth12ab", true, &[], &[]));
        assert!(!is_shown_interface("docker0", false, &[], &[]));
        assert!(is_shown_interface("br0", false, &["br0".into()], &[]));
        assert!(!is_shown_interface("eth0", true, &[], &["eth0".into()]));
        assert!(!is_shown_interface("lo", false, &["lo".into()], &[]));
    }

    #[test]
    fn rates() {
        assert_eq!(rate(100, 300, 2.0), 100.0);
        assert_eq!(rate(300, 100, 2.0), 0.0);
    }

    #[test]
    fn throttle_bits() {
        let t = Throttle::from_raw(0x50005);
        assert!(t.undervoltage && t.throttled && t.undervoltage_occurred && t.throttled_occurred);
        assert!(!t.freq_capped);
    }

    /// Reads the build machine's own /proc and /sys: it runs on any Linux
    /// host (CI included) and checks only what every Linux system has.
    #[test]
    fn collects_on_this_machine() {
        let mut c = Collector::new();
        let cfg = crate::config::Config::default();
        let _ = c.collect(&cfg, None);
        let s = c.collect(&cfg, Some(42.0));
        assert_eq!(s.cpu_temperature, Some(42.0), "a temperature passed in is used");
        assert!(s.cpu_count > 0);
        assert!(s.memory_total > 0);
    }
}
