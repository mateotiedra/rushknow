use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Escalating tone used for spoken nudges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NudgeTone {
    Gentle,
    Insistent,
}

/// Emitted when a nudge should be played to the learner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NudgeEvent {
    pub tone: NudgeTone,
    /// 1-based nudge number within the current nudging episode.
    pub count: u32,
}

/// Infinite nudge repetition policy.
///
/// The first nudge in an episode is [`NudgeTone::Gentle`]. Subsequent nudges
/// repeat with [`NudgeTone::Insistent`] every `interval` until reset by
/// resumed speech, pause, or stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NudgePolicy {
    interval: Duration,
    active: bool,
    count: u32,
    elapsed_since_last: Duration,
}

impl NudgePolicy {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            active: false,
            count: 0,
            elapsed_since_last: Duration::ZERO,
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn set_interval(&mut self, interval: Duration) {
        self.interval = interval;
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// Starts (or advances) a nudging episode and returns the event to play immediately.
    pub fn trigger(&mut self) -> NudgeEvent {
        self.active = true;
        self.count = self.count.saturating_add(1);
        self.elapsed_since_last = Duration::ZERO;
        let tone = if self.count == 1 {
            NudgeTone::Gentle
        } else {
            NudgeTone::Insistent
        };
        NudgeEvent {
            tone,
            count: self.count,
        }
    }

    /// Advances the repetition timer while nudging is active.
    ///
    /// Returns `Some(NudgeEvent)` with [`NudgeTone::Insistent`] each time
    /// `interval` elapses.
    pub fn tick(&mut self, dt: Duration) -> Option<NudgeEvent> {
        if !self.active || self.interval.is_zero() || dt.is_zero() {
            return None;
        }

        self.elapsed_since_last = self.elapsed_since_last.saturating_add(dt);
        if self.elapsed_since_last >= self.interval {
            // Preserve slight overrun while preventing burst storms after large stalls.
            let remainder = self.elapsed_since_last.saturating_sub(self.interval);
            self.elapsed_since_last = if remainder >= self.interval {
                Duration::ZERO
            } else {
                remainder
            };
            self.count = self.count.saturating_add(1);
            return Some(NudgeEvent {
                tone: NudgeTone::Insistent,
                count: self.count,
            });
        }

        None
    }

    /// Ends the current nudging episode and resets counters.
    pub fn reset(&mut self) {
        self.active = false;
        self.count = 0;
        self.elapsed_since_last = Duration::ZERO;
    }
}
