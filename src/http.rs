//! Optional HTTP API (off by default).
//!
//! - `GET /metrics`: Prometheus exposition (token unless `public_metrics`).
//! - `GET /api/v1/status`, `/api/v1/events`, `/api/v1/history`, `/api/v1/config`.
//! - `POST /api/v1/request`: any control request as JSON (same as the socket);
//!   changes need `allow_control = true`.
//! - `GET /`: the status page (`status_page = true`): readings, history charts
//!   and CSV, and with the token, settings and actions. Also used by the kiosk
//!   mode of the Pro Max screen. Status and history are public with it.
//!
//! Every request needs `Authorization: Bearer <token>` except the ones made
//! public above. A token in a header (not a cookie) also rules out CSRF.
//! `http.enable` and `http.listen` take effect at the next start; turning
//! `enable` off and reloading makes the listener answer 503 until then.
//!
//! tiny_http sets no read timeout on connections, so a slow client holds a
//! connection open; the listener is meant for localhost, or for a reverse
//! proxy that bounds requests.

use crate::daemon::Shared;
use crate::ipc::{Request, Response as IpcResponse};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;

/// Requests handled at once; more are turned away with 503.
const MAX_CLIENTS: usize = 16;
use tiny_http::{Header, Method, Request as HttpRequest, Response, Server};

pub fn run(sh: Arc<Shared>) {
    let cfg = sh.cfg();
    if !cfg.http.enable {
        return;
    }
    let server = match Server::http(&cfg.http.listen) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            log::error!("HTTP: cannot listen on {}: {}", cfg.http.listen, e);
            return;
        }
    };
    // `stop` unblocks the wait below. Checked after storing the server, so a
    // stop in between is not missed.
    *sh.http_server.lock().unwrap_or_else(|e| e.into_inner()) = Some(server.clone());
    // Validation makes `listen` an address.
    let loopback = cfg.http.listen.parse::<std::net::SocketAddr>().is_ok_and(|a| a.ip().is_loopback());
    log::info!("HTTP API on http://{}", cfg.http.listen);
    if !loopback {
        log::warn!("HTTP API listens beyond localhost ({}); keep the token secret and prefer a TLS reverse proxy", cfg.http.listen);
    }
    if token(&sh).is_none() {
        log::warn!("HTTP: no API token ({}); only public endpoints answer", cfg.http.token_file);
    }
    let slots = crate::sync::Slots::new(MAX_CLIENTS);
    while !sh.stopping() {
        match server.recv() {
            Ok(req) => {
                let Some(slot) = slots.take() else {
                    json(req, 503, &IpcResponse::err("busy"));
                    continue;
                };
                let sh = sh.clone();
                let _ = std::thread::Builder::new().name("http-client".into()).spawn(move || {
                    let _slot = slot;
                    handle(&sh, req);
                });
            }
            Err(_) if sh.stopping() => break,
            Err(e) => {
                log::warn!("HTTP: {}", e);
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Makes [`run`] return: wakes its wait for a request. Call after the stop
/// flag is set.
pub fn stop(sh: &Shared) {
    if let Some(s) = sh.http_server.lock().unwrap_or_else(|e| e.into_inner()).take() {
        s.unblock();
    }
}

fn token(sh: &Shared) -> Option<String> {
    let cfg = sh.cfg();
    crate::util::find_secret("api-token", Some(std::path::Path::new(&cfg.http.token_file))).filter(|t| t.len() >= 16)
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid header")
}

fn reply(req: HttpRequest, code: u16, ctype: &str, body: Vec<u8>) {
    let r = Response::from_data(body)
        .with_status_code(code)
        .with_header(header("Content-Type", ctype))
        .with_header(header("Cache-Control", "no-store"))
        .with_header(header("X-Content-Type-Options", "nosniff"))
        .with_header(header("Referrer-Policy", "no-referrer"))
        .with_header(header("Content-Security-Policy", "default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'"));
    let _ = req.respond(r);
}

fn json(req: HttpRequest, code: u16, r: &IpcResponse) {
    let body = serde_json::to_vec(r).unwrap_or_default();
    reply(req, code, "application/json", body);
}

fn query<'a>(url: &'a str, key: &str) -> Option<&'a str> {
    url.split_once('?')?.1.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (k == key).then_some(v)
    })
}

/// Pure routing decision, for tests.
#[derive(Debug, PartialEq)]
pub enum Route {
    Metrics,
    Page,
    Script,
    Get(Request),
    Post,
    NotFound,
    BadMethod,
}

pub fn route(method: &Method, url: &str) -> Route {
    let path = url.split('?').next().unwrap_or("");
    let num = |k: &str| query(url, k).and_then(|v| v.parse::<u64>().ok());
    match (method, path) {
        (Method::Get, "/metrics") => Route::Metrics,
        (Method::Get, "/") => Route::Page,
        (Method::Get, "/status.js") => Route::Script,
        (Method::Get, "/api/v1/status") => Route::Get(Request::Status),
        (Method::Get, "/api/v1/events") => Route::Get(Request::Events { n: num("n").map(|n| n as usize) }),
        (Method::Get, "/api/v1/history") => {
            Route::Get(Request::History { seconds: num("seconds"), points: num("points").map(|n| n as usize) })
        }
        (Method::Get, "/api/v1/config") => Route::Get(Request::ConfigGet { key: query(url, "key").map(|s| s.to_string()), origin: false }),
        (Method::Get, "/api/v1/oled") => Route::Get(Request::OledFrame),
        (Method::Post, "/api/v1/request") => Route::Post,
        (
            _,
            "/metrics" | "/" | "/status.js" | "/api/v1/status" | "/api/v1/events" | "/api/v1/history" | "/api/v1/config" | "/api/v1/oled"
            | "/api/v1/request",
        ) => Route::BadMethod,
        _ => Route::NotFound,
    }
}

fn handle(sh: &Shared, mut req: HttpRequest) {
    let cfg = sh.cfg();
    if !cfg.http.enable {
        return json(req, 503, &IpcResponse::err("the HTTP API is turned off (http.enable)"));
    }
    let authed = match token(sh) {
        Some(t) => req.headers().iter().any(|h| {
            h.field.equiv("Authorization")
                && h.value.as_str().strip_prefix("Bearer ").is_some_and(|v| crate::util::ct_eq(v.trim().as_bytes(), t.as_bytes()))
        }),
        None => false,
    };
    let unauthorized = IpcResponse::err("missing or wrong `Authorization: Bearer` token");
    match route(req.method(), req.url()) {
        Route::Metrics => {
            if !(authed || cfg.http.public_metrics) {
                return json(req, 401, &unauthorized);
            }
            let snap = sh.snap.read().unwrap_or_else(|e| e.into_inner()).clone();
            let fan = sh.fan.read().unwrap_or_else(|e| e.into_inner()).clone();
            let services = sh.services.read().unwrap_or_else(|e| e.into_inner()).clone();
            let ups = sh.ups.read().unwrap_or_else(|e| e.into_inner()).clone();
            let text = crate::metrics::render(sh.model.id, &snap, &fan, ups.as_ref(), &services);
            reply(req, 200, "text/plain; version=0.0.4", text.into_bytes());
        }
        Route::Page if cfg.http.status_page => reply(req, 200, "text/html; charset=utf-8", PAGE.as_bytes().to_vec()),
        Route::Script if cfg.http.status_page => reply(req, 200, "text/javascript", SCRIPT.as_bytes().to_vec()),
        // The status page shows the readings and their history without a token.
        Route::Get(r @ (Request::Status | Request::History { .. })) if authed || cfg.http.status_page => json(req, 200, &sh.handle(r)),
        Route::Get(r) => {
            if !authed {
                return json(req, 401, &unauthorized);
            }
            json(req, 200, &sh.handle(r))
        }
        Route::Post => {
            if !authed {
                return json(req, 401, &unauthorized);
            }
            let ctype_ok = req.headers().iter().any(|h| h.field.equiv("Content-Type") && h.value.as_str().starts_with("application/json"));
            if !ctype_ok {
                return json(req, 415, &IpcResponse::err("Content-Type must be application/json"));
            }
            let mut body = String::new();
            if req.as_reader().take(64 * 1024).read_to_string(&mut body).is_err() {
                return json(req, 400, &IpcResponse::err("unreadable body"));
            }
            match serde_json::from_str::<Request>(&body) {
                Ok(r) if r.is_control() && !cfg.http.allow_control => {
                    json(req, 403, &IpcResponse::err("control over HTTP is disabled (http.allow_control)"))
                }
                Ok(r) => {
                    // The kind only: a body can carry settings that are secret.
                    let kind = serde_json::to_value(&r).ok().and_then(|v| v.get("cmd").and_then(|c| c.as_str().map(String::from)));
                    log::info!("HTTP request: {}", kind.unwrap_or_default());
                    let resp = sh.handle(r);
                    json(req, if resp.ok { 200 } else { 400 }, &resp)
                }
                Err(e) => json(req, 400, &IpcResponse::err(format!("bad request: {}", e))),
            }
        }
        Route::BadMethod => json(req, 405, &IpcResponse::err("method not allowed")),
        _ => json(req, 404, &IpcResponse::err("not found")),
    }
}

const PAGE: &str = include_str!("www/index.html");
const SCRIPT: &str = include_str!("www/status.js");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes() {
        assert_eq!(route(&Method::Get, "/metrics"), Route::Metrics);
        assert!(matches!(
            route(&Method::Get, "/api/v1/history?seconds=60&points=10"),
            Route::Get(Request::History { seconds: Some(60), points: Some(10) })
        ));
        assert!(matches!(route(&Method::Get, "/api/v1/config?key=fan.up"), Route::Get(Request::ConfigGet { key: Some(_), .. })));
        assert_eq!(route(&Method::Post, "/api/v1/request"), Route::Post);
        assert_eq!(route(&Method::Delete, "/metrics"), Route::BadMethod);
        assert_eq!(route(&Method::Post, "/api/v1/oled"), Route::BadMethod);
        assert_eq!(route(&Method::Get, "/../etc/passwd"), Route::NotFound);
    }
}
