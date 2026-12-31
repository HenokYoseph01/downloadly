use std::io::{self, IsTerminal};
use std::time::{Duration, Instant};

pub struct Progress {
    start: Instant,
    last: Duration,
    interactive: bool,
}

impl Progress {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            last: Duration::ZERO,
            interactive: io::stderr().is_terminal(),
        }
    }

    pub fn update(&mut self, bytes: u64, size: Option<u64>, offset: u64, finished: bool) {
        if !self.interactive {
            return;
        }
        if !finished && bytes == offset {
            self.start = Instant::now();
            self.last = Duration::ZERO;
            return;
        }
        let elapsed = self.start.elapsed();
        if finished || elapsed - self.last >= Duration::from_millis(250) {
            eprint!("\r\x1b[2K{}", line(bytes, size, offset, elapsed));
            self.last = elapsed;
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if !self.last.is_zero() {
            eprintln!();
        }
    }
}

pub fn line(bytes: u64, size: Option<u64>, offset: u64, elapsed: Duration) -> String {
    let rate = (bytes - offset) as f64 / elapsed.as_secs_f64().max(0.001);
    let speed = rate / 1_048_576.0;
    let Some(total) = size.filter(|&n| n > 0) else {
        return format!("{bytes} bytes received | {speed:.2} MiB/s average");
    };
    let percent = bytes as f64 / total as f64 * 100.0;
    let eta = if bytes == offset {
        "unknown".to_owned()
    } else {
        let seconds = (total.saturating_sub(bytes) as f64 / rate).ceil() as u64;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    };
    format!("{percent:.1}% | {bytes}/{total} bytes | {speed:.2} MiB/s average | ETA {eta}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_remaining_time_from_average_speed() {
        assert_eq!(
            line(1_048_576, Some(4_194_304), 0, Duration::from_secs(2)),
            "25.0% | 1048576/4194304 bytes | 0.50 MiB/s average | ETA 0:06"
        );
    }

    #[test]
    fn excludes_saved_bytes_from_speed_and_eta() {
        assert_eq!(
            line(
                3_145_728,
                Some(4_194_304),
                2_097_152,
                Duration::from_secs(2)
            ),
            "75.0% | 3145728/4194304 bytes | 0.50 MiB/s average | ETA 0:02"
        );
    }

    #[test]
    fn handles_unknown_and_empty_bodies() {
        assert_eq!(
            line(1_048_576, None, 0, Duration::from_millis(500)),
            "1048576 bytes received | 2.00 MiB/s average"
        );
        assert_eq!(
            line(0, Some(0), 0, Duration::ZERO),
            "0 bytes received | 0.00 MiB/s average"
        );
    }
}
