//! Events to actions and notifications.

use crate::daemon::*;

pub(crate) fn dispatch_thread(sh: Arc<Shared>, rx: Receiver<Dispatch>) -> impl FnMut() + Send {
    move || loop {
        let msg = match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(Dispatch::Wake) => {
                if sh.stopping() {
                    return;
                }
                continue;
            }
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => {
                if sh.stopping() {
                    return;
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let cfg = sh.cfg();
        match msg {
            Dispatch::Event(e) => {
                if e.name.starts_with("button.") || e.name == "vibration" {
                    log::debug!("event {} {}", e.name, e.detail);
                } else {
                    log::warn!("event {}{}{}", e.name, if e.detail.is_empty() { "" } else { ": " }, e.detail);
                }
                sh.events.lock().unwrap_or_else(|e| e.into_inner()).push(e.clone());
                let nn = e.notify_name().to_string();
                if e.name.starts_with("ups.") && sh.ups_plays_events.load(Ordering::Relaxed) && cfg.ups.buzz_on.contains(&nn) {
                    let _ = sh.ups_tx.send(UpsCmd::Play(ups::sequence_for(&cfg.ups, &nn)));
                }
                let action = cfg.events.get(&e.name).copied().unwrap_or(Action::None);
                // The message (with every reading) is built only for events
                // that are notified through an enabled channel.
                let n = &cfg.notify;
                let notified = n.events.contains(&nn) && (n.email.enable || n.webhook.enable);
                let reply = if !notified {
                    None
                } else if action.is_power() {
                    // Wait for this notice before powering off.
                    let (tx, rx) = mpsc::channel();
                    let _ = sh.notify_tx.try_send((sh.message(&nn, &e.detail), Some(tx)));
                    Some(rx)
                } else {
                    let _ = sh.notify_tx.try_send((sh.message(&nn, &e.detail), None));
                    None
                };
                let power = action.is_power();
                run_action(&sh, action, format!("{} {}", e.name, e.detail).trim(), reply);
                // A gesture that ends without a power action takes down the
                // "POWER OFF" screen a long press may have put up.
                if e.name.starts_with("button.") && e.name.ends_with("_released") && !power && !sh.shutting_down.load(Ordering::SeqCst) {
                    sh.ui(UiCmd::CancelShutdown);
                }
            }
            Dispatch::Action(a, why) => run_action(&sh, a, &why, None),
            Dispatch::Wake => {}
        }
    }
}
