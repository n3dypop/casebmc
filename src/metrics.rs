//! Prometheus text exposition (`/metrics`).

use crate::fan::FanStatus;
use crate::sensors::Snapshot;
use crate::services::Services;
use crate::ups::UpsStatus;
use std::fmt::Write;

struct Out(String);

impl Out {
    fn help(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP casebmc_{} {}\n# TYPE casebmc_{} {}", name, help, name, kind);
    }

    fn val(&mut self, name: &str, labels: &str, v: f64) {
        if labels.is_empty() {
            let _ = writeln!(self.0, "casebmc_{} {}", name, v);
        } else {
            let _ = writeln!(self.0, "casebmc_{}{{{}}} {}", name, labels, v);
        }
    }

    fn gauge(&mut self, name: &str, help: &str, v: f64) {
        self.help(name, "gauge", help);
        self.val(name, "", v);
    }
}

fn label(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

pub fn render(model: &str, s: &Snapshot, fan: &FanStatus, ups: Option<&UpsStatus>, services: &Services) -> String {
    let mut o = Out(String::with_capacity(4096));
    o.help("info", "gauge", "casebmc version and detected model.");
    o.val("info", &format!("version=\"{}\",model=\"{}\"", crate::VERSION, label(model)), 1.0);
    o.gauge("cpu_usage_percent", "CPU usage over the last interval.", s.cpu_percent);
    o.help("cpu_core_usage_percent", "gauge", "CPU usage per core.");
    for (i, c) in s.cpu_per_core.iter().enumerate() {
        o.val("cpu_core_usage_percent", &format!("core=\"{}\"", i), *c);
    }
    if let Some(f) = s.cpu_freq_mhz {
        o.gauge("cpu_frequency_mhz", "Current CPU frequency.", f);
    }
    if let Some(t) = s.cpu_temperature {
        o.gauge("cpu_temperature_celsius", "SoC temperature.", t);
    }
    if let Some(t) = s.nvme_temperature {
        o.gauge("nvme_temperature_celsius", "Hottest NVMe drive.", t);
    }
    o.gauge("memory_total_bytes", "Total memory.", s.memory_total as f64);
    o.gauge("memory_available_bytes", "Available memory.", s.memory_available as f64);
    o.gauge("swap_used_bytes", "Swap in use.", s.swap_used as f64);
    o.help("load", "gauge", "Load average.");
    for (i, w) in ["1m", "5m", "15m"].iter().enumerate() {
        o.val("load", &format!("window=\"{}\"", w), s.load[i]);
    }
    o.gauge("processes", "Number of processes.", s.processes as f64);
    o.gauge("uptime_seconds", "Seconds since boot.", s.uptime);
    if !s.pressure.is_empty() {
        o.help("pressure_percent", "gauge", "Pressure stall information.");
        for (k, v) in &s.pressure {
            let mut p = k.splitn(3, '_');
            let (res, scope, win) = (p.next().unwrap_or(""), p.next().unwrap_or(""), p.next().unwrap_or(""));
            o.val("pressure_percent", &format!("resource=\"{}\",scope=\"{}\",window=\"{}\"", res, scope, win), *v);
        }
    }
    if let Some(t) = s.throttle {
        o.help("throttle", "gauge", "Raspberry Pi firmware throttling flags (1 = active now).");
        for (k, v) in [
            ("undervoltage", t.undervoltage),
            ("frequency_capped", t.freq_capped),
            ("throttled", t.throttled),
            ("soft_temperature_limit", t.soft_temp_limit),
        ] {
            o.val("throttle", &format!("flag=\"{}\"", k), v as u8 as f64);
        }
        o.help("throttle_occurred", "gauge", "Throttling flags seen since boot.");
        for (k, v) in [
            ("undervoltage", t.undervoltage_occurred),
            ("frequency_capped", t.freq_capped_occurred),
            ("throttled", t.throttled_occurred),
            ("soft_temperature_limit", t.soft_temp_limit_occurred),
        ] {
            o.val("throttle_occurred", &format!("flag=\"{}\"", k), v as u8 as f64);
        }
    }
    o.help("network_receive_bytes_total", "counter", "Bytes received per interface.");
    for n in &s.net {
        o.val("network_receive_bytes_total", &format!("interface=\"{}\"", label(&n.name)), n.rx_bytes as f64);
    }
    o.help("network_transmit_bytes_total", "counter", "Bytes sent per interface.");
    for n in &s.net {
        o.val("network_transmit_bytes_total", &format!("interface=\"{}\"", label(&n.name)), n.tx_bytes as f64);
    }
    o.help("network_up", "gauge", "Interface operational state.");
    for n in &s.net {
        o.val("network_up", &format!("interface=\"{}\"", label(&n.name)), n.up as u8 as f64);
    }
    o.help("disk_size_bytes", "gauge", "Disk size.");
    for d in &s.disks {
        o.val("disk_size_bytes", &format!("disk=\"{}\",kind=\"{}\"", label(&d.name), d.kind), d.size as f64);
    }
    o.help("disk_used_bytes", "gauge", "Used bytes on the mounted filesystems of a disk.");
    for d in s.disks.iter().filter(|d| d.mounted) {
        o.val("disk_used_bytes", &format!("disk=\"{}\"", label(&d.name)), d.fs_used as f64);
    }
    o.help("disk_available_bytes", "gauge", "Available bytes on the mounted filesystems of a disk.");
    for d in s.disks.iter().filter(|d| d.mounted) {
        o.val("disk_available_bytes", &format!("disk=\"{}\"", label(&d.name)), d.fs_avail as f64);
    }
    o.help("disk_temperature_celsius", "gauge", "Disk temperature from its hwmon (NVMe, drivetemp).");
    for d in &s.disks {
        if let Some(t) = d.temperature {
            o.val("disk_temperature_celsius", &format!("disk=\"{}\"", label(&d.name)), t);
        }
    }
    o.gauge("fan_level", "Fan level 0 (off) to 4 (full).", fan.level as f64);
    o.gauge("fan_failsafe", "1 when the fans are forced on by the fail-safe.", fan.failsafe as u8 as f64);
    if let Some(r) = fan.rpm {
        o.gauge("fan_rpm", "Raspberry Pi 5 fan speed.", r as f64);
    }
    if let Some(on) = fan.gpio_fan_on {
        o.gauge("case_fan_on", "Case fan GPIO output.", on as u8 as f64);
    }
    if let Some(u) = ups {
        o.gauge("ups_battery_percent", "Battery charge.", u.percent as f64);
        o.gauge("ups_battery_volts", "Battery voltage.", u.battery_mv as f64 / 1000.0);
        o.gauge("ups_battery_amps", "Battery current (negative while discharging).", u.battery_ma as f64 / 1000.0);
        o.gauge("ups_input_volts", "External input voltage.", u.input_mv as f64 / 1000.0);
        o.gauge("ups_input_amps", "External input current.", u.input_ma as f64 / 1000.0);
        o.gauge("ups_output_volts", "Voltage supplied to the Raspberry Pi.", u.output_mv as f64 / 1000.0);
        o.gauge("ups_output_amps", "Current supplied to the Raspberry Pi.", u.output_ma as f64 / 1000.0);
        o.gauge("ups_on_battery", "1 while running on battery.", u.on_battery as u8 as f64);
        o.gauge("ups_input_present", "1 while external power is connected.", u.input_present as u8 as f64);
        o.gauge("ups_charging", "1 while charging.", u.charging as u8 as f64);
        if let Some(r) = u.runtime_secs {
            o.gauge("ups_runtime_seconds", "Estimated time until the shutdown threshold.", r as f64);
        }
    }
    if !services.list.is_empty() {
        o.gauge("services_problems", "Watched services that are down or unknown.", services.problems as f64);
        o.help("service_state", "gauge", "Current state of each watched service (1 for the state it is in).");
        for v in &services.list {
            o.val("service_state", &format!("service=\"{}\",state=\"{}\"", label(&v.name), v.state.name()), 1.0);
        }
    }
    o.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposition_shape() {
        let s = Snapshot { cpu_temperature: Some(50.0), ..Default::default() };
        let svc = crate::services::scan(&[], 0, 60).0;
        let text = render("base", &s, &FanStatus::default(), Some(&UpsStatus { percent: 80, ..Default::default() }), &svc);
        assert!(!text.contains("service"));
        assert!(text.contains("casebmc_info{version="));
        assert!(text.contains("casebmc_cpu_temperature_celsius 50"));
        assert!(text.contains("casebmc_ups_battery_percent 80"));
        for line in text.lines().filter(|l| !l.starts_with('#')) {
            assert!(line.starts_with("casebmc_"), "{}", line);
        }
    }
}
