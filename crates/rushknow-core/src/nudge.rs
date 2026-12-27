use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::preset::PresetConfig;

const MAX_BACKOFF_SECS: f64 = 60.0;
const MIN_JITTERED_INTERVAL_SECS: f64 = 1.0;
const DEFAULT_MAX_NUDGES: u32 = 4;
pub const DEFAULT_SEED: u64 = 0x5255_5348_4B4E_4F57;

/// Escalating tone used for subtle pre-alerts and spoken nudges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NudgeTone {
    PreAlert,
    CheckIn,
    ThinkingWindowEnded,
    Insistent,
}

/// Emitted when a nudge should be played to the learner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NudgeEvent {
    pub tone: NudgeTone,
    /// 1-based nudge number within the current nudging episode.
    pub count: u32,
}

/// Result of advancing the adaptive nudge repetition timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeTickOutcome {
    None,
    Emit(NudgeEvent),
    AutoPause,
}

/// Tiny deterministic PRNG so core anti-habituation jitter needs no external deps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Returns a deterministic value in `[-1.0, 1.0]`.
    pub fn next_signed_unit(&mut self) -> f64 {
        let unit = (self.next_u64() >> 11) as f64 / ((1u64 << 53) as f64);
        unit * 2.0 - 1.0
    }
}

/// Adaptive nudge repetition policy with progressive backoff, deterministic jitter,
/// and automatic pause after a bounded number of unanswered nudges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NudgePolicy {
    base_interval: Duration,
    max_nudges: u32,
    jitter_ratio: f64,
    active: bool,
    count: u32,
    elapsed_since_last: Duration,
    next_interval: Duration,
    rng: SplitMix64,
}

impl NudgePolicy {
    pub fn new(base_interval: Duration) -> Self {
        Self {
            base_interval,
            max_nudges: DEFAULT_MAX_NUDGES,
            jitter_ratio: 0.0,
            active: false,
            count: 0,
            elapsed_since_last: Duration::ZERO,
            next_interval: base_interval,
            rng: SplitMix64::new(DEFAULT_SEED),
        }
    }

    pub fn from_config(config: PresetConfig, seed: u64) -> Self {
        Self {
            base_interval: config.nudge_interval,
            max_nudges: config.max_nudges_before_auto_pause,
            jitter_ratio: config.nudge_jitter_ratio,
            active: false,
            count: 0,
            elapsed_since_last: Duration::ZERO,
            next_interval: config.nudge_interval,
            rng: SplitMix64::new(seed),
        }
    }

    pub fn interval(&self) -> Duration {
        self.base_interval
    }

    pub fn next_interval(&self) -> Duration {
        self.next_interval
    }

    pub fn set_interval(&mut self, interval: Duration) {
        self.base_interval = interval;
        if !self.active {
            self.next_interval = interval;
        }
    }

    pub fn set_config(&mut self, config: PresetConfig) {
        self.base_interval = config.nudge_interval;
        self.max_nudges = config.max_nudges_before_auto_pause;
        self.jitter_ratio = config.nudge_jitter_ratio;
        if !self.active {
            self.next_interval = config.nudge_interval;
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// Starts (or advances) a nudging episode with a default metacognitive check-in.
    pub fn trigger(&mut self) -> NudgeEvent {
        self.trigger_with_tone(NudgeTone::CheckIn)
    }

    /// Starts (or advances) a nudging episode using `first_tone` for the initial nudge.
    pub fn trigger_with_tone(&mut self, first_tone: NudgeTone) -> NudgeEvent {
        self.active = true;
        self.count = self.count.saturating_add(1);
        self.elapsed_since_last = Duration::ZERO;
        self.next_interval = self.compute_next_interval();
        let tone = if self.count == 1 {
            first_tone
        } else {
            NudgeTone::Insistent
        };
        NudgeEvent {
            tone,
            count: self.count,
        }
    }

    /// Advances the repetition timer while nudging is active.
    pub fn tick(&mut self, dt: Duration) -> NudgeTickOutcome {
        if !self.active || self.next_interval.is_zero() || dt.is_zero() {
            return NudgeTickOutcome::None;
        }

        self.elapsed_since_last = self.elapsed_since_last.saturating_add(dt);
        if self.elapsed_since_last >= self.next_interval {
            if self.max_nudges > 0 && self.count >= self.max_nudges {
                self.reset();
                return NudgeTickOutcome::AutoPause;
            }

            // Preserve slight overrun while preventing burst storms after large stalls.
            let remainder = self.elapsed_since_last.saturating_sub(self.next_interval);
            self.elapsed_since_last = if remainder >= self.next_interval {
                Duration::ZERO
            } else {
                remainder
            };
            self.count = self.count.saturating_add(1);
            self.next_interval = self.compute_next_interval();
            return NudgeTickOutcome::Emit(NudgeEvent {
                tone: NudgeTone::Insistent,
                count: self.count,
            });
        }

        NudgeTickOutcome::None
    }

    /// Ends the current nudging episode and resets counters.
    pub fn reset(&mut self) {
        self.active = false;
        self.count = 0;
        self.elapsed_since_last = Duration::ZERO;
        self.next_interval = self.base_interval;
    }

    fn backoff_multiplier(count: u32) -> f64 {
        match count {
            0 | 1 => 1.0,
            2 => 1.3,
            3 => 1.7,
            _ => 2.2,
        }
    }

    fn compute_next_interval(&mut self) -> Duration {
        if self.base_interval.is_zero() {
            return Duration::ZERO;
        }
        let base_secs =
            (self.base_interval.as_secs_f64() * Self::backoff_multiplier(self.count))
                .min(MAX_BACKOFF_SECS);
        let jitter = self.jitter_ratio.clamp(0.0, 0.5);
        let factor = if jitter > 0.0 {
            1.0 + self.rng.next_signed_unit() * jitter
        } else {
            1.0
        };
        let secs = (base_secs * factor).max(MIN_JITTERED_INTERVAL_SECS);
        Duration::from_secs_f64(secs)
    }
}
