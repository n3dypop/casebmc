//! The control socket.

use super::*;

// ---------------------------------------------------------------------------
// Control socket

/// Creates the control socket. Done before the daemon reports ready, so a
/// start that cannot offer the socket fails visibly.
pub(crate) fn bind_socket(socket: &str) -> Result<UnixListener, String> {
    use std::os::unix::fs::FileTypeExt;
    let path = std::path::PathBuf::from(socket);
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        if !m.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket; not removing it", path.display()));
        }
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("{} is in use: is another casebmcd running?", path.display()));
        }
        let _ = std::fs::remove_file(&path);
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot listen on {}: {}", path.display(), e))?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660)).map_err(|e| format!("{}: {}", path.display(), e))?;
    }
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

pub(crate) fn socket_thread(sh: Arc<Shared>, listener: UnixListener) -> impl FnMut() + Send {
    let slots = crate::sync::Slots::new(16);
    move || {
        let path = std::path::PathBuf::from(&sh.socket);
        while !sh.stopping() {
            match listener.accept() {
                Ok((stream, _)) => {
                    let Some(slot) = slots.take() else {
                        let mut s = stream;
                        let _ = s.write_all(b"{\"ok\":false,\"error\":\"busy\"}\n");
                        continue;
                    };
                    let sh = sh.clone();
                    let _ = std::thread::Builder::new().name("client".into()).spawn(move || {
                        let _slot = slot;
                        serve_client(&sh, stream)
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let _ = crate::sync::poll_in(listener.as_raw_fd(), Duration::from_secs(300));
                }
                Err(e) => {
                    log::warn!("socket: {}", e);
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        let _ = std::fs::remove_file(&path);
    }
}

pub(crate) fn serve_client(sh: &Shared, stream: UnixStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let Ok(mut w) = stream.try_clone() else { return };
    let mut r = BufReader::new(stream);
    let mut line = String::new();
    // Each request is one line; 1 MiB is far more than any real request.
    while matches!(crate::util::read_line_bounded(&mut r, &mut line, 1 << 20), Ok(true)) {
        let resp = match serde_json::from_str::<Request>(line.trim()) {
            Ok(req) => sh.handle(req),
            Err(e) => Response::err(format!("bad request: {}", e)),
        };
        let mut out = serde_json::to_string(&resp).unwrap_or_else(|_| "{\"ok\":false}".into());
        out.push('\n');
        if w.write_all(out.as_bytes()).is_err() {
            return;
        }
    }
}
