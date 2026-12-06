//! The UPS board.

use crate::daemon::*;

/// Owns the UPS backend; restores external power if a test is running when
/// it is dropped (stop, error or panic).
struct UpsHandle {
    b: Backend,
    testing: bool,
    info: ups::BoardInfo,
    /// When `info` was read (None: read it on the next pass).
    info_read: Option<Instant>,
}

impl Drop for UpsHandle {
    fn drop(&mut self) {
        if self.testing {
            for _ in 0..5 {
                if self.b.set_vbus(true).is_ok() {
                    log::warn!("power-failure test interrupted; external power reconnected");
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            log::error!("could not reconnect external power after the test; check the UPS board");
        }
    }
}

/// Reconnects the external input and records the end of a power-failure
/// test. While the input stays disconnected `testing` stays set, so the UPS
/// loop tries again on its next pass (and the drop handler at the end).
fn end_power_test(h: &mut UpsHandle, sh: &Shared, cfg: &crate::config::UpsConfig, s: Option<&UpsStatus>, note: &str) {
    let restored = (0..5).any(|_| h.b.set_vbus(true).is_ok());
    let was_cut = h.testing;
    h.testing = !restored;
    let mut guard = sh.power_test.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_mut() {
        Some(t) if !t.finished => {
            let note = if restored { note.to_string() } else { format!("{}, INPUT NOT RECONNECTED (retrying)", note) };
            match s {
                Some(s) => t.finish(s, cfg, &note),
                None => t.abort(&note),
            }
            log::warn!("{}", t.result.clone().unwrap_or_default());
        }
        _ if restored && was_cut => log::warn!("power-failure test: external power reconnected"),
        _ => {}
    }
}

fn describe_ups(s: &UpsStatus) -> String {
    format!(
        "battery {}% {:.2} V, input {:.2} V{}",
        s.percent,
        s.battery_mv as f64 / 1000.0,
        s.input_mv as f64 / 1000.0,
        s.runtime_secs.map(|r| format!(", about {} min left", r / 60)).unwrap_or_default()
    )
}

pub(crate) fn ups_thread(sh: Arc<Shared>, rx: Receiver<UpsCmd>) -> impl FnMut() + Send {
    move || {
        if !sh.model.features.ups {
            // Refuse UPS commands on models without a UPS.
            loop {
                // A stop sends ApplySettings to wake this.
                match rx.recv_timeout(Duration::from_secs(300)) {
                    Ok(UpsCmd::StartTest(_, r)) => {
                        let _ = r.send(Err("this model has no UPS".into()));
                    }
                    Ok(_) | Err(RecvTimeoutError::Timeout) if !sh.stopping() => {}
                    _ => return,
                }
            }
        }
        // "Not found" is logged once per outage of the board, not every try.
        let mut missing_logged = false;
        while !sh.stopping() {
            let cfg = sh.cfg();
            let opened_with = (cfg.ups.backend, cfg.ups.i2c_address, cfg.hardware.i2c_bus);
            match Backend::open(&cfg.ups, cfg.hardware.i2c_bus, sh.simulate) {
                Ok(b) => {
                    if std::mem::take(&mut missing_logged) {
                        log::info!("UPS board found");
                    }
                    let mut h = UpsHandle { b, testing: false, info: Default::default(), info_read: None };
                    run_ups(&sh, &rx, &mut h, opened_with);
                    *sh.ups_backend.write().unwrap_or_else(|e| e.into_inner()) = None;
                    *sh.ups.write().unwrap_or_else(|e| e.into_inner()) = None;
                }
                Err(e) => {
                    if !std::mem::replace(&mut missing_logged, true) {
                        if cfg.ups.backend == config::UpsBackend::Off {
                            log::info!("UPS board not used: {}", e);
                        } else {
                            log::warn!("UPS board not found: {}; looking again every 30 s", e);
                        }
                    } else {
                        log::debug!("UPS board not found: {}", e);
                    }
                    while let Ok(c) = rx.try_recv() {
                        if let UpsCmd::StartTest(_, r) = c {
                            let _ = r.send(Err("UPS board not found".into()));
                        }
                    }
                    // A change of ups.backend or ups.i2c_address tries at once.
                    if !crate::sync::sleep_until_change(&sh.stop, Duration::from_secs(30)) {
                        return;
                    }
                }
            }
        }
    }
}

/// Reads the board once a second until the daemon stops, the board stops
/// answering or the settings it was opened with change. Dropping the handle
/// afterwards reconnects the input if a power-failure test was running.
fn run_ups(sh: &Shared, rx: &Receiver<UpsCmd>, h: &mut UpsHandle, opened_with: (config::UpsBackend, u16, u32)) {
    /// Consecutive failed readings before the board is opened again.
    const REOPEN_AFTER: u32 = 10;
    log::info!("UPS: {} backend", h.b.name());
    *sh.ups_backend.write().unwrap_or_else(|e| e.into_inner()) = Some(h.b.name());
    sh.ups_plays_events.store(h.b.plays_events_itself(), Ordering::Relaxed);
    let mut applied: Option<(u8, u8, u8)> = None;
    let mut mon = Monitor::new();
    let mut errors = 0u32;
    while !sh.stopping() {
        let cfg = sh.cfg();
        if (cfg.ups.backend, cfg.ups.i2c_address, cfg.hardware.i2c_bus) != opened_with && !h.testing {
            log::info!("UPS settings changed; opening the board again");
            return;
        }
        while let Ok(c) = rx.try_recv() {
            match c {
                UpsCmd::Play(seq) => {
                    if let Err(e) = h.b.play(&seq) {
                        log::warn!("buzzer: {}", e);
                    }
                }
                UpsCmd::ApplySettings => applied = None,
                UpsCmd::StartTest(secs, reply) => {
                    let cur = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                    let r = match (&cur, h.testing) {
                        (_, true) => Err("a test is already running".to_string()),
                        (None, _) => Err("no UPS reading yet".to_string()),
                        (Some(s), false) => PowerTest::check_start(s, secs, &cfg.ups).and_then(|_| {
                            // Armed before the cut: a lost acknowledgement can
                            // leave the input off, and the loop must restore it.
                            *sh.power_test.lock().unwrap_or_else(|e| e.into_inner()) = Some(PowerTest::new(s, secs));
                            h.testing = true;
                            if let Err(e) = h.b.set_vbus(false) {
                                end_power_test(h, sh, &cfg.ups, Some(s), "test not started");
                                return Err(format!("cannot disconnect the input: {}", e));
                            }
                            log::warn!("power-failure test started for {} s", secs);
                            Ok(())
                        }),
                    };
                    let _ = reply.send(r);
                }
            }
        }
        let want = (cfg.ups.shutdown_percentage, cfg.ups.buzzer_volume, ups::buzz_mask(&cfg.ups.buzz_on));
        if applied != Some(want) {
            // Written at every start: the driver resets the threshold on load.
            let r = h.b.set_shutdown_percentage(want.0).and_then(|_| h.b.set_buzzer(want.1, want.2));
            match r {
                Ok(()) => {
                    applied = Some(want);
                    h.info_read = None; // show the threshold the board now holds
                }
                Err(e) => log::warn!("UPS settings: {}", e),
            }
        }
        if h.testing {
            // Ends on time even when readings fail, and stops early
            // without readings rather than run the battery blind.
            let overdue = sh.power_test.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_none_or(|t| t.overdue());
            if overdue || errors >= 3 {
                let last = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
                let note = if overdue { "test finished" } else { "test aborted: no UPS readings" };
                end_power_test(h, sh, &cfg.ups, last.as_ref(), note);
            }
        }
        if h.info_read.is_none_or(|t| t.elapsed() >= Duration::from_secs(60)) {
            h.info = h.b.board_info();
            h.info_read = Some(Instant::now());
        }
        match h.b.read(&cfg.ups, &h.info) {
            Ok(s) => {
                if errors >= 5 {
                    log::info!("UPS readings back");
                }
                errors = 0;
                let request = h.b.shutdown_request().unwrap_or(0);
                match h.b.take_button() {
                    Ok(0) | Err(_) => {}
                    Ok(code) => {
                        if let Some(g) = Gesture::from_board_code(code) {
                            sh.emit(g.event_name(), "UPS board button");
                        }
                    }
                }
                if h.testing {
                    let done = sh
                        .power_test
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_mut()
                        .is_some_and(|t| !t.finished && t.sample(&s, &cfg.ups));
                    if done {
                        end_power_test(h, sh, &cfg.ups, Some(&s), "test finished");
                    }
                } else {
                    for e in mon.update(&s, request, &cfg.ups, Instant::now()) {
                        sh.emit(e, describe_ups(&s));
                    }
                }
                *sh.ups.write().unwrap_or_else(|e| e.into_inner()) = Some(s);
            }
            Err(e) => {
                errors += 1;
                if errors == 5 {
                    log::error!("UPS readings failing: {}", e);
                    *sh.ups.write().unwrap_or_else(|e| e.into_inner()) = None;
                }
                if errors >= REOPEN_AFTER && !h.testing {
                    log::warn!("UPS board not answering; opening it again");
                    return;
                }
            }
        }
        sleep_unless(&sh.stop, Duration::from_secs(1));
    }
}
