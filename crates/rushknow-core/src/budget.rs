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
    thinking_reserve: Duration,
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
            thinking_reserve: Duration::ZERO,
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

    pub fn thinking_reserve(&self) -> Duration {
        self.thinking_reserve
    }

    pub fn effective_ceiling(&self) -> Duration {
        self.config.max_budget.saturating_add(self.thinking_reserve)
    }

    /// Normalized bonus reserve ratio relative to `max_thinking_reserve`, clamped to `0.0..=1.0`.
    pub fn reserve_ratio(&self) -> f64 {
        let max_secs = self.config.max_thinking_reserve.as_secs_f64();
        if max_secs <= 0.0 {
            return 0.0;
        }
        (self.thinking_reserve.as_secs_f64() / max_secs).clamp(0.0, 1.0)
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

    /// Normalized speech streak momentum relative to `full_burst_duration`, clamped to `0.0..=1.0`.
    pub fn burst_momentum(&self) -> f64 {
        let full_secs = self.config.full_burst_duration.as_secs_f64();
        if full_secs <= 0.0 {
            return 0.0;
        }
        (self.speech_streak.as_secs_f64() / full_secs).clamp(0.0, 1.0)
    }

    /// Updates preset parameters, clamping reserve and remaining budget to the new ceiling.
    pub fn set_config(&mut self, config: PresetConfig) {
        self.config = config;
        self.thinking_reserve = self.thinking_reserve.min(config.max_thinking_reserve);
        self.remaining = self.remaining.min(self.effective_ceiling());
    }

    /// Resets the budget to the preset's grace period and clears reserve and speech streak tracking.
    pub fn reset_to_grace_period(&mut self) {
        self.thinking_reserve = Duration::ZERO;
        self.remaining = self.config.grace_period.min(self.config.max_budget);
        self.reset_speech_streak();
    }

    /// Clears any earned bonus thinking reserve and clamps remaining budget to the base ceiling.
    pub fn reset_thinking_reserve(&mut self) {
        self.thinking_reserve = Duration::ZERO;
        self.remaining = self.remaining.min(self.config.max_budget);
    }

    /// Immediately depletes remaining budget, bonus reserve, and speech streak.
    pub fn deplete(&mut self) {
        self.remaining = Duration::ZERO;
        self.thinking_reserve = Duration::ZERO;
        self.reset_speech_streak();
    }

    /// Decays an active speech streak during a silent interval without draining remaining budget.
    pub fn decay_speech_streak_only(&mut self, dt: Duration) {
        if dt.is_zero() || self.speech_streak.is_zero() {
            return;
        }
        self.silence_gap = self.silence_gap.saturating_add(dt);
        if self.silence_gap <= self.config.pause_tolerance {
            let decay_secs = dt.as_secs_f64() * self.config.streak_decay_rate.max(0.0);
            let decay = Duration::from_secs_f64(decay_secs);
            self.speech_streak = self.speech_streak.saturating_sub(decay);
            if self.speech_streak.is_zero() {
                self.reset_speech_streak();
            }
        } else {
            self.reset_speech_streak();
        }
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
    /// crosses `warmup_threshold`, the budget refills along the normalized
    /// exponential curve spanning `warmup_threshold..=full_burst_duration`,
    /// capped at `max_budget`.
    ///
    /// Returns `true` if a speech burst is active after recording this tick.
    pub fn record_speech(&mut self, dt: Duration) -> bool {
        if dt.is_zero() {
            return self.in_speech_burst;
        }

        self.silence_gap = Duration::ZERO;
        let prev_streak = self.speech_streak;
        self.speech_streak = self.speech_streak.saturating_add(dt);

        if !self.in_speech_burst && self.speech_streak >= self.config.warmup_threshold {
            self.in_speech_burst = true;
        }

        if self.in_speech_burst {
            self.refill_range(prev_streak, self.speech_streak);
        }

        self.in_speech_burst
    }

    /// Records `dt` of silence, allowing brief pauses up to `pause_tolerance`
    /// while a speech streak is active. Micro-silences within tolerance decay
    /// `speech_streak` by `dt * streak_decay_rate` to discourage filler-word
    /// chaining; exceeding `pause_tolerance` resets the streak and drains the
    /// remaining budget by the excess silence.
    ///
    /// Returns `true` when the budget is depleted.
    pub fn record_silence(&mut self, dt: Duration) -> bool {
        if dt.is_zero() {
            return self.is_depleted();
        }

        if !self.speech_streak.is_zero() {
            self.silence_gap = self.silence_gap.saturating_add(dt);
            if self.silence_gap <= self.config.pause_tolerance {
                let decay_secs = dt.as_secs_f64() * self.config.streak_decay_rate.max(0.0);
                let decay = Duration::from_secs_f64(decay_secs);
                self.speech_streak = self.speech_streak.saturating_sub(decay);
                if self.speech_streak.is_zero() {
                    self.reset_speech_streak();
                    return self.is_depleted();
                }
                return false;
            }
            let excess = self.silence_gap.saturating_sub(self.config.pause_tolerance);
            self.reset_speech_streak();
            self.drain_remaining(excess);
            return self.is_depleted();
        }

        self.drain_remaining(dt);
        self.is_depleted()
    }

    fn drain_remaining(&mut self, amount: Duration) {
        self.remaining = self.remaining.saturating_sub(amount);
        self.thinking_reserve = self
            .thinking_reserve
            .min(self.remaining.saturating_sub(self.config.max_budget));
    }

    /// Restores the budget to at least `recovery_floor` (clamped to `max_budget`).
    pub fn apply_recovery_floor(&mut self) {
        let floor = self.config.recovery_floor.min(self.config.max_budget);
        if self.remaining < floor {
            self.remaining = floor;
        }
    }

    fn cumulative_curve(&self, streak: Duration) -> f64 {
        let warmup = self.config.warmup_threshold.as_secs_f64();
        let full = self.config.full_burst_duration.as_secs_f64();
        let span = full - warmup;
        let streak_secs = streak.as_secs_f64();
        if streak_secs <= warmup || span <= 0.0 {
            return 0.0;
        }
        let u = ((streak_secs - warmup) / span).clamp(0.0, 1.0);
        let k = self.config.curve_steepness;
        if k <= 1e-6 {
            u
        } else {
            ((k * u).exp() - 1.0) / (k.exp() - 1.0)
        }
    }

    fn refill_range(&mut self, prev_streak: Duration, new_streak: Duration) {
        if new_streak <= prev_streak || new_streak <= self.config.warmup_threshold {
            return;
        }
        let max_secs = self.config.max_budget.as_secs_f64();
        if max_secs <= 0.0 {
            return;
        }

        let delta_fraction =
            (self.cumulative_curve(new_streak) - self.cumulative_curve(prev_streak)).max(0.0);
        let mut gain_secs = max_secs * delta_fraction;

        let tail_start = prev_streak.max(self.config.full_burst_duration);
        let tail_secs = new_streak.saturating_sub(tail_start).as_secs_f64();
        if tail_secs > 0.0 {
            let warmup = self.config.warmup_threshold.as_secs_f64();
            let full = self.config.full_burst_duration.as_secs_f64();
            let span = (full - warmup).max(1e-6);
            let k = self.config.curve_steepness;
            let peak_slope = if k <= 1e-6 {
                1.0
            } else {
                (k * k.exp()) / (k.exp() - 1.0)
            };
            gain_secs += max_secs * peak_slope * (tail_secs / span);

            let reserve_gain = Duration::from_secs_f64(
                (tail_secs * self.config.reserve_earn_rate.max(0.0)).max(0.0),
            );
            self.thinking_reserve = self
                .thinking_reserve
                .saturating_add(reserve_gain)
                .min(self.config.max_thinking_reserve);
        }

        let gain = Duration::from_secs_f64(gain_secs.max(0.0));
        self.remaining = self
            .remaining
            .saturating_add(gain)
            .min(self.effective_ceiling());
    }
}
