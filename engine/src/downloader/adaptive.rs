//! One controller per range transfer. Measure useful bytes written to disk,
//! including the cost of opening requests and sharing the bandwidth limiter.
use std::time::Duration;
use tokio::time::Instant;

const SAMPLE: Duration = Duration::from_secs(1);
const TRIAL: Duration = Duration::from_secs(2);
const EARLY_SAMPLE: Duration = Duration::from_millis(250);
const FAST_TRIAL: Duration = Duration::from_millis(500);
const COOLDOWN: Duration = Duration::from_secs(8);
const MIB: u64 = 1024 * 1024;
const FAST_RATE: f64 = (8 * MIB) as f64;

// At 8 MiB/s even a short trial observes at least 4 MiB at the current
// rate. Give slower links more time to distinguish gains from jitter.
fn trial_duration(rate: f64) -> Duration {
    if rate >= FAST_RATE { FAST_TRIAL } else { TRIAL }
}

pub(super) struct Controller {
    pub maximum: usize,
    pub target: usize,
    last: Instant,
    bytes: u64,
    initial: bool,
    // Rate before the most recent one-slot increase.
    trial: Option<f64>,
    baseline: Option<f64>,
    slow: bool,
    hold_until: Instant,
}

impl Controller {
    pub fn maximum(limit: usize, size: u64, adaptive: bool) -> usize {
        // Do not make dozens of tiny requests to fill the user's ceiling.
        if adaptive {
            (size / MIB).clamp(1, limit as u64) as usize
        } else {
            limit
        }
    }

    pub fn new(limit: usize, size: u64, adaptive: bool) -> Self {
        let now = Instant::now();
        let maximum = Self::maximum(limit, size, adaptive);
        Self {
            maximum,
            target: if adaptive { maximum.min(2) } else { maximum },
            last: now,
            bytes: 0,
            initial: true,
            trial: None,
            baseline: None,
            slow: false,
            hold_until: now,
        }
    }

    pub fn deadline(&self) -> Instant {
        let interval = if self.initial {
            EARLY_SAMPLE
        } else {
            self.trial.map_or(SAMPLE, trial_duration)
        };
        self.last + interval
    }

    fn reduce(&mut self, target: usize, reason: &'static str) -> Option<&'static str> {
        self.trial = None;
        self.baseline = None;
        self.slow = false;
        self.hold_until = self.last + COOLDOWN;
        let changed = target != self.target;
        self.target = target;
        changed.then_some(reason)
    }

    // bytes counts this attempt only. Active requests above a reduced target
    // may finish normally, so wait for them to drain before another trial.
    pub fn sample(
        &mut self,
        bytes: u64,
        remaining: u64,
        active: usize,
        pressure: bool,
        cap: u64,
    ) -> Option<&'static str> {
        let now = Instant::now();
        let rate = (bytes - self.bytes) as f64 / (now - self.last).as_secs_f64();
        if self.initial {
            self.initial = false;
            // Retain the entire first second for slower links. An early
            // pressure signal must still prevent any new trials.
            if !pressure && now - self.last < SAMPLE && rate < FAST_RATE {
                return None;
            }
        }
        self.last = now;
        self.bytes = bytes;
        if pressure {
            // A sleeping range retains its slot and retry budget. With one
            // other request making progress, cutting two slots to one would
            // idle the healthy slot as soon as its current piece completes.
            // Freeze growth on the first such event, reduce on another.
            if self.target == 2 && active == 1 && rate > 0.0 && now >= self.hold_until {
                return self.reduce(2, "isolated retry");
            }
            return self.reduce(self.target.div_ceil(2), "slow response or retry");
        }
        if active != self.target {
            self.trial = None;
            self.baseline = None;
            self.slow = false;
            return None;
        }

        if let Some(previous) = self.trial.take() {
            if rate < previous * 1.10 {
                return self.reduce(self.target - 1, "little additional throughput");
            }
        }
        let baseline = self.baseline.unwrap_or(rate);
        if rate == 0.0 || rate < baseline * 0.7 {
            if self.slow {
                return self.reduce(self.target.div_ceil(2), "sustained slowdown");
            }
            self.slow = true;
            return None;
        }
        self.slow = false;
        self.baseline = Some((baseline + rate) / 2.0);
        if now < self.hold_until
            || self.target >= self.maximum
            || remaining < (self.target as u64 + 1) * MIB
            || remaining as f64 <= rate * trial_duration(rate).as_secs_f64()
            || (cap != 0 && rate >= cap as f64 * 0.9)
        {
            return None;
        }
        self.trial = Some(rate);
        self.target += 1;
        Some("testing one more connection")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::advance;

    #[tokio::test(start_paused = true)]
    async fn fast_transfers_probe_early_but_still_require_a_gain() {
        let mut c = Controller::new(8, 32 * MIB, true);
        assert_eq!(c.deadline(), Instant::now() + EARLY_SAMPLE);
        advance(EARLY_SAMPLE).await;
        c.sample(4 * MIB, 28 * MIB, 2, false, 0);
        assert_eq!(c.target, 3);
        assert_eq!(c.deadline(), Instant::now() + FAST_TRIAL);
        advance(FAST_TRIAL).await;
        c.sample(12 * MIB, 20 * MIB, 3, false, 0);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(20 * MIB, 12 * MIB, 2, false, 0);
        assert_eq!(c.target, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_start_preserves_the_whole_sample_and_longer_trial() {
        let mut c = Controller::new(8, 32 * MIB, true);
        let start = Instant::now();
        advance(EARLY_SAMPLE).await;
        c.sample(MIB, 31 * MIB, 2, false, 0);
        assert_eq!(c.target, 2);
        assert_eq!(c.deadline(), start + SAMPLE);
        advance(SAMPLE - EARLY_SAMPLE).await;
        c.sample(4 * MIB, 28 * MIB, 2, false, 0);
        assert_eq!(c.target, 3);
        assert_eq!(c.deadline(), Instant::now() + TRIAL);
    }

    #[tokio::test(start_paused = true)]
    async fn isolated_retry_keeps_healthy_slot_but_repeat_pressure_reduces() {
        let mut c = Controller::new(8, 64 * MIB, true);
        advance(EARLY_SAMPLE).await;
        c.sample(2 * MIB, 62 * MIB, 1, true, 0);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(14 * MIB, 50 * MIB, 2, false, 0);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(18 * MIB, 46 * MIB, 1, true, 0);
        assert_eq!(c.target, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn probes_growth_then_stops_on_a_plateau_and_respects_cooldown() {
        let mut c = Controller::new(8, 64 * MIB, true);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(MIB, 63 * MIB, 2, false, 0);
        assert_eq!(c.target, 3);
        advance(TRIAL).await;
        c.sample(4 * MIB, 60 * MIB, 3, false, 0);
        assert_eq!(c.target, 4);
        advance(TRIAL).await;
        c.sample(7 * MIB, 57 * MIB, 4, false, 0);
        assert_eq!(c.target, 3);
        advance(SAMPLE).await;
        c.sample(9 * MIB, 55 * MIB, 4, false, 0);
        assert_eq!(c.target, 3);
        advance(SAMPLE).await;
        c.sample(11 * MIB, 53 * MIB, 3, false, 0);
        assert_eq!(c.target, 3);
        advance(COOLDOWN).await;
        c.sample(27 * MIB, 37 * MIB, 3, false, 0);
        assert_eq!(c.target, 4);
    }

    #[tokio::test(start_paused = true)]
    async fn reduces_on_pressure_or_sustained_loss_and_never_grows_past_the_cap() {
        let mut c = Controller::new(3, 100 * MIB, true);
        advance(SAMPLE).await;
        c.sample(MIB, 99 * MIB, 2, false, 0);
        advance(TRIAL).await;
        c.sample(5 * MIB, 95 * MIB, 3, false, 0);
        assert_eq!(c.target, 3);
        advance(SAMPLE).await;
        c.sample(5 * MIB, 95 * MIB, 3, false, 0);
        assert_eq!(c.target, 3);
        advance(SAMPLE).await;
        c.sample(5 * MIB, 95 * MIB, 3, false, 0);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(6 * MIB, 94 * MIB, 2, true, 0);
        assert_eq!(c.target, 1);
        advance(COOLDOWN).await;
        c.sample(14 * MIB, 86 * MIB, 1, false, 0);
        assert_eq!(c.target, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn avoids_extra_requests_for_small_or_bandwidth_limited_downloads() {
        assert_eq!(Controller::new(8, 1000, true).maximum, 1);
        assert_eq!(Controller::new(8, 1000, false).target, 8);
        assert_eq!(Controller::new(1, 80 * MIB, true).target, 1);
        let mut c = Controller::new(8, 64 * MIB, true);
        advance(SAMPLE).await;
        c.sample(MIB, 63 * MIB, 2, false, MIB);
        assert_eq!(c.target, 2);
        advance(SAMPLE).await;
        c.sample(2 * MIB, MIB, 2, false, 0);
        assert_eq!(c.target, 2);
    }
}
