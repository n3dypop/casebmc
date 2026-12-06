//! The RGB LEDs.

use crate::daemon::*;

enum RgbOut {
    Spi(Ws2812),
    I2c(I2cRgb),
    Sim,
}

pub(crate) fn rgb_thread(sh: Arc<Shared>) -> impl FnMut() + Send {
    move || {
        let feats = sh.model.features;
        if !feats.ws2812 && !feats.i2c_rgb {
            return;
        }
        let out = if sh.simulate {
            Some(RgbOut::Sim)
        } else if feats.ws2812 {
            open_retrying(&sh, "RGB LEDs", |cfg| {
                let w = Ws2812::open(&cfg.hardware.spi_device, cfg.rgb.spi_hz)
                    .map_err(|e| format!("cannot open {}: {}", cfg.hardware.spi_device, e))?;
                log::info!("RGB LEDs: WS2812 on {} at {} Hz", cfg.hardware.spi_device, cfg.rgb.spi_hz);
                Ok(RgbOut::Spi(w))
            })
        } else {
            open_retrying(&sh, "RGB LEDs", |cfg| I2cRgb::open(cfg.hardware.i2c_bus).map(RgbOut::I2c).map_err(|e| e.to_string()))
        };
        let Some(mut out) = out else { return };
        let t0 = Instant::now();
        let mut dark = false;
        let mut errors = 0u32;
        // The last frame sent: an unchanged frame is not sent again (the
        // LEDs keep it), except now and then in case one was garbled.
        let mut sent: Option<(Vec<Rgb>, Instant)> = None;
        // How many LEDs the last frame reached: after `led_count` shrinks,
        // the next frame darkens the ones no longer driven.
        let mut lit = 0usize;
        const REFRESH: Duration = Duration::from_secs(10);
        while !sh.stopping() {
            let cfg = sh.cfg();
            let on = cfg.rgb.enable && sh.rgb_on.load(Ordering::Relaxed);
            let status = cfg.rgb.status_mode.then(|| {
                let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
                let on_battery = sh.ups.read().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|u| u.on_battery);
                rgb::Status {
                    temperature: fan.temperature,
                    alert: fan.stalled
                        || fan.failsafe
                        || on_battery
                        || fan.temperature.is_some_and(|t| t >= cfg.alerts.temperature_critical),
                }
            });
            let t = t0.elapsed().as_secs_f64();
            let r = match &mut out {
                RgbOut::Spi(w) => {
                    if on {
                        dark = false;
                        let f = rgb::frame(&cfg.rgb, t, status);
                        if sent.as_ref().is_some_and(|(p, at)| *p == f && at.elapsed() < REFRESH) {
                            Ok(())
                        } else {
                            let mut wire = f.clone();
                            wire.resize(lit.max(f.len()), Rgb::default());
                            let r = w.show(&wire);
                            if r.is_ok() {
                                lit = f.len();
                                *sh.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()) = f.clone();
                            }
                            sent = r.is_ok().then(|| (f, Instant::now()));
                            r
                        }
                    } else if !dark {
                        sent = None;
                        sh.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()).clear();
                        let r = w.show(&vec![Rgb::default(); lit.max(cfg.rgb.led_count as usize)]);
                        // Dark only once the LEDs took it; otherwise try again.
                        dark = r.is_ok();
                        if dark {
                            lit = 0;
                        }
                        r
                    } else {
                        Ok(())
                    }
                }
                RgbOut::I2c(d) => {
                    let color = status.map(|_| rgb::frame(&cfg.rgb, t, status).first().copied().unwrap_or_default());
                    d.apply(&cfg.rgb, color, Some(on))
                }
                RgbOut::Sim => Ok(()),
            };
            let failed = r.is_err();
            match r {
                Ok(()) => errors = 0,
                Err(e) => {
                    errors += 1;
                    if errors == 1 || errors.is_multiple_of(100) {
                        log::warn!("RGB LEDs: {}", e);
                    }
                }
            }
            // The I2C controller animates by itself, and a solid color or
            // dark LEDs only change with the settings (or `rgb_toggle`, which
            // signals a change too): those wait for a change, refreshing the
            // SPI LEDs now and then.
            let wait = match &out {
                _ if failed => Some(Duration::from_millis(500)),
                RgbOut::I2c(_) if status.is_none() || !on => None,
                RgbOut::I2c(_) => Some(Duration::from_millis(500)),
                _ if !on => None,
                _ => rgb::frame_wait(&cfg.rgb, t0.elapsed().as_secs_f64()),
            };
            match wait {
                Some(w) => {
                    sleep_unless(&sh.stop, w);
                }
                None => {
                    crate::sync::sleep_until_change(&sh.stop, REFRESH);
                }
            }
        }
        match &mut out {
            RgbOut::Spi(w) => {
                let _ = w.show(&vec![Rgb::default(); lit.max(sh.cfg().rgb.led_count as usize)]);
            }
            RgbOut::I2c(d) => {
                let _ = d.off();
            }
            RgbOut::Sim => {}
        }
    }
}
