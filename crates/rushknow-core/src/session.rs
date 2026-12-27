use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::budget::PauseBudget;
use crate::nudge::{NudgeEvent, NudgePolicy};
use crate::preset::{Preset, PresetConfig};
use crate::vad::VadSignal;

/// Current lifecycle state of a revision [`Session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SessionState {
    #[default]
    Idle,
    Listening,
    Speaking,
    Nudging,
    Paused,
}

/// Events emitted by [`Session`] transitions and ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionEvent {
    StateChanged {
        from: SessionState,
        to: SessionState,
    },
    SpeechBurstStarted,
    Nudge(NudgeEvent),
}

/// Pure, deterministic spoken revision session state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    state: SessionState,
    preset: Preset,
    budget: PauseBudget,
    nudge_policy: NudgePolicy,
    needs_recovery_floor: bool,
}

impl Session {
    pub fn new(preset: Preset) -> Self {
        let config = preset.config();
        Self {
            state: SessionState::Idle,
            preset,
            budget: PauseBudget::new(config),
            nudge_policy: NudgePolicy::new(config.nudge_interval),
            needs_recovery_floor: false,
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn preset(&self) -> Preset {
        self.preset
    }

    pub fn preset_config(&self) -> PresetConfig {
        self.preset.config()
    }

    pub fn budget(&self) -> &PauseBudget {
        &self.budget
    }

    pub fn remaining_budget(&self) -> Duration {
        self.budget.remaining()
    }

    pub fn fill_ratio(&self) -> f64 {
        self.budget.fill_ratio()
    }

    pub fn burst_momentum(&self) -> f64 {
        self.budget.burst_momentum()
    }

    pub fn is_in_speech_burst(&self) -> bool {
        self.budget.is_in_speech_burst()
    }

    pub fn nudge_count(&self) -> u32 {
        self.nudge_policy.count()
    }

    /// Returns `true` when the session is actively monitoring speech or nudging.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            SessionState::Listening | SessionState::Speaking | SessionState::Nudging
        )
    }

    /// Starts a new session from [`SessionState::Idle`], granting the grace period.
    pub fn start(&mut self) -> Vec<SessionEvent> {
        if self.state != SessionState::Idle {
            return Vec::new();
        }
        self.budget.reset_to_grace_period();
        self.nudge_policy.reset();
        self.needs_recovery_floor = false;
        self.transition_to(SessionState::Listening)
            .into_iter()
            .collect()
    }

    /// Pauses an active session without discarding the remaining pause budget.
    pub fn pause(&mut self) -> Vec<SessionEvent> {
        if !self.is_active() {
            return Vec::new();
        }
        self.nudge_policy.reset();
        self.budget.reset_speech_streak();
        self.needs_recovery_floor = false;
        self.transition_to(SessionState::Paused)
            .into_iter()
            .collect()
    }

    /// Resumes a paused session into [`SessionState::Listening`].
    pub fn resume(&mut self) -> Vec<SessionEvent> {
        if self.state != SessionState::Paused {
            return Vec::new();
        }
        self.transition_to(SessionState::Listening)
            .into_iter()
            .collect()
    }

    /// Stops any non-idle session and resets budget and nudge state.
    pub fn stop(&mut self) -> Vec<SessionEvent> {
        if self.state == SessionState::Idle {
            return Vec::new();
        }
        self.nudge_policy.reset();
        self.budget.reset_to_grace_period();
        self.needs_recovery_floor = false;
        self.transition_to(SessionState::Idle).into_iter().collect()
    }

    /// Changes the active preset, updating budget limits and nudge interval.
    pub fn set_preset(&mut self, preset: Preset) {
        self.preset = preset;
        let config = preset.config();
        self.budget.set_config(config);
        self.nudge_policy.set_interval(config.nudge_interval);
    }

    /// Advances the session state machine by `dt` using the latest [`VadSignal`].
    pub fn tick(&mut self, dt: Duration, vad: VadSignal) -> Vec<SessionEvent> {
        let mut events = Vec::new();

        if !self.is_active() {
            return events;
        }

        // Ignore detector ticks while muted (e.g. during nudge playback) so
        // Rushknow neither drains budget nor triggers on its own spoken prompt.
        if vad == VadSignal::Muted {
            return events;
        }

        match vad {
            VadSignal::Speech => {
                let was_in_burst = self.budget.is_in_speech_burst();

                if self.state == SessionState::Nudging {
                    self.nudge_policy.reset();
                    if let Some(ev) = self.transition_to(SessionState::Speaking) {
                        events.push(ev);
                    }
                } else if self.state == SessionState::Listening {
                    if let Some(ev) = self.transition_to(SessionState::Speaking) {
                        events.push(ev);
                    }
                }

                let now_in_burst = self.budget.record_speech(dt);
                if !was_in_burst && now_in_burst {
                    if self.needs_recovery_floor {
                        self.budget.apply_recovery_floor();
                        self.needs_recovery_floor = false;
                    }
                    events.push(SessionEvent::SpeechBurstStarted);
                }
            }
            VadSignal::Silence => match self.state {
                SessionState::Speaking => {
                    let depleted = self.budget.record_silence(dt);
                    if self.budget.speech_streak().is_zero() {
                        if let Some(ev) = self.transition_to(SessionState::Listening) {
                            events.push(ev);
                        }
                    }
                    if depleted {
                        self.needs_recovery_floor = true;
                        if let Some(ev) = self.transition_to(SessionState::Nudging) {
                            events.push(ev);
                        }
                        events.push(SessionEvent::Nudge(self.nudge_policy.trigger()));
                    }
                }
                SessionState::Listening => {
                    if self.budget.record_silence(dt) {
                        self.needs_recovery_floor = true;
                        if let Some(ev) = self.transition_to(SessionState::Nudging) {
                            events.push(ev);
                        }
                        events.push(SessionEvent::Nudge(self.nudge_policy.trigger()));
                    }
                }
                SessionState::Nudging => {
                    if let Some(nudge) = self.nudge_policy.tick(dt) {
                        events.push(SessionEvent::Nudge(nudge));
                    }
                }
                SessionState::Idle | SessionState::Paused => {}
            },
            VadSignal::Muted => unreachable!("handled above"),
        }

        events
    }

    fn transition_to(&mut self, next: SessionState) -> Option<SessionEvent> {
        if self.state == next {
            return None;
        }
        let from = self.state;
        self.state = next;
        Some(SessionEvent::StateChanged { from, to: next })
    }
}
