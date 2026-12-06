//! Actions: what an event or a request makes happen, powering off included.

use super::*;

pub(crate) fn run_action(sh: &Arc<Shared>, a: Action, why: &str, notified: Option<Receiver<Vec<String>>>) {
    match a {
        Action::None => {}
        Action::OledWake => sh.ui(UiCmd::Wake),
        Action::OledWakeNext => sh.ui(UiCmd::WakeNext),
        Action::OledNext => sh.ui(UiCmd::Next),
        Action::OledPrev => sh.ui(UiCmd::Prev),
        Action::OledShowShutdown => sh.ui(UiCmd::ShowShutdown),
        Action::OledOff => sh.ui(UiCmd::Off),
        Action::OledToggle => sh.ui(UiCmd::Toggle),
        Action::OledShowServices => match visible_pages(&sh.cfg(), sh.model).iter().position(|p| p == "services") {
            Some(i) => sh.ui(UiCmd::Goto(i)),
            None => sh.ui(UiCmd::Wake),
        },
        Action::RgbToggle => {
            sh.rgb_on.fetch_xor(true, Ordering::Relaxed);
            crate::sync::notify_change(); // wakes the LED thread
        }
        Action::Shutdown | Action::ShutdownCritical | Action::Reboot => power_action(sh, a, why, notified),
    }
}

pub(crate) fn power_action(sh: &Arc<Shared>, a: Action, why: &str, notified: Option<Receiver<Vec<String>>>) {
    let critical = a == Action::ShutdownCritical;
    if sh.shutting_down.swap(true, Ordering::SeqCst) {
        // A normal request already pending can still be refused by an
        // inhibitor; a critical one must not be lost behind it.
        if !critical || sh.critical_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        log::warn!("critical shutdown takes over the pending power action");
    } else if critical {
        sh.critical_pending.store(true, Ordering::SeqCst);
    }
    let cfg = sh.cfg();
    sh.ui(UiCmd::ShowShutdown);
    let notified = notified.or_else(|| {
        if a == Action::Reboot || !cfg.notify.events.iter().any(|e| e == "shutdown") {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let _ = sh.notify_tx.try_send((sh.message("shutdown", why), Some(tx)));
        Some(rx)
    });
    let sh = sh.clone();
    let why = why.to_string();
    let _ = std::thread::Builder::new().name("power".into()).spawn(move || {
        let started = Instant::now();
        if let Some(rx) = notified {
            let _ = rx.recv_timeout(Duration::from_secs(if critical { 10 } else { 20 }));
        }
        let delay = Duration::from_secs(cfg.power.shutdown_delay).saturating_sub(started.elapsed());
        std::thread::sleep(delay);
        let kind = if a == Action::Reboot { crate::power::Kind::Reboot } else { crate::power::Kind::PowerOff };
        let ignore = critical || !cfg.power.respect_inhibitors;
        let dry = cfg.power.dry_run || sh.simulate;
        match crate::power::request(kind, ignore, &why, dry) {
            Ok(()) if !dry => {}
            Ok(()) => {
                log::warn!("dry run: not powering off");
                std::thread::sleep(Duration::from_secs(3));
                power_done(&sh, critical);
            }
            Err(e) => {
                log::error!("power off refused: {}", e);
                sh.events.lock().unwrap_or_else(|e| e.into_inner()).push(Event::new("power_refused", e));
                power_done(&sh, critical);
            }
        }
    });
}

/// A power request ended without powering off.
pub(crate) fn power_done(sh: &Shared, critical: bool) {
    if critical {
        sh.critical_pending.store(false, Ordering::SeqCst);
    } else if sh.critical_pending.load(Ordering::SeqCst) {
        // The critical request that took over is still running.
        return;
    }
    sh.shutting_down.store(false, Ordering::SeqCst);
    sh.ui(UiCmd::CancelShutdown);
}
