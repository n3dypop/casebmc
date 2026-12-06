//! Thread primitives: stopping and waking the daemon's threads, waiting on
//! a descriptor, and a limit on clients served at once.

use std::io;
use std::time::Duration;

/// Wakes the threads sleeping in [`sleep_unless`] when a stop is requested.
static STOP_WAKE: (std::sync::Mutex<()>, std::sync::Condvar) = (std::sync::Mutex::new(()), std::sync::Condvar::new());

/// Counts configuration changes, for [`sleep_until_change`].
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A pipe that becomes readable for good at a stop, so that threads blocked
/// in `poll` on a device return at once ([`poll_in`]).
static STOP_PIPE: std::sync::OnceLock<[libc::c_int; 2]> = std::sync::OnceLock::new();

fn stop_pipe() -> [libc::c_int; 2] {
    *STOP_PIPE.get_or_init(|| {
        let mut fds = [-1; 2];
        // SAFETY: fds has room for the two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            fds = [-1; 2];
        }
        fds
    })
}

/// Sets `stop` and wakes every thread in [`sleep_unless`] and [`poll_in`] at once.
pub fn request_stop(stop: &std::sync::atomic::AtomicBool) {
    let _g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    STOP_WAKE.1.notify_all();
    let w = stop_pipe()[1];
    if w >= 0 {
        // SAFETY: writes one byte from a valid buffer.
        unsafe { libc::write(w, b"x".as_ptr().cast(), 1) };
    }
}

/// Wakes the threads in [`sleep_until_change`]: the configuration changed.
pub fn notify_change() {
    let _g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    STOP_WAKE.1.notify_all();
}

/// Like [`sleep_unless`], but also returns (true) as soon as the
/// configuration changes. For threads that wait for a feature to be enabled.
pub fn sleep_until_change(stop: &std::sync::atomic::AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    let mut g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    let seen = CHANGES.load(std::sync::atomic::Ordering::SeqCst);
    loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline || CHANGES.load(std::sync::atomic::Ordering::SeqCst) != seen {
            return true;
        }
        g = STOP_WAKE.1.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits until `fd` is readable, `timeout` passes or a stop is requested.
/// Returns the `revents` of `fd`: 0 after a timeout, a stop or a signal.
pub fn poll_in(fd: libc::c_int, timeout: Duration) -> io::Result<libc::c_short> {
    let mut pfd =
        [libc::pollfd { fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: stop_pipe()[0], events: libc::POLLIN, revents: 0 }];
    // SAFETY: two valid pollfds (poll ignores a negative fd).
    let r = unsafe { libc::poll(pfd.as_mut_ptr(), 2, timeout.as_millis().min(i32::MAX as u128) as i32) };
    if r < 0 {
        let e = io::Error::last_os_error();
        return if e.kind() == io::ErrorKind::Interrupted { Ok(0) } else { Err(e) };
    }
    Ok(pfd[0].revents)
}

/// Sleeps for `total` unless a stop is requested with [`request_stop`]
/// (returns false then). Blocks without polling: an idle thread wakes once
/// per call, not every few milliseconds.
pub fn sleep_unless(stop: &std::sync::atomic::AtomicBool, total: Duration) -> bool {
    let deadline = std::time::Instant::now() + total;
    // The flag is checked under the lock request_stop takes, so a stop
    // between the check and the wait is never missed.
    let mut g = STOP_WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return true;
        }
        g = STOP_WAKE.1.wait_timeout(g, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// A limit on how many clients a listener serves at once.
#[derive(Clone)]
pub struct Slots(std::sync::Arc<std::sync::atomic::AtomicUsize>, usize);

/// Held while a client is served; frees its slot when dropped.
pub struct Slot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Slots {
    pub fn new(max: usize) -> Slots {
        Slots(Default::default(), max)
    }

    pub fn take(&self) -> Option<Slot> {
        use std::sync::atomic::Ordering;
        if self.0.fetch_add(1, Ordering::SeqCst) >= self.1 {
            self.0.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Slot(self.0.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_wakes_sleepers() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let stop = Arc::new(AtomicBool::new(false));
        assert!(sleep_unless(&stop, Duration::from_millis(5)));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let r = sleep_unless(&s2, Duration::from_secs(30));
            (r, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        request_stop(&stop);
        let (r, took) = t.join().unwrap();
        assert!(!r);
        assert!(took < Duration::from_secs(5));
    }

    #[test]
    fn change_wakes_waiters() {
        use std::sync::atomic::AtomicBool;
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let t = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            let r = sleep_until_change(&s2, Duration::from_secs(30));
            (r, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(50));
        notify_change();
        let (r, took) = t.join().unwrap();
        assert!(r);
        assert!(took < Duration::from_secs(5));
    }
}
