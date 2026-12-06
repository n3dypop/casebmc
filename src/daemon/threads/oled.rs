//! The display.

use crate::daemon::*;

pub(crate) fn visible_pages(cfg: &Config, model: &Model) -> Vec<String> {
    let p: Vec<String> =
        cfg.oled.pages.iter().filter(|p| model.features.ups || !matches!(p.as_str(), "battery" | "input" | "rpi_power")).cloned().collect();
    if p.is_empty() {
        vec!["mix".into()]
    } else {
        p
    }
}

pub(crate) fn oled_thread(sh: Arc<Shared>, rx: Receiver<UiCmd>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.oled {
            return;
        }
        let mut dev: Option<Ssd1306> = None;
        let mut ready = false;
        let mut retry_at = Instant::now();
        let mut ui = Ui::new();
        let mut last: Option<Frame> = None;
        let mut shown_on: Option<bool> = None;
        let mut applied = (u32::MAX, 0u8);
        let mut host = crate::util::hostname();
        let mut host_at = Instant::now();
        let mut assets = custom::Assets::new(custom::image_dir(&sh.paths.config));
        // "Not found" is logged as a warning once, then quietly retried.
        let mut missing_logged = false;
        loop {
            // Frames change at most every half second (readings each second,
            // the clock, blinking): draw on the half seconds of the wall
            // clock, and at once after a command. A dark display only waits
            // for commands (wake, settings, stop) and the next device retry.
            let ms = crate::util::unix_time_ms();
            let present = ready || sh.simulate;
            let wait = if present && (shown_on == Some(true) || ui.shutdown_since.is_some() || (ui.awake && sh.cfg().oled.enable)) {
                Duration::from_millis(500 - ms % 500)
            } else if !ready && !sh.simulate {
                retry_at.saturating_duration_since(Instant::now())
            } else {
                Duration::from_secs(300)
            };
            match rx.recv_timeout(wait) {
                Ok(c) => {
                    let n = visible_pages(&sh.cfg(), sh.model).len();
                    ui.handle(c, n);
                    while let Ok(c) = rx.try_recv() {
                        ui.handle(c, n);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if sh.stopping() {
                break;
            }
            let cfg = sh.cfg();
            if !sh.simulate && !ready && Instant::now() >= retry_at {
                let found = match dev.take() {
                    Some(d) => Ok(d),
                    None => Ssd1306::find(cfg.hardware.i2c_bus, &cfg.oled.address),
                };
                match found.and_then(|mut d| d.init(cfg.oled.rotation, cfg.oled.contrast).map(|_| d)) {
                    Ok(d) => {
                        missing_logged = false;
                        log::info!("OLED: SSD1306 at 0x{:02X} on i2c-{}", d.address, cfg.hardware.i2c_bus);
                        dev = Some(d);
                        ready = true;
                        applied = (cfg.oled.rotation, cfg.oled.contrast);
                        last = None;
                        // init() leaves the panel off: switch it on with the first frame.
                        shown_on = None;
                    }
                    Err(e) => {
                        if std::mem::replace(&mut missing_logged, true) {
                            log::debug!("OLED: {}", e);
                        } else {
                            log::warn!("OLED: {}; looking again every 30 s", e);
                        }
                        retry_at = Instant::now() + Duration::from_secs(30);
                    }
                }
            }
            if host_at.elapsed() > Duration::from_secs(60) {
                host = crate::util::hostname();
                host_at = Instant::now();
            }
            let pages_list = visible_pages(&cfg, sh.model);
            ui.update(cfg.oled.sleep_timeout, cfg.oled.page_interval, pages_list.len());
            let mut frame = Frame::default();
            let shutdown = ui.shutdown_since.is_some();
            let on = cfg.oled.enable && (ui.awake || shutdown);
            let page = pages_list.get(ui.page).cloned().unwrap_or_else(|| "mix".into());
            // Nothing is drawn without a display (`oled preview` still works).
            let present = ready || sh.simulate;
            if on && present {
                if shutdown {
                    pages::power_off(&mut frame);
                } else {
                    let blink = (crate::util::unix_time_ms() / 500).is_multiple_of(2);
                    sh.draw_oled(&mut frame, &page, &host, ui.scroll_index(cfg.oled.scroll_interval), blink, &mut assets);
                }
            }
            if let (Some(d), true) = (dev.as_mut(), ready) {
                let mut r: std::io::Result<()> = Ok(());
                if applied != (cfg.oled.rotation, cfg.oled.contrast) {
                    r = d.set_rotation(cfg.oled.rotation).and_then(|_| d.set_contrast(cfg.oled.contrast));
                    applied = (cfg.oled.rotation, cfg.oled.contrast);
                    last = None;
                }
                // Against burn-in: move the whole picture by a pixel now and then.
                let (dx, dy) = crate::oled::pixel_shift(cfg.oled.pixel_shift, unix_secs());
                let out = if (dx, dy) == (0, 0) { frame.clone() } else { frame.shifted(dx, dy) };
                if r.is_ok() && on && last.as_ref() != Some(&out) {
                    r = d.flush(&out, last.as_ref());
                }
                if r.is_ok() && shown_on != Some(on) {
                    r = d.power(on);
                }
                match r {
                    Ok(()) => {
                        shown_on = Some(on);
                        if on {
                            last = Some(out);
                        }
                    }
                    Err(e) => {
                        log::warn!("OLED write failed ({}); re-initialising", e);
                        ready = false;
                        retry_at = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            *sh.oled.lock().unwrap_or_else(|e| e.into_inner()) =
                OledInfo { present, awake: on, page: if shutdown { "power_off".into() } else { page } };
            *sh.frame.lock().unwrap_or_else(|e| e.into_inner()) = if cfg.oled.enable && present { Some(frame) } else { None };
        }
        // At exit: keep "POWER OFF" on screen while shutting down, otherwise
        // switch the panel off so that it never shows frozen readings.
        if let (Some(d), true) = (dev.as_mut(), ready) {
            if sh.shutting_down.load(Ordering::Relaxed) {
                let mut f = Frame::default();
                pages::power_off(&mut f);
                let _ = d.flush(&f, last.as_ref()).and_then(|_| d.power(true));
            } else {
                let _ = d.power(false);
            }
        }
    }
}
