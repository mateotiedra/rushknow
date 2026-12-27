use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::budget::PauseBudget;
use crate::nudge::{NudgeEvent, NudgePolicy, NudgeTickOutcome, NudgeTone};
use crate::preset::{Preset, PresetConfig};
use crate::vad::VadSignal;

const DEFAULT_SESSION_SEED: u64 = 0x5255_5348_4B4E_4F57;

/// Current lifecycle state of a revision [`Session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SessionState {
    #[default]
    Idle,
    Listening,
    Speaking,
    Thinking,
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
    PreAlert,
    Nudge(NudgeEvent),
    AutoPaused,
}

/// Pure, deterministic spoken revision session state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    state: SessionState,
    preset: Preset,
    budget: PauseBudget,
    nudge_policy: NudgePolicy,
    needs_recovery_floor: bool,
    pre_alert_emitted: bool,
    thinking_remaining: Duration,
    thinking_total: Duration,
}

impl Session {
    pub fn new(preset: Preset) -> Self {
        Self::new_with_seed(preset, DEFAULT_SESSION_SEED)
    }

    pub fn new_with_seed(preset: Preset, seed: u64) -> Self {
        let config = preset.config();
        Self {
            state: SessionState::Idle,
            preset,
            budget: PauseBudget::new(config),
            nudge_policy: NudgePolicy::from_config(config, seed),
            needs_recovery_floor: false,
            pre_alert_emitted: false,
            thinking_remaining: Duration::ZERO,
            thinking_total: Duration::ZERO,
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

    pub fn thinking_reserve(&self) -> Duration {
        self.budget.thinking_reserve()
    }

    pub fn reserve_ratio(&self) -> f64 {
        self.budget.reserve_ratio()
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

    pub fn next_nudge_interval(&self) -> Duration {
        self.nudge_policy.next_interval()
    }

    pub fn is_pre_alert(&self) -> bool {
        self.pre_alert_emitted && self.state == SessionState::Listening
    }

    pub fn thinking_remaining(&self) -> Duration {
        self.thinking_remaining
    }

    pub fn thinking_progress(&self) -> f64 {
        if self.state != SessionState::Thinking {
            return 0.0;
        }
        let total_secs = self.thinking_total.as_secs_f64();
        if total_secs <= 0.0 {
            return 0.0;
        }
        (self.thinking_remaining.as_secs_f64() / total_secs).clamp(0.0, 1.0)
    }

    /// Returns `true` when the session is actively monitoring speech, thinking, or nudging.
    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            SessionState::Listening
                | SessionState::Speaking
                | SessionState::Thinking
                | SessionState::Nudging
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
        self.pre_alert_emitted = false;
        self.thinking_remaining = Duration::ZERO;
        self.thinking_total = Duration::ZERO;
        self.transition_to(SessionState::Listening)
            .into_iter()
            .collect()
    }

    /// Opens an explicit, time-boxed silent thinking window ending with a spoken check-in.
    pub fn start_thinking(&mut self, duration: Option<Duration>) -> Vec<SessionEvent> {
        let resolved = match duration {
            Some(d) if !d.is_zero() => d,
            _ => self.preset_config().default_thinking_window,
        };
        if self.state == SessionState::Idle {
            self.budget.reset_to_grace_period();
        }
        self.nudge_policy.reset();
        self.budget.reset_speech_streak();
        self.needs_recovery_floor = false;
        self.pre_alert_emitted = false;
        self.thinking_total = resolved;
        self.thinking_remaining = resolved;
        self.transition_to(SessionState::Thinking)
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
        self.pre_alert_emitted = false;
        self.thinking_remaining = Duration::ZERO;
        self.thinking_total = Duration::ZERO;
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
        self.pre_alert_emitted = false;
        self.thinking_remaining = Duration::ZERO;
        self.thinking_total = Duration::ZERO;
        self.transition_to(SessionState::Idle).into_iter().collect()
    }

    /// Changes the active preset, updating budget limits and nudge policy parameters.
    pub fn set_preset(&mut self, preset: Preset) {
        self.preset = preset;
        let config = preset.config();
        self.budget.set_config(config);
        self.nudge_policy.set_config(
            config.nudge_interval,
            config.max_nudges_before_auto_pause,
            config.nudge_jitter_ratio,
        );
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
                if self.state == SessionState::Thinking {
                    let was_in_burst = self.budget.is_in_speech_burst();
                    let now_in_burst = self.budget.record_speech(dt);
                    if now_in_burst {
                        self.thinking_remaining = Duration::ZERO;
                        self.thinking_total = Duration::ZERO;
                        self.pre_alert_emitted = false;
                        if let Some(ev) = self.transition_to(SessionState::Speaking) {
                            events.push(ev);
                        }
                        if !was_in_burst {
                            events.push(SessionEvent::SpeechBurstStarted);
                        }
                    }
                    return events;
                }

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
                if self.budget.remaining() > self.preset_config().pre_alert_lead {
                    self.pre_alert_emitted = false;
                }
            }
            VadSignal::Silence => match self.state {
                SessionState::Thinking => {
                    self.budget.decay_speech_streak_only(dt);
                    self.thinking_remaining = self.thinking_remaining.saturating_sub(dt);
                    if self.thinking_remaining.is_zero() {
                        self.thinking_total = Duration::ZERO;
                        self.budget.deplete();
                        self.needs_recovery_floor = true;
                        self.pre_alert_emitted = false;
                        if let Some(ev) = self.transition_to(SessionState::Nudging) {
                            events.push(ev);
                        }
                        events.push(SessionEvent::Nudge(
                            self.nudge_policy
                                .trigger_with_tone(NudgeTone::ThinkingWindowEnded),
                        ));
                    }
                }
                SessionState::Speaking => {
                    let depleted = self.budget.record_silence(dt);
                    if self.budget.speech_streak().is_zero() {
                        if let Some(ev) = self.transition_to(SessionState::Listening) {
                            events.push(ev);
                        }
                    }
                    if depleted {
                        self.budget.reset_thinking_reserve();
                        self.pre_alert_emitted = false;
                        self.needs_recovery_floor = true;
                        if let Some(ev) = self.transition_to(SessionState::Nudging) {
                            events.push(ev);
                        }
                        events.push(SessionEvent::Nudge(self.nudge_policy.trigger()));
                    } else if self.state == SessionState::Listening {
                        self.maybe_emit_pre_alert(&mut events);
                    }
                }
                SessionState::Listening => {
                    if self.budget.record_silence(dt) {
                        self.budget.reset_thinking_reserve();
                        self.pre_alert_emitted = false;
                        self.needs_recovery_floor = true;
                        if let Some(ev) = self.transition_to(SessionState::Nudging) {
                            events.push(ev);
                        }
                        events.push(SessionEvent::Nudge(self.nudge_policy.trigger()));
                    } else {
                        self.maybe_emit_pre_alert(&mut events);
                    }
                }
                SessionState::Nudging => match self.nudge_policy.tick(dt) {
                    NudgeTickOutcome::Emit(nudge) => {
                        events.push(SessionEvent::Nudge(nudge));
                    }
                    NudgeTickOutcome::AutoPause => {
                        self.budget.reset_speech_streak();
                        self.needs_recovery_floor = false;
                        self.pre_alert_emitted = false;
                        events.push(SessionEvent::AutoPaused);
                        if let Some(ev) = self.transition_to(SessionState::Paused) {
                            events.push(ev);
                        }
                    }
                    NudgeTickOutcome::None => {}
                },
                SessionState::Idle | SessionState::Paused => {}
            },
            VadSignal::Muted => unreachable!("handled above"),
        }

        events
    }

    fn maybe_emit_pre_alert(&mut self, events: &mut Vec<SessionEvent>) {
        if self.pre_alert_emitted {
            return;
        }
        let lead = self.preset_config().pre_alert_lead;
        if !lead.is_zero() && self.budget.remaining() <= lead {
            self.pre_alert_emitted = true;
            events.push(SessionEvent::PreAlert);
        }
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
