use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

tokio::task_local! {
    pub(crate) static JOB_STOP: std::cell::Cell<bool>;
}

fn stopped() -> bool {
    INTERRUPTED.load(Ordering::Relaxed) || JOB_STOP.try_with(std::cell::Cell::get).unwrap_or(false)
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn install() -> io::Result<()> {
    handle(libc::SIGINT)?;
    handle(libc::SIGTERM)
}

fn handle(signal: libc::c_int) -> io::Result<()> {
    // SAFETY: this process-lifetime C handler only sets a lock-free atomic flag.
    if unsafe { libc::signal(signal, on_interrupt as *const () as libc::sighandler_t) }
        == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn check() -> io::Result<()> {
    if stopped() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "download interrupted",
        ));
    }
    Ok(())
}

// Only cancel network waits and backoff. Keep disk writes and cleanup intact.
pub async fn wait<T>(operation: impl Future<Output = T>) -> io::Result<T> {
    tokio::select! {
        biased;
        _ = async {
            while !stopped() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => Err(io::Error::new(io::ErrorKind::Interrupted, "download interrupted")),
        result = operation => Ok(result),
    }
}
