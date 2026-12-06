//! Outbound HTTP POST, for webhooks and the InfluxDB push.

use std::collections::BTreeMap;

/// POSTs `body` and fails on non-2xx answers. Always with a timeout.
#[cfg(feature = "notify")]
pub fn http_post(url: &str, headers: &BTreeMap<String, String>, content_type: &str, body: &[u8], timeout_secs: u64) -> Result<(), String> {
    // One agent for every request: it keeps connections for reuse. The
    // timeout is set per request.
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    let agent = AGENT.get_or_init(|| ureq::AgentBuilder::new().build());
    let mut req = agent
        .post(url)
        .timeout(std::time::Duration::from_secs(timeout_secs.max(1)))
        .set("Content-Type", content_type)
        .set("User-Agent", concat!("casebmc/", env!("CARGO_PKG_VERSION")));
    for (k, v) in headers {
        req = req.set(k, v);
    }
    match req.send_bytes(body) {
        Ok(_) => Ok(()),
        Err(ureq::Error::Status(code, r)) => {
            Err(format!("HTTP {}: {}", code, r.into_string().unwrap_or_default().chars().take(200).collect::<String>()))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Plain-HTTP fallback when built without TLS support.
#[cfg(not(feature = "notify"))]
pub fn http_post(url: &str, headers: &BTreeMap<String, String>, content_type: &str, body: &[u8], timeout_secs: u64) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::time::Duration;
    let rest = url.strip_prefix("http://").ok_or("only http:// URLs without the `notify` feature")?;
    let (hostport, path) = rest.split_once('/').map(|(h, p)| (h, format!("/{}", p))).unwrap_or((rest, "/".into()));
    let hp = if hostport.contains(':') { hostport.to_string() } else { format!("{}:80", hostport) };
    let addr = hp.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("cannot resolve host")?;
    let t = Duration::from_secs(timeout_secs.max(1));
    let mut s = TcpStream::connect_timeout(&addr, t).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(t)).ok();
    s.set_write_timeout(Some(t)).ok();
    let mut req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        path,
        hostport,
        content_type,
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{}: {}\r\n", k, v));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).and_then(|_| s.write_all(body)).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    let _ = s.take(512).read_to_string(&mut resp);
    let code: u16 = resp.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(format!("HTTP {}", code))
    }
}
