//! The fan loop.

use crate::daemon::*;

pub(crate) fn fan_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let cfg = sh.cfg();
        let feats = sh.model.features;
        let wants_chip = !sh.simulate && (feats.gpio_fan || feats.fan_led);
        let chip = if wants_chip { gpio_chip(&cfg) } else { None };
        let mut c = fan::Controller::new(chip, sh.simulate);
        while !sh.stopping() {
            let cfg = sh.cfg();
            let find = || gpio::find_header_chip(&cfg.hardware.gpio_chip).ok().map(|c| c.path);
            c.rediscover(if wants_chip && !c.has_chip() { Some(&find) } else { None });
            let sim = sh.simulate.then(|| simulated_temperature(sh.started));
            let alerts = c.tick(&cfg.fan, feats.gpio_fan, feats.fan_led, cfg.alerts.temperature_critical, sim);
            *sh.fan.write().unwrap_or_else(|e| e.into_inner()) = c.status.clone();
            sh.fan_heartbeat.store(sh.uptime_ms(), Ordering::Relaxed);
            for a in alerts {
                match a {
                    fan::Alert::Stalled { level } => {
                        sh.emit("fan_stalled", format!("fan level {} but 0 RPM", fan::LEVEL_NAMES[level as usize]))
                    }
                    fan::Alert::Critical { temp } => sh.emit("temperature_critical", format!("{:.1} °C", temp)),
                    fan::Alert::SensorLost => log::error!("no temperature reading: fans forced on"),
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(1));
        }
        // Dropping the controller turns the fans on (fail-safe).
        drop(c);
        log::info!("fans left on (fail-safe) at exit");
    }
}
