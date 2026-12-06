//! The control protocol: one JSON request per line, one JSON response per
//! line, over the Unix socket (CLI) and the HTTP API (same handlers).

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    ConfigGet {
        key: Option<String>,
        /// Also say which layers set the key.
        #[serde(default)]
        origin: bool,
    },
    ConfigSet {
        key: String,
        value: String,
    },
    ConfigUnset {
        key: String,
    },
    ConfigReload,
    Action {
        action: String,
    },
    Events {
        n: Option<usize>,
    },
    History {
        seconds: Option<u64>,
        points: Option<usize>,
    },
    HistoryClear,
    OledFrame,
    /// Draws any page now, shown or not.
    OledPreview {
        page: String,
    },
    /// The variables custom pages can use.
    OledVars,
    /// Sets (`value`) or clears a `user.NAME` variable.
    OledVar {
        name: String,
        value: Option<String>,
    },
    UpsBuzz {
        event: String,
    },
    UpsTest {
        seconds: u64,
    },
    UpsTestStatus,
    NotifyTest,
}

impl Request {
    /// Whether the request changes something (needs control rights over HTTP).
    pub fn is_control(&self) -> bool {
        !matches!(
            self,
            Request::Ping
                | Request::Status
                | Request::ConfigGet { .. }
                | Request::Events { .. }
                | Request::History { .. }
                | Request::OledFrame
                | Request::OledPreview { .. }
                | Request::OledVars
                | Request::UpsTestStatus
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(data: impl Serialize) -> Response {
        Response { ok: true, data: Some(serde_json::to_value(data).unwrap_or_default()), error: None }
    }

    pub fn done() -> Response {
        Response { ok: true, data: None, error: None }
    }

    pub fn err(e: impl Into<String>) -> Response {
        Response { ok: false, data: None, error: Some(e.into()) }
    }
}

/// Client side: sends one request and waits for the answer.
pub fn call(socket: &str, req: &Request, timeout: Duration) -> Result<Response, String> {
    let mut s = UnixStream::connect(socket).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            format!("casebmcd is not running ({}: {})", socket, e)
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("no access to {} (run with sudo or join the casebmc group)", socket)
        }
        _ => format!("{}: {}", socket, e),
    })?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(Duration::from_secs(5))).ok();
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    BufReader::new(s.take(16 << 20)).read_line(&mut answer).map_err(|e| e.to_string())?;
    serde_json::from_str(&answer).map_err(|e| format!("bad answer from casebmcd: {}", e))
}
