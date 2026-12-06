//! Buttons, the vibration sensor and the IR receiver.

use crate::daemon::*;

pub(crate) fn power_key_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.pi5_button || sh.simulate {
            return;
        }
        let origin = Instant::now();
        let mut warned = false;
        while !sh.stopping() {
            let cfg = sh.cfg();
            let Some(path) = input::find_device(&cfg.button.device_name) else {
                if !warned {
                    log::warn!("power key: no input device named `{}`", cfg.button.device_name);
                    warned = true;
                }
                sleep_unless(&sh.stop, Duration::from_secs(10));
                continue;
            };
            let mut dev = match InputDevice::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    if !warned {
                        log::warn!("power key: {}: {}", path, e);
                        warned = true;
                    }
                    sleep_unless(&sh.stop, Duration::from_secs(10));
                    continue;
                }
            };
            if cfg.button.grab {
                if let Err(e) = dev.grab() {
                    log::warn!("power key: cannot grab {}: {}", path, e);
                }
            }
            log::info!("power key: {}{}", path, if cfg.button.grab { " (grabbed)" } else { "" });
            warned = false;
            let mut m = Machine::new();
            while !sh.stopping() {
                let t = Timing::from(&sh.cfg().button);
                // Short waits only while a gesture is being timed.
                let wait = if m.busy() { Duration::from_millis(50) } else { Duration::from_secs(60) };
                let keys = match dev.read_keys(wait) {
                    Ok(k) => k,
                    Err(e) => {
                        log::warn!("power key: {}", e);
                        break;
                    }
                };
                let now = origin.elapsed();
                for k in keys.iter().filter(|k| k.code == input::KEY_POWER) {
                    match k.value {
                        1 => m.press(now),
                        0 => {
                            if let Some(g) = m.release(now, &t) {
                                sh.emit(g.event_name(), "power key");
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(g) = m.tick(now, &t) {
                    sh.emit(g.event_name(), "power key");
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(2));
        }
    }
}

pub(crate) fn vibration_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if sh.simulate {
            return;
        }
        let mut line: Option<(Line, (i32, bool, bool, u32))> = None;
        let mut last = Instant::now() - Duration::from_secs(3600);
        while !sh.stopping() {
            let cfg = sh.cfg();
            let v = &cfg.vibration;
            if !v.enable || v.pin < 0 {
                line = None;
                crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(300));
                continue;
            }
            let key = (v.pin, v.pull_up, v.active_low, v.debounce_ms);
            if line.as_ref().map(|(_, k)| *k) != Some(key) {
                line = None;
                let Some(chip) = gpio_chip(&cfg) else {
                    sleep_unless(&sh.stop, Duration::from_secs(30));
                    continue;
                };
                let bias = if v.pull_up { Bias::PullUp } else { Bias::PullDown };
                match Line::input(
                    &chip,
                    v.pin as u32,
                    bias,
                    v.active_low,
                    &[Edge::Rising],
                    v.debounce_ms.saturating_mul(1000),
                    "casebmc-vibration",
                ) {
                    Ok(l) => line = Some((l, key)),
                    Err(e) => {
                        log::warn!("vibration sensor on GPIO{}: {}", v.pin, e);
                        sleep_unless(&sh.stop, Duration::from_secs(30));
                        continue;
                    }
                }
            }
            let Some((l, _)) = line.as_mut() else { continue };
            // Settings are looked at again every 5 s.
            match l.wait_edge(Duration::from_secs(5)) {
                Ok(Some(_)) if last.elapsed() >= Duration::from_millis(v.holdoff_ms) => {
                    last = Instant::now();
                    sh.emit("vibration", "");
                }
                Ok(_) => {}
                Err(e) => {
                    log::warn!("vibration sensor: {}", e);
                    line = None;
                    sleep_unless(&sh.stop, Duration::from_secs(5));
                }
            }
        }
    }
}

pub(crate) fn ir_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.ir || sh.simulate {
            return;
        }
        while !sh.stopping() {
            let cfg = sh.cfg();
            if !cfg.ir.enable || cfg.ir.keys.is_empty() {
                crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(300));
                continue;
            }
            let Some(path) = input::find_device(&cfg.ir.device_name) else {
                sleep_unless(&sh.stop, Duration::from_secs(30));
                continue;
            };
            let mut dev = match InputDevice::open(&path) {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("IR receiver {}: {}", path, e);
                    sleep_unless(&sh.stop, Duration::from_secs(30));
                    continue;
                }
            };
            log::info!("IR receiver: {}", path);
            let opened = cfg.ir.device_name.clone();
            while !sh.stopping() {
                let keys = match dev.read_keys(Duration::from_secs(5)) {
                    Ok(k) => k,
                    Err(e) => {
                        log::warn!("IR receiver: {}", e);
                        break;
                    }
                };
                let cfg = sh.cfg();
                // Turned off, or another receiver named: let this one go.
                if !cfg.ir.enable || cfg.ir.keys.is_empty() || cfg.ir.device_name != opened {
                    break;
                }
                for k in keys.iter().filter(|k| k.value == 1) {
                    for (name, action) in &cfg.ir.keys {
                        if input::key_code(name) == Some(k.code) {
                            let _ = sh.dispatch_tx.send(Dispatch::Action(*action, format!("IR key {}", name)));
                        }
                    }
                }
            }
            sleep_unless(&sh.stop, Duration::from_secs(2));
        }
    }
}

/// NAS: the power button is read from the MCU at 0x6A (register 0x02).
/// Not verified on hardware: codes are taken as the shared gesture codes.
pub(crate) fn nas_button_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.nas_mcu || sh.simulate {
            return;
        }
        let Some(dev) =
            open_retrying(&sh, "NAS MCU", |cfg| crate::hw::i2c::I2c::open(cfg.hardware.i2c_bus, 0x6A).map_err(|e| e.to_string()))
        else {
            return;
        };
        let mut last = 0u8;
        let mut errors = 0u32;
        while !sh.stopping() {
            match dev.read_byte_data(0x02) {
                Ok(v) => {
                    errors = 0;
                    if v != last && v != 0 {
                        if let Some(g) = Gesture::from_board_code(v) {
                            sh.emit(g.event_name(), "case button (MCU)");
                        }
                    }
                    last = v;
                }
                Err(e) => {
                    errors += 1;
                    if errors == 10 {
                        log::warn!("NAS MCU: {}", e);
                    }
                }
            }
            sleep_unless(&sh.stop, Duration::from_millis(100));
        }
    }
}
