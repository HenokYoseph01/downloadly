//! Retry decisions are local to a transfer. HTTP dates are converted once to
//! a duration, then both the wait and the displayed countdown use monotonic time.
use super::{Connections, Failure, Response, interrupt};
use reqwest::header::{DATE, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use std::io;
use std::time::{Duration, SystemTime};
use tokio::time::{Instant, sleep_until};

const MAX_SERVER_WAIT: u64 = 60;
const PROGRESS_WINDOW: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) enum Cause {
    Network,
    Http { status: u16, after: u64 },
}

impl Cause {
    pub fn limit(self) -> u32 {
        match self {
            Self::Network => 6,
            Self::Http { .. } => 3,
        }
    }

    pub fn delay(self, attempt: u32) -> u64 {
        let minimum = match self {
            Self::Network => 0,
            Self::Http { after, .. } => after,
        };
        minimum.max(1 << (attempt - 1))
    }
}

pub(super) fn http_failure(response: &Response, error: io::Error) -> Failure {
    let headers = response.headers();
    let after = match headers.get(RETRY_AFTER) {
        None => 0,
        Some(value) => {
            let delay = value.to_str().ok().and_then(|text| {
                if text.bytes().all(|b| b.is_ascii_digit()) {
                    return text.parse::<u64>().ok();
                }
                let deadline = httpdate::parse_http_date(text).ok()?;
                // Prefer the response's clock when the local clock is skewed.
                let now = headers
                    .get(DATE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|date| httpdate::parse_http_date(date).ok())
                    .unwrap_or_else(SystemTime::now);
                let wait = deadline.duration_since(now).unwrap_or_default();
                Some(wait.as_secs() + u64::from(wait.subsec_nanos() > 0))
            });
            match delay {
                Some(seconds @ 0..=MAX_SERVER_WAIT) => seconds,
                _ => {
                    return Failure::Stop(io::Error::other(format!(
                        "{error}. Retry-After is invalid or exceeds {MAX_SERVER_WAIT}s"
                    )));
                }
            }
        }
    };
    Failure::Retry(
        error,
        Cause::Http {
            status: response.status().as_u16(),
            after,
        },
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetryInfo {
    pub reason: String,
    pub attempt: u32,
    pub limit: u32,
    pub seconds: u64,
}

pub(super) struct Wait {
    deadline: Instant,
    cause: Cause,
    attempt: u32,
    shared: bool,
}

impl Connections {
    pub(super) fn record_wait(&self, deadline: Instant, cause: Cause, attempt: u32, shared: bool) {
        let mut waits = self.waits.lock().unwrap();
        let now = Instant::now();
        // A shared cooldown replaces only the preceding shared deadline.
        waits.retain(|w| w.deadline > now && !(shared && w.shared));
        waits.push(Wait {
            deadline,
            cause,
            attempt,
            shared,
        });
    }

    pub(crate) fn retry_info(&self) -> Option<RetryInfo> {
        let now = Instant::now();
        let waits = self.waits.lock().unwrap();
        // A server-wide cooldown blocks even workers with earlier wakeups.
        let wait = waits
            .iter()
            .filter(|w| w.deadline > now)
            .min_by_key(|w| (!w.shared, w.deadline))?;
        Some(RetryInfo {
            reason: match wait.cause {
                Cause::Network => "Network".into(),
                Cause::Http { status, .. } => format!("HTTP {status}"),
            },
            attempt: wait.attempt,
            limit: wait.cause.limit(),
            seconds: (wait.deadline - now).as_millis().div_ceil(1000).max(1) as u64,
        })
    }
}

pub(super) struct Budget {
    network: u32,
    http: u32,
    baseline: u64,
}

impl Budget {
    pub fn new(offset: u64) -> Self {
        Self {
            network: 0,
            http: 0,
            baseline: offset,
        }
    }

    pub async fn backoff(
        &mut self,
        failure: Failure,
        offset: u64,
        plan: &Connections,
    ) -> io::Result<()> {
        let (error, cause) = match failure {
            Failure::Stop(error) => return Err(error),
            Failure::Retry(error, cause) => (error, cause),
        };
        // Count only new progress. Replaying an identical prefix on a server
        // without resume support must never buy endless fresh attempts.
        if offset.saturating_sub(self.baseline) >= PROGRESS_WINDOW {
            *self = Self::new(offset);
        }
        // A server coming back online may still need a cooldown. Keep both
        // counts bounded even if the failure type alternates on every try.
        let used = match cause {
            Cause::Network => &mut self.network,
            Cause::Http { .. } => &mut self.http,
        };
        if *used >= cause.limit() {
            return Err(io::Error::other(format!(
                "{error}. Stopped after {used} retries"
            )));
        }
        *used += 1;
        let seconds = cause.delay(*used);
        let deadline = Instant::now() + Duration::from_secs(seconds);
        plan.record_wait(deadline, cause, *used, false);
        eprintln!("\n{error}. Retry {used}/{} in {seconds}s.", cause.limit());
        interrupt::wait(sleep_until(deadline)).await
    }
}
