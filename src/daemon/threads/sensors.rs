//! Readings, history and the services other programs watch.

use crate::daemon::*;

pub(crate) fn sensor_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let mut col = Collector::new();
        let mut last_history: Option<Instant> = None;
        let mut undervoltage = false;
        let mut full: HashSet<String> = HashSet::new();
        while !sh.stopping() {
            let cfg = sh.cfg();
            // The fan loop reads the CPU temperature every second already.
            let cpu_temp = (!sh.simulate && cfg.fan.temperature_source == config::TempSource::Cpu)
                .then(|| sh.fan.read().unwrap_or_else(|e| e.into_inner()).temperature)
                .flatten();
            let mut snap = col.collect(&cfg, cpu_temp);
            if sh.simulate && snap.cpu_temperature.is_none() {
                snap.cpu_temperature = Some(simulated_temperature(sh.started));
            }
            if let Some(t) = snap.throttle {
                if t.undervoltage && !undervoltage {
                    sh.emit("undervoltage", "the supply voltage dropped below 4.63 V");
                }
                undervoltage = t.undervoltage;
            }
            let limit = cfg.alerts.disk_full_percent;
            if limit > 0.0 {
                for d in snap.disks.iter().filter(|d| d.mounted) {
                    if d.percent >= limit {
                        if full.insert(d.name.clone()) {
                            sh.emit("disk_full", format!("{} {:.0}% used ({})", d.name, d.percent, d.mountpoints.join(", ")));
                        }
                    } else if d.percent < limit - 2.0 {
                        full.remove(&d.name);
                    }
                }
            }
            if cfg.history.enable && last_history.is_none_or(|t| t.elapsed().as_secs() >= cfg.history.interval) {
                last_history = Some(Instant::now());
                let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
                let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                sh.history.lock().unwrap_or_else(|e| e.into_inner()).push(Sample {
                    t: unix_secs(),
                    cpu_percent: snap.cpu_percent as f32,
                    cpu_temperature: snap.cpu_temperature.map(|v| v as f32),
                    memory_percent: snap.memory_percent as f32,
                    net_rx_bps: snap.net_rx_bps as f32,
                    net_tx_bps: snap.net_tx_bps as f32,
                    fan_level: fan.level,
                    fan_rpm: fan.rpm.map(|v| v as f32),
                    battery_percent: ups.map(|u| u.percent as f32),
                });
            }
            *sh.snap.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snap);
            sleep_unless(&sh.stop, Duration::from_secs_f64(cfg.data_interval));
        }
    }
}

// ---------------------------------------------------------------------------
// Services written by other programs

pub(crate) fn services_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let mut tracker = services::Tracker::default();
        let mut logged: HashSet<String> = HashSet::new();
        while !sh.stopping() {
            let cfg = sh.cfg();
            let sc = &cfg.services;
            let (found, notes) = services::scan(&sc.dirs, unix_secs(), sc.stale_after);
            // Each note once while it lasts.
            let now: HashSet<String> = notes.into_iter().collect();
            for n in now.difference(&logged) {
                log::warn!("{}", n);
            }
            logged = now;
            for (event, detail) in tracker.changes(&found) {
                sh.emit(event, detail);
            }
            *sh.services.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(found);
            if sc.dirs.is_empty() {
                // Nothing to read until the settings name a directory.
                crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(3600));
            } else {
                sleep_unless(&sh.stop, Duration::from_secs(sc.interval.max(1)));
            }
        }
    }
}
