use std::time::Duration;

use crate::preset::PresetConfig;

/// Tracks the remaining silence allowance before a nudge is triggered.
///
/// The budget starts at the preset's grace period, drains during silence,
/// only refills once continuous speech crosses the warmup threshold (a speech burst),
/// and can restore a recovery floor after a nudge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PauseBudget {
    config: PresetConfig,
    remaining: Duration,
    speech_streak: Duration,
    silence_gap: Duration,
    in_speech_burst: bool,
}

impl PauseBudget {
    /// Creates a new pause budget initialized to the preset's grace period.
    pub fn new(config: PresetConfig) -> Self {
        let initial = config.grace_period.min(config.max_budget);
        Self {
            config,
            remaining: initial,
            speech_streak: Duration::ZERO,
            silence_gap: Duration::ZERO,
            in_speech_burst: false,
        }
    }

    pub fn config(&self) -> PresetConfig {
        self.config
    }

    pub fn remaining(&self) -> Duration {
        self.remaining
    }

    pub fn max_budget(&self) -> Duration {
        self.config.max_budget
    }

    /// Normalized remaining budget ratio clamped to `0.0..=1.0`.
    pub fn fill_ratio(&self) -> f64 {
        let max_secs = self.config.max_budget.as_secs_f64();
        if max_secs <= 0.0 {
            return 0.0;
        }
        (self.remaining.as_secs_f64() / max_secs).clamp(0.0, 1.0)
    }

    pub fn is_depleted(&self) -> bool {
        self.remaining.is_zero()
    }

    pub fn speech_streak(&self) -> Duration {
        self.speech_streak
    }

    pub fn is_in_speech_burst(&self) -> bool {
        self.in_speech_burst
    }

    /// Updates preset parameters, clamping remaining budget to the new ceiling.
    pub fn set_config(&mut self, config: PresetConfig) {
        self.config = config;
        self.remaining = self.remaining.min(config.max_budget);
    }

    /// Resets the budget to the preset's grace period and clears speech streak tracking.
    pub fn reset_to_grace_period(&mut self) {
        self.remaining = self.config.grace_period.min(self.config.max_budget);
        self.reset_speech_streak();
    }

    /// Clears the continuous speech warmup streak without altering remaining budget.
    pub fn reset_speech_streak(&mut self) {
        self.speech_streak = Duration::ZERO;
        self.silence_gap = Duration::ZERO;
        self.in_speech_burst = false;
    }

    /// Records `dt` of continuous speech.
    ///
    /// Speech below `warmup_threshold` never refills the budget. Once the streak
    /// crosses `warmup_threshold`, only the duration beyond the threshold refills
    /// the budget proportionally to `fill_rate`, capped at `max_budget`.
    ///
    /// Returns `true` if a speech burst is active after recording this tick.
    pub fn record_speech(&mut self, dt: Duration) -> bool {
        if dt.is_zero() {
            return self.in_speech_burst;
        }

        self.silence_gap = Duration::ZERO;

        if self.in_speech_burst {
            self.speech_streak = self.speech_streak.saturating_add(dt);
            self.refill(dt);
            return true;
        }

        self.speech_streak = self.speech_streak.saturating_add(dt);
        if self.speech_streak >= self.config.warmup_threshold {
            self.in_speech_burst = true;
            let excess = self
                .speech_streak
                .saturating_sub(self.config.warmup_threshold);
            self.refill(excess);
            return true;
        }

        false
    }

    /// Records `dt` of silence, allowing brief pauses up to `pause_tolerance`
    /// while a speech streak is active before resetting the streak and draining
    /// the remaining budget by any excess silence.
    ///
    /// Returns `true` when the budget is depleted.
    pub fn record_silence(&mut self, dt: Duration) -> bool {
        if dt.is_zero() {
            return self.is_depleted();
        }

        if !self.speech_streak.is_zero() {
            self.silence_gap = self.silence_gap.saturating_add(dt);
            if self.silence_gap <= self.config.pause_tolerance {
                return false;
            }
            let excess = self.silence_gap.saturating_sub(self.config.pause_tolerance);
            self.reset_speech_streak();
            self.remaining = self.remaining.saturating_sub(excess);
            return self.is_depleted();
        }

        self.remaining = self.remaining.saturating_sub(dt);
        self.is_depleted()
    }

    /// Restores the budget to at least `recovery_floor` (clamped to `max_budget`).
    pub fn apply_recovery_floor(&mut self) {
        let floor = self.config.recovery_floor.min(self.config.max_budget);
        if self.remaining < floor {
            self.remaining = floor;
        }
    }

    fn refill(&mut self, speech_duration: Duration) {
        if speech_duration.is_zero() || self.config.fill_rate <= 0.0 {
            return;
        }
        let gain_secs = speech_duration.as_secs_f64() * self.config.fill_rate;
        let gain = Duration::from_secs_f64(gain_secs);
        self.remaining = self
            .remaining
            .saturating_add(gain)
            .min(self.config.max_budget);
    }
}
