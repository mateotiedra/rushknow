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
                grace_period: Duration::from_secs(10),
                warmup_threshold: Duration::from_millis(1200),
                pause_tolerance: Duration::from_millis(600),
                fill_rate: 1.0,
                max_budget: Duration::from_secs(10),
                recovery_floor: Duration::from_secs(2),
                nudge_interval: Duration::from_secs(8),
            },
            Preset::Normal => PresetConfig {
                grace_period: Duration::from_secs(12),
                warmup_threshold: Duration::from_millis(800),
                pause_tolerance: Duration::from_millis(800),
                fill_rate: 1.5,
                max_budget: Duration::from_secs(12),
                recovery_floor: Duration::from_secs(3),
                nudge_interval: Duration::from_secs(12),
            },
            Preset::Souple => PresetConfig {
                grace_period: Duration::from_secs(15),
                warmup_threshold: Duration::from_millis(500),
                pause_tolerance: Duration::from_millis(1000),
                fill_rate: 2.5,
                max_budget: Duration::from_secs(15),
                recovery_floor: Duration::from_secs(4),
                nudge_interval: Duration::from_secs(18),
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
    /// Maximum duration of silence tolerated between words or sentences without
    /// breaking the speech streak or draining the budget.
    pub pause_tolerance: Duration,
    /// Seconds of pause budget earned per second of speech during a speech burst.
    pub fill_rate: f64,
    /// Maximum pause budget allowance.
    pub max_budget: Duration,
    /// Minimum pause budget restored when speech resumes after a nudge.
    pub recovery_floor: Duration,
    /// Interval between repeated nudges until speech resumes or the session pauses or stops.
    pub nudge_interval: Duration,
}
