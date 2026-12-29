use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub fn install() -> io::Result<()> {
    // SAFETY: this process-lifetime C handler only sets a lock-free atomic flag.
    if unsafe {
        libc::signal(
            libc::SIGINT,
            on_interrupt as *const () as libc::sighandler_t,
        )
    } == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn check() -> io::Result<()> {
    if INTERRUPTED.load(Ordering::Relaxed) {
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
            while !INTERRUPTED.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => Err(io::Error::new(io::ErrorKind::Interrupted, "download interrupted")),
        result = operation => Ok(result),
    }
}
