use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Named difficulty profile determining how the [`PauseBudget`](crate::PauseBudget)
/// refills, drains, caps, and recovers after a nudge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Preset {
    Strict,
    #[default]
    Normal,
    Souple,
}

impl Preset {
    /// All available presets in strict-to-souple order.
    pub const ALL: [Preset; 3] = [Preset::Strict, Preset::Normal, Preset::Souple];

    /// Display label for the preset.
    pub const fn label(self) -> &'static str {
        match self {
            Preset::Strict => "Strict",
            Preset::Normal => "Normal",
            Preset::Souple => "Souple",
        }
    }

    /// Timing and budget parameters for this preset.
    pub const fn config(self) -> PresetConfig {
        match self {
            Preset::Strict => PresetConfig {
                grace_period: Duration::from_secs(15),
                warmup_threshold: Duration::from_millis(1500),
                full_burst_duration: Duration::from_secs(5),
                curve_steepness: 4.0,
                pause_tolerance: Duration::from_millis(450),
                streak_decay_rate: 2.0,
                max_budget: Duration::from_secs(15),
                recovery_floor: Duration::from_secs(2),
                nudge_interval: Duration::from_secs(8),
                max_thinking_reserve: Duration::from_secs(15),
                reserve_earn_rate: 0.75,
                pre_alert_lead: Duration::from_secs(3),
                default_thinking_window: Duration::from_secs(45),
                max_nudges_before_auto_pause: 5,
                nudge_jitter_ratio: 0.20,
            },
            Preset::Normal => PresetConfig {
                grace_period: Duration::from_secs(20),
                warmup_threshold: Duration::from_millis(1200),
                full_burst_duration: Duration::from_secs(4),
                curve_steepness: 4.0,
                pause_tolerance: Duration::from_millis(600),
                streak_decay_rate: 1.5,
                max_budget: Duration::from_secs(20),
                recovery_floor: Duration::from_secs(3),
                nudge_interval: Duration::from_secs(12),
                max_thinking_reserve: Duration::from_secs(25),
                reserve_earn_rate: 1.0,
                pre_alert_lead: Duration::from_secs(4),
                default_thinking_window: Duration::from_secs(60),
                max_nudges_before_auto_pause: 4,
                nudge_jitter_ratio: 0.20,
            },
            Preset::Souple => PresetConfig {
                grace_period: Duration::from_secs(25),
                warmup_threshold: Duration::from_millis(800),
                full_burst_duration: Duration::from_secs(3),
                curve_steepness: 3.5,
                pause_tolerance: Duration::from_millis(800),
                streak_decay_rate: 1.0,
                max_budget: Duration::from_secs(25),
                recovery_floor: Duration::from_secs(4),
                nudge_interval: Duration::from_secs(18),
                max_thinking_reserve: Duration::from_secs(35),
                reserve_earn_rate: 1.25,
                pre_alert_lead: Duration::from_secs(5),
                default_thinking_window: Duration::from_secs(90),
                max_nudges_before_auto_pause: 4,
                nudge_jitter_ratio: 0.20,
            },
        }
    }
}

/// Numeric parameters defining a [`Preset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresetConfig {
    /// Initial pause budget granted at the start of a session.
    pub grace_period: Duration,
    /// Minimum continuous speech required to count as a speech burst and refill the budget.
    pub warmup_threshold: Duration,
    /// Total continuous speech duration (including `warmup_threshold`) required to refill
    /// the budget from 0% to 100% (`max_budget`).
    pub full_burst_duration: Duration,
    /// Exponential steepness parameter `k > 0` for the normalized cumulative curve
    /// `F(u) = (exp(k * u) - 1) / (exp(k) - 1)`.
    pub curve_steepness: f64,
    /// Maximum duration of silence tolerated between words or sentences without
    /// breaking the speech streak or draining the budget.
    pub pause_tolerance: Duration,
    /// Multiplier controlling how fast `speech_streak` recedes during micro-silences
    /// within `pause_tolerance` to prevent filler-word chaining.
    pub streak_decay_rate: f64,
    /// Maximum pause budget allowance.
    pub max_budget: Duration,
    /// Minimum pause budget restored when a speech burst begins after a nudge.
    pub recovery_floor: Duration,
    /// Base interval between repeated nudges before progressive backoff and jitter.
    pub nudge_interval: Duration,
    /// Maximum bonus silence ceiling earned above `max_budget` through sustained speech.
    pub max_thinking_reserve: Duration,
    /// Multiplier for how quickly sustained speech past `full_burst_duration` earns reserve.
    pub reserve_earn_rate: f64,
    /// Lead time before depletion when a subtle visual and chime pre-alert is emitted.
    pub pre_alert_lead: Duration,
    /// Default duration granted when entering an explicit thinking window.
    pub default_thinking_window: Duration,
    /// Maximum number of nudges in an episode before auto-pausing the session.
    pub max_nudges_before_auto_pause: u32,
    /// Symmetric jitter fraction applied to nudge intervals to prevent habituation.
    pub nudge_jitter_ratio: f64,
}
