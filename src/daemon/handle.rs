//! The control requests (socket and HTTP API) and the status they report.

use super::*;

impl Shared {
    pub fn status(&self) -> serde_json::Value {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let oled = self.oled.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let test = self.power_test.lock().unwrap_or_else(|e| e.into_inner()).clone();
        json!({
            "version": crate::VERSION,
            "hostname": crate::util::hostname(),
            "model": { "id": self.model.id, "name": self.model.name, "features": self.model.features },
            "model_note": self.model_note,
            "simulate": self.simulate,
            "daemon_uptime": self.started.elapsed().as_secs(),
            "temperature_unit": cfg.temperature_unit,
            "system": &*snap,
            "fan": fan,
            "ups": ups,
            "ups_backend": *self.ups_backend.read().unwrap_or_else(|e| e.into_inner()),
            "power_test": test,
            "oled": oled,
            "services": &*self.services.read().unwrap_or_else(|e| e.into_inner()).clone(),
            "rgb": {
                "enabled": cfg.rgb.enable && self.rgb_on.load(Ordering::Relaxed),
                "style": cfg.rgb.style,
                "color": cfg.rgb.color,
                "brightness": cfg.rgb.brightness,
                "gamma": cfg.rgb.gamma,
                "sent": self.rgb_frame.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|c| c.hex()).collect::<Vec<_>>(),
            },
            "shutting_down": self.shutting_down.load(Ordering::Relaxed),
        })
    }

    /// Draws an OLED page (built-in or custom) with the current readings.
    pub(crate) fn draw_oled(&self, f: &mut Frame, page: &str, host: &str, scroll: usize, blink: bool, assets: &mut custom::Assets) {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let services = self.services.read().unwrap_or_else(|e| e.into_inner()).clone();
        let user = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let v = pages::View {
            snap: &snap,
            fan: &fan,
            ups: ups.as_ref(),
            unit: cfg.temperature_unit,
            show_ipv6: cfg.oled.show_ipv6,
            hostname: host,
            services: &services,
        };
        let mut extra = assets.extra(&cfg, &user);
        custom::draw_page(f, page, &v, scroll, blink, &mut extra);
    }

    /// The variables custom OLED pages can use, as `{name}` shows them.
    pub(crate) fn oled_variables(&self) -> BTreeMap<String, String> {
        let cfg = self.cfg();
        let snap = self.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
        let fan = self.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
        let ups = self.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
        let user = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let services = self.services.read().unwrap_or_else(|e| e.into_inner()).clone();
        let host = crate::util::hostname();
        let v = pages::View {
            snap: &snap,
            fan: &fan,
            ups: ups.as_ref(),
            unit: cfg.temperature_unit,
            show_ipv6: cfg.oled.show_ipv6,
            hostname: &host,
            services: &services,
        };
        custom::variables(&v, &user, true).iter().map(|(k, v)| (k.clone(), custom::plain(v))).collect()
    }

    /// Handles one control request (Unix socket and HTTP API).
    pub fn handle(&self, req: Request) -> Response {
        match req {
            Request::Ping => Response::ok("pong"),
            Request::Status => Response::ok(self.status()),
            Request::ConfigGet { key, origin } => {
                let v = config::redacted_json(&self.cfg());
                match key {
                    None => Response::ok(v),
                    Some(k) => match v.pointer(&format!("/{}", k.replace('.', "/"))) {
                        Some(x) if origin => {
                            let layers = self.layers.lock().unwrap_or_else(|e| e.into_inner());
                            let state = self.paths.state.display().to_string();
                            let set_in = layers.origins(&k, self.model.id, self.model.defaults, &state);
                            Response::ok(serde_json::json!({ "value": x, "set_in": set_in }))
                        }
                        Some(x) => Response::ok(x.clone()),
                        None => Response::err(format!("no setting `{}`", k)),
                    },
                }
            }
            Request::ConfigSet { key, value } => {
                if config::file_only_key(&key) {
                    return Response::err(format!(
                        "`{}` can only be changed in the config file (sockets, secrets, where they are sent and paths read)",
                        key
                    ));
                }
                let r = self.change_config(|l| config::set_path(&mut l.state, &key, config::parse_value(&value)), true);
                match r {
                    Ok(()) => {
                        log::info!("config: {} changed", key);
                        Response::ok(json!({ "restart_needed": config::restart_needed(&key) }))
                    }
                    Err(e) => Response::err(e),
                }
            }
            Request::ConfigUnset { key } => {
                let r = self.change_config(
                    |l| if config::unset_path(&mut l.state, &key) { Ok(()) } else { Err(format!("`{}` has no runtime value", key)) },
                    true,
                );
                match r {
                    Ok(()) => {
                        log::info!("config: {} unset", key);
                        Response::ok(json!({ "restart_needed": config::restart_needed(&key) }))
                    }
                    Err(e) => Response::err(e),
                }
            }
            Request::ConfigReload => match self.reload() {
                Ok(restart) => Response::ok(json!({ "restart_needed": restart })),
                Err(e) => Response::err(e),
            },
            Request::Action { action } => match Action::parse(&action) {
                Some(a) => {
                    let _ = self.dispatch_tx.send(Dispatch::Action(a, "requested through the API".into()));
                    Response::done()
                }
                None => Response::err(format!("unknown action `{}` ({})", action, Action::NAMES.join(", "))),
            },
            Request::Events { n } => {
                let ev = self.events.lock().unwrap_or_else(|e| e.into_inner()).recent(n.unwrap_or(50).min(500));
                Response::ok(ev)
            }
            Request::History { seconds, points } => {
                let since = unix_secs().saturating_sub(seconds.unwrap_or(3600));
                // Averaged down to at most 20,000 points (0 too): an answer
                // stays within what the clients read (a few MB).
                let max = match points.unwrap_or(0) {
                    0 => 20_000,
                    n => n.min(20_000),
                };
                let h = self.history.lock().unwrap_or_else(|e| e.into_inner()).query(since, max);
                Response::ok(h)
            }
            Request::HistoryClear => {
                self.history.lock().unwrap_or_else(|e| e.into_inner()).clear();
                Response::done()
            }
            Request::OledFrame => {
                let info = self.oled.lock().unwrap_or_else(|e| e.into_inner()).clone();
                let frame = self.frame.lock().unwrap_or_else(|e| e.into_inner()).clone();
                match frame {
                    Some(f) => Response::ok(json!({ "awake": info.awake, "page": info.page, "ascii": f.to_ascii() })),
                    None => Response::err("no OLED frame (no display, or the display is disabled)"),
                }
            }
            Request::OledPreview { page } => {
                let cfg = self.cfg();
                if !config::OLED_PAGES.contains(&page.as_str()) && !cfg.oled.custom.contains_key(&page) {
                    let mut all: Vec<&str> = config::OLED_PAGES.to_vec();
                    all.extend(cfg.oled.custom.keys().map(|k| k.as_str()));
                    return Response::err(format!("unknown page `{}` ({})", page, all.join(", ")));
                }
                let mut f = Frame::default();
                let mut assets = custom::Assets::new(custom::image_dir(&self.paths.config));
                self.draw_oled(&mut f, &page, &crate::util::hostname(), 0, true, &mut assets);
                Response::ok(json!({ "page": page, "ascii": f.to_ascii() }))
            }
            Request::OledVars => Response::ok(self.oled_variables()),
            Request::OledVar { name, value } => {
                if !config::is_simple_name(&name) {
                    return Response::err("variable names are 1-32 of a-z, 0-9 and _");
                }
                let mut vars = self.oled_vars.lock().unwrap_or_else(|e| e.into_inner());
                match value {
                    Some(v) => {
                        if v.chars().count() > 128 {
                            return Response::err("values are at most 128 characters");
                        }
                        if !vars.contains_key(&name) && vars.len() >= 64 {
                            return Response::err("at most 64 variables");
                        }
                        vars.insert(name, v);
                    }
                    None => {
                        vars.remove(&name);
                    }
                }
                drop(vars);
                self.ui(UiCmd::Refresh);
                Response::done()
            }
            Request::UpsBuzz { event } => {
                if self.ups_backend.read().unwrap_or_else(|e| e.into_inner()).is_none() {
                    return Response::err("no UPS board");
                }
                let cfg = self.cfg();
                let seq = if config::UPS_BUZZ_EVENTS.contains(&event.as_str()) {
                    ups::sequence_for(&cfg.ups, &event)
                } else if let Some(s) = ups::parse_sequence(&event) {
                    s
                } else {
                    return Response::err(format!("expected an event ({}) or `freq,ms;freq,ms`", config::UPS_BUZZ_EVENTS.join(", ")));
                };
                let _ = self.ups_tx.send(UpsCmd::Play(seq));
                Response::done()
            }
            Request::UpsTest { seconds } => {
                let (tx, rx) = mpsc::channel();
                if self.ups_tx.send(UpsCmd::StartTest(seconds, tx)).is_err() {
                    return Response::err("no UPS board");
                }
                match rx.recv_timeout(Duration::from_secs(10)) {
                    Ok(Ok(())) => Response::ok(json!({ "started": true, "seconds": seconds })),
                    Ok(Err(e)) => Response::err(e),
                    Err(_) => Response::err("no UPS board, or the UPS thread did not answer"),
                }
            }
            Request::UpsTestStatus => Response::ok(self.power_test.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Request::NotifyTest => {
                let cfg = self.cfg();
                let mut m = self.message("test", "sent by `casebmc notify test`");
                m.force = true;
                let (tx, rx) = mpsc::channel();
                if self.notify_tx.try_send((m, Some(tx))).is_err() {
                    return Response::err("the notification queue is full");
                }
                let wait = cfg.notify.email.timeout_secs + cfg.notify.webhook.timeout_secs + 10;
                match rx.recv_timeout(Duration::from_secs(wait)) {
                    Ok(r) => Response::ok(r),
                    Err(_) => Response::err("timed out waiting for the notification thread"),
                }
            }
        }
    }
}
