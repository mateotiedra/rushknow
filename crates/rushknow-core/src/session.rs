use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::budget::PauseBudget;
use crate::config::{BreakKind, FocusConfig, FocusMode};
use crate::drift::{FocusDriftSnapshot, FocusDriftTracker};
use crate::nudge::{NudgeEvent, NudgePolicy, NudgeTickOutcome, NudgeTone, DEFAULT_SEED};
use crate::preset::{Preset, PresetConfig};
use crate::vad::VadSignal;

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
    OnBreak,
    AwaitingResume,
}

/// Why a Break Suggestion was staged or emitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BreakSuggestionReason {
    FocusDrift,
    HardCeiling,
    FixedInterval,
}

/// Lifecycle state of the current Focus Block's Break Suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BreakSuggestionState {
    #[default]
    None,
    /// Staged during a Speech Burst or Thinking Window, awaiting a safe boundary.
    Pending,
    /// Actively surfaced on the Overlay and emitted at a safe boundary.
    Active,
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
    FocusBlockStarted {
        block_number: u32,
    },
    BreakSuggested {
        kind: BreakKind,
        duration: Duration,
        reason: BreakSuggestionReason,
    },
    BreakSuggestionDismissed,
    BreakStarted {
        kind: BreakKind,
        duration: Duration,
    },
    BreakConfirmed {
        kind: BreakKind,
        duration: Duration,
    },
    BreakEnded,
}

/// Pure, deterministic spoken revision session state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    state: SessionState,
    preset: Preset,
    focus_config: FocusConfig,
    budget: PauseBudget,
    nudge_policy: NudgePolicy,
    needs_recovery_floor: bool,
    pre_alert_emitted: bool,
    thinking_remaining: Duration,
    thinking_total: Duration,
    focus_block_elapsed: Duration,
    focus_block_number: u32,
    completed_blocks_in_cycle: u32,
    pause_elapsed: Duration,
    break_kind: Option<BreakKind>,
    break_remaining: Duration,
    break_total: Duration,
    break_elapsed: Duration,
    break_counts_for_cycle: bool,
    pending_block_advance: bool,
    awaiting_resume_elapsed: Duration,
    break_suggestion: BreakSuggestionState,
    break_suggestion_reason: Option<BreakSuggestionReason>,
    snooze_remaining: Duration,
    drift: FocusDriftTracker,
}

impl Session {
    pub fn new(preset: Preset) -> Self {
        Self::new_with_seed(preset, DEFAULT_SEED)
    }

    pub fn new_with_seed(preset: Preset, seed: u64) -> Self {
        Self::new_with_focus(preset, seed, FocusConfig::default())
    }

    pub fn new_with_focus(preset: Preset, seed: u64, focus_config: FocusConfig) -> Self {
        let config = preset.config();
        let min_block = focus_config.min_block_duration();
        Self {
            state: SessionState::Idle,
            preset,
            focus_config,
            budget: PauseBudget::new(config),
            nudge_policy: NudgePolicy::from_config(config, seed),
            needs_recovery_floor: false,
            pre_alert_emitted: false,
            thinking_remaining: Duration::ZERO,
            thinking_total: Duration::ZERO,
            focus_block_elapsed: Duration::ZERO,
            focus_block_number: 0,
            completed_blocks_in_cycle: 0,
            pause_elapsed: Duration::ZERO,
            break_kind: None,
            break_remaining: Duration::ZERO,
            break_total: Duration::ZERO,
            break_elapsed: Duration::ZERO,
            break_counts_for_cycle: false,
            pending_block_advance: false,
            awaiting_resume_elapsed: Duration::ZERO,
            break_suggestion: BreakSuggestionState::None,
            break_suggestion_reason: None,
            snooze_remaining: Duration::ZERO,
            drift: FocusDriftTracker::new(min_block),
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

    pub fn focus_config(&self) -> &FocusConfig {
        &self.focus_config
    }

    pub fn set_focus_config(&mut self, focus_config: FocusConfig) {
        let was_enabled = self.focus_config.enabled;
        let now_enabled = focus_config.enabled;
        self.focus_config = focus_config;
        self.drift
            .set_min_block_duration(self.focus_config.min_block_duration());
        if !now_enabled {
            self.focus_block_number = 0;
            self.focus_block_elapsed = Duration::ZERO;
            self.completed_blocks_in_cycle = 0;
            self.break_kind = None;
            self.break_remaining = Duration::ZERO;
            self.break_total = Duration::ZERO;
            self.break_elapsed = Duration::ZERO;
            self.break_counts_for_cycle = false;
            self.pending_block_advance = false;
            self.awaiting_resume_elapsed = Duration::ZERO;
            self.break_suggestion = BreakSuggestionState::None;
            self.break_suggestion_reason = None;
            self.snooze_remaining = Duration::ZERO;
            self.drift.reset(self.focus_config.min_block_duration());
            if matches!(
                self.state,
                SessionState::OnBreak | SessionState::AwaitingResume
            ) {
                self.state = SessionState::Paused;
            }
        } else if !was_enabled && self.state != SessionState::Idle && self.focus_block_number == 0 {
            self.focus_block_number = 1;
            self.focus_block_elapsed = Duration::ZERO;
            self.drift.reset(self.focus_config.min_block_duration());
        }
    }

    pub fn focus_drift(&self) -> FocusDriftSnapshot {
        self.drift.snapshot(
            self.focus_block_elapsed,
            self.budget.reserve_ratio(),
            self.focus_config.drift_sensitivity,
        )
    }

    pub fn focus_block_elapsed(&self) -> Duration {
        self.focus_block_elapsed
    }

    pub fn focus_block_number(&self) -> u32 {
        self.focus_block_number
    }

    pub fn focus_block_progress(&self) -> f64 {
        if !self.focus_config.enabled || self.state == SessionState::Idle {
            return 0.0;
        }
        let target_secs = self.focus_config.target_block_duration().as_secs_f64();
        if target_secs <= 0.0 {
            return 0.0;
        }
        (self.focus_block_elapsed.as_secs_f64() / target_secs).clamp(0.0, 1.0)
    }

    pub fn completed_blocks_in_cycle(&self) -> u32 {
        self.completed_blocks_in_cycle
    }

    pub fn pause_elapsed(&self) -> Duration {
        self.pause_elapsed
    }

    pub fn break_kind(&self) -> Option<BreakKind> {
        self.break_kind
    }

    pub fn break_remaining(&self) -> Duration {
        self.break_remaining
    }

    pub fn break_elapsed(&self) -> Duration {
        self.break_elapsed
    }

    pub fn break_progress(&self) -> f64 {
        if self.state != SessionState::OnBreak {
            return 0.0;
        }
        let total_secs = self.break_total.as_secs_f64();
        if total_secs <= 0.0 {
            return 0.0;
        }
        (self.break_remaining.as_secs_f64() / total_secs).clamp(0.0, 1.0)
    }

    pub fn awaiting_resume_elapsed(&self) -> Duration {
        self.awaiting_resume_elapsed
    }

    pub fn break_suggestion_state(&self) -> BreakSuggestionState {
        self.break_suggestion
    }

    pub fn break_suggestion_reason(&self) -> Option<BreakSuggestionReason> {
        self.break_suggestion_reason
    }

    pub fn snooze_remaining(&self) -> Duration {
        self.snooze_remaining
    }

    /// Defers a pending or active Break Suggestion and starts the configured snooze cooldown.
    pub fn snooze(&mut self) -> Vec<SessionEvent> {
        if self.break_suggestion == BreakSuggestionState::None {
            return Vec::new();
        }
        self.dismiss_break_suggestion_with_cooldown()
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
        self.clear_ephemeral_state();
        self.reset_focus_state();
        let mut events = Vec::new();
        if let Some(ev) = self.transition_to(SessionState::Listening) {
            events.push(ev);
        }
        if self.focus_config.enabled {
            self.focus_block_number = 1;
            events.push(SessionEvent::FocusBlockStarted { block_number: 1 });
        }
        events
    }

    /// Opens an explicit, time-boxed silent thinking window ending with a spoken check-in.
    pub fn start_thinking(&mut self, duration: Option<Duration>) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        if self.state == SessionState::OnBreak {
            events.extend(self.end_break());
        }
        let resolved = match duration {
            Some(d) if !d.is_zero() => d,
            _ => self.preset_config().default_thinking_window,
        };
        if self.state == SessionState::Idle {
            self.budget.reset_to_grace_period();
        }
        self.nudge_policy.reset();
        self.budget.reset_speech_streak();
        self.drift.cancel_active_burst();
        self.clear_ephemeral_state();
        self.thinking_total = resolved;
        self.thinking_remaining = resolved;
        if let Some(ev) = self.transition_to(SessionState::Thinking) {
            events.push(ev);
        }
        events
    }

    /// Starts a timed Rest Break from an active state when Focus Blocks are enabled.
    pub fn start_break(&mut self) -> Vec<SessionEvent> {
        if !self.focus_config.enabled || !self.is_active() {
            return Vec::new();
        }
        let counts_for_cycle = self.focus_block_elapsed >= self.focus_config.min_block_duration()
            || self.break_suggestion != BreakSuggestionState::None;
        let (kind, duration) = if counts_for_cycle {
            self.focus_config.next_break_duration(
                self.completed_blocks_in_cycle.saturating_add(1),
                self.focus_block_elapsed,
            )
        } else {
            (
                BreakKind::Short,
                self.focus_config
                    .compute_short_break_duration(self.focus_block_elapsed),
            )
        };
        self.nudge_policy.reset();
        self.budget.reset_speech_streak();
        self.drift.cancel_active_burst();
        self.clear_ephemeral_state();
        self.pause_elapsed = Duration::ZERO;
        self.awaiting_resume_elapsed = Duration::ZERO;
        self.break_kind = Some(kind);
        self.break_total = duration;
        self.break_remaining = duration;
        self.break_elapsed = Duration::ZERO;
        self.break_counts_for_cycle = counts_for_cycle;
        self.pending_block_advance = false;

        let mut events = Vec::new();
        if let Some(ev) = self.transition_to(SessionState::OnBreak) {
            events.push(ev);
        }
        events.push(SessionEvent::BreakStarted { kind, duration });
        events
    }

    /// Ends an active Rest Break early.
    ///
    /// Resuming before `short_break_floor` treats the pause as a short interruption and
    /// preserves the active Focus Block, Pause Budget, and cycle state.
    pub fn end_break(&mut self) -> Vec<SessionEvent> {
        if self.state != SessionState::OnBreak {
            return Vec::new();
        }
        let confirmed = self.break_elapsed >= self.focus_config.short_break_floor();
        let kind = self.break_kind.unwrap_or(BreakKind::Short);
        let elapsed = self.break_elapsed;
        let counts_for_cycle = self.break_counts_for_cycle;

        self.break_kind = None;
        self.break_remaining = Duration::ZERO;
        self.break_total = Duration::ZERO;
        self.break_elapsed = Duration::ZERO;
        self.break_counts_for_cycle = false;
        self.pending_block_advance = false;

        if !confirmed {
            return self
                .transition_to(SessionState::Listening)
                .into_iter()
                .collect();
        }

        let mut events = vec![
            SessionEvent::BreakConfirmed {
                kind,
                duration: elapsed,
            },
            SessionEvent::BreakEnded,
        ];
        if counts_for_cycle {
            if kind == BreakKind::Long {
                self.completed_blocks_in_cycle = 0;
            } else {
                self.completed_blocks_in_cycle = self.completed_blocks_in_cycle.saturating_add(1);
            }
            self.begin_next_focus_block(SessionState::Listening, &mut events);
        } else {
            self.restart_current_focus_block(SessionState::Listening, &mut events);
        }
        events
    }

    /// Unified user-initiated pause: enters a timed Rest Break when Focus Blocks are enabled,
    /// or silent untimed Standby otherwise (and from `AwaitingResume`).
    pub fn pause(&mut self) -> Vec<SessionEvent> {
        if self.is_active() {
            if self.focus_config.enabled {
                return self.start_break();
            }
            self.nudge_policy.reset();
            self.budget.reset_speech_streak();
            self.clear_ephemeral_state();
            self.pause_elapsed = Duration::ZERO;
            self.awaiting_resume_elapsed = Duration::ZERO;
            self.pending_block_advance = false;
            return self
                .transition_to(SessionState::Paused)
                .into_iter()
                .collect();
        }
        if self.state == SessionState::AwaitingResume {
            self.nudge_policy.reset();
            self.budget.reset_speech_streak();
            self.clear_ephemeral_state();
            self.pause_elapsed = Duration::ZERO;
            self.awaiting_resume_elapsed = Duration::ZERO;
            self.pending_block_advance = false;
            return self
                .transition_to(SessionState::Paused)
                .into_iter()
                .collect();
        }
        Vec::new()
    }

    /// Resumes from [`SessionState::Paused`], [`SessionState::AwaitingResume`], or ends [`SessionState::OnBreak`] early.
    pub fn resume(&mut self) -> Vec<SessionEvent> {
        match self.state {
            SessionState::Paused => {
                let reset_block = self.focus_config.enabled
                    && self.pause_elapsed >= self.focus_config.short_break_floor();
                self.pause_elapsed = Duration::ZERO;
                if reset_block {
                    self.focus_block_elapsed = Duration::ZERO;
                    self.budget.reset_to_grace_period();
                    self.drift.reset(self.focus_config.min_block_duration());
                }
                self.transition_to(SessionState::Listening)
                    .into_iter()
                    .collect()
            }
            SessionState::OnBreak => self.end_break(),
            SessionState::AwaitingResume => {
                let mut events = Vec::new();
                if self.pending_block_advance {
                    self.pending_block_advance = false;
                    self.begin_next_focus_block(SessionState::Listening, &mut events);
                } else {
                    self.restart_current_focus_block(SessionState::Listening, &mut events);
                }
                events
            }
            _ => Vec::new(),
        }
    }

    /// Stops any non-idle session and resets budget, nudge, and focus block state.
    pub fn stop(&mut self) -> Vec<SessionEvent> {
        if self.state == SessionState::Idle {
            return Vec::new();
        }
        self.nudge_policy.reset();
        self.budget.reset_to_grace_period();
        self.clear_ephemeral_state();
        self.reset_focus_state();
        self.transition_to(SessionState::Idle).into_iter().collect()
    }

    /// Changes the active preset, updating budget limits, nudge policy parameters,
    /// and resetting the Focus Drift baseline for the new preset.
    pub fn set_preset(&mut self, preset: Preset) {
        self.preset = preset;
        let config = preset.config();
        self.budget.set_config(config);
        self.nudge_policy.set_config(config);
        self.drift.reset(self.focus_config.min_block_duration());
    }

    /// Advances the session state machine by `dt` using the latest [`VadSignal`].
    pub fn tick(&mut self, dt: Duration, vad: VadSignal) -> Vec<SessionEvent> {
        let mut events = Vec::new();

        if self.state == SessionState::Paused {
            self.pause_elapsed = self.pause_elapsed.saturating_add(dt);
            return events;
        }

        if self.state == SessionState::OnBreak {
            let step = dt.min(self.break_remaining);
            self.break_elapsed = self.break_elapsed.saturating_add(step);
            self.break_remaining = self.break_remaining.saturating_sub(dt);
            if self.break_remaining.is_zero() {
                let kind = self.break_kind.unwrap_or(BreakKind::Short);
                let duration = self.break_total;
                let counts_for_cycle = self.break_counts_for_cycle;
                self.break_total = Duration::ZERO;
                self.break_elapsed = Duration::ZERO;
                self.awaiting_resume_elapsed = Duration::ZERO;
                self.break_counts_for_cycle = false;
                if counts_for_cycle {
                    if kind == BreakKind::Long {
                        self.completed_blocks_in_cycle = 0;
                    } else {
                        self.completed_blocks_in_cycle =
                            self.completed_blocks_in_cycle.saturating_add(1);
                    }
                    self.pending_block_advance = true;
                } else {
                    self.pending_block_advance = false;
                }
                events.push(SessionEvent::BreakConfirmed { kind, duration });
                events.push(SessionEvent::BreakEnded);
                if let Some(ev) = self.transition_to(SessionState::AwaitingResume) {
                    events.push(ev);
                }
            }
            return events;
        }

        if self.state == SessionState::AwaitingResume {
            if vad == VadSignal::Muted {
                return events;
            }
            match vad {
                VadSignal::Speech => {
                    let was_in_burst = self.budget.is_in_speech_burst();
                    let now_in_burst = self.budget.record_speech(dt);
                    if now_in_burst {
                        if self.pending_block_advance {
                            self.pending_block_advance = false;
                            self.begin_next_focus_block(SessionState::Speaking, &mut events);
                        } else {
                            self.restart_current_focus_block(SessionState::Speaking, &mut events);
                        }
                        if !was_in_burst {
                            events.push(SessionEvent::SpeechBurstStarted);
                        }
                    }
                }
                VadSignal::Silence => {
                    self.budget.decay_speech_streak_only(dt);
                    self.awaiting_resume_elapsed = self.awaiting_resume_elapsed.saturating_add(dt);
                    if self.awaiting_resume_elapsed >= self.focus_config.post_break_idle_timeout() {
                        self.awaiting_resume_elapsed = Duration::ZERO;
                        self.break_kind = None;
                        self.break_elapsed = Duration::ZERO;
                        self.break_counts_for_cycle = false;
                        self.pending_block_advance = false;
                        self.pause_elapsed = Duration::ZERO;
                        self.focus_block_elapsed = Duration::ZERO;
                        self.break_suggestion = BreakSuggestionState::None;
                        self.break_suggestion_reason = None;
                        self.snooze_remaining = Duration::ZERO;
                        self.drift.reset(self.focus_config.min_block_duration());
                        self.budget.reset_to_grace_period();
                        if let Some(ev) = self.transition_to(SessionState::Paused) {
                            events.push(ev);
                        }
                    }
                }
                VadSignal::Muted => unreachable!("handled above"),
            }
            return events;
        }

        if !self.is_active() {
            return events;
        }

        // Ignore detector ticks while muted (e.g. during nudge playback) so
        // Rushknow neither drains budget nor triggers on its own spoken prompt.
        if vad == VadSignal::Muted {
            return events;
        }

        if self.focus_config.enabled
            && matches!(
                self.state,
                SessionState::Listening | SessionState::Speaking | SessionState::Thinking
            )
        {
            self.focus_block_elapsed = self.focus_block_elapsed.saturating_add(dt);
            if !self.snooze_remaining.is_zero() {
                self.snooze_remaining = self.snooze_remaining.saturating_sub(dt);
            }
            self.maybe_stage_break_suggestion();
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
                if self.focus_config.enabled {
                    self.drift.record_speech(
                        self.focus_block_elapsed,
                        dt,
                        now_in_burst,
                        self.budget.speech_streak(),
                    );
                }
                if !was_in_burst && now_in_burst {
                    if self.needs_recovery_floor {
                        self.budget.apply_recovery_floor();
                        self.needs_recovery_floor = false;
                    }
                    events.push(SessionEvent::SpeechBurstStarted);
                    if self.break_suggestion == BreakSuggestionState::Active {
                        events.extend(self.dismiss_break_suggestion_with_cooldown());
                    }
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
                        self.enter_nudging(NudgeTone::ThinkingWindowEnded, &mut events);
                    }
                }
                SessionState::Speaking => {
                    let was_in_burst = self.budget.is_in_speech_burst();
                    let depleted = self.budget.record_silence(dt);
                    let burst_ended = was_in_burst && !self.budget.is_in_speech_burst();
                    if self.focus_config.enabled {
                        self.drift
                            .record_silence(self.focus_block_elapsed, dt, burst_ended);
                    }
                    if self.budget.speech_streak().is_zero() {
                        if let Some(ev) = self.transition_to(SessionState::Listening) {
                            events.push(ev);
                        }
                    }
                    if depleted {
                        self.enter_nudging(NudgeTone::CheckIn, &mut events);
                    } else if self.state == SessionState::Listening {
                        self.maybe_emit_break_suggestion(&mut events);
                        self.maybe_emit_pre_alert(&mut events);
                    }
                }
                SessionState::Listening => {
                    let depleted = self.budget.record_silence(dt);
                    if self.focus_config.enabled {
                        self.drift
                            .record_silence(self.focus_block_elapsed, dt, false);
                    }
                    if depleted {
                        self.enter_nudging(NudgeTone::CheckIn, &mut events);
                    } else {
                        self.maybe_emit_break_suggestion(&mut events);
                        self.maybe_emit_pre_alert(&mut events);
                    }
                }
                SessionState::Nudging => match self.nudge_policy.tick(dt) {
                    NudgeTickOutcome::Emit(nudge) => {
                        if self.focus_config.enabled {
                            self.drift.record_nudge(self.focus_block_elapsed);
                            self.maybe_stage_break_suggestion();
                        }
                        events.push(SessionEvent::Nudge(nudge));
                        self.maybe_emit_break_suggestion(&mut events);
                    }
                    NudgeTickOutcome::AutoPause => {
                        self.budget.reset_speech_streak();
                        self.needs_recovery_floor = false;
                        self.pre_alert_emitted = false;
                        if self.focus_config.enabled {
                            self.drift.record_auto_pause(self.focus_block_elapsed);
                        }
                        events.push(SessionEvent::AutoPaused);
                        if let Some(ev) = self.transition_to(SessionState::Paused) {
                            events.push(ev);
                        }
                    }
                    NudgeTickOutcome::None => {}
                },
                SessionState::Idle
                | SessionState::Paused
                | SessionState::OnBreak
                | SessionState::AwaitingResume => {}
            },
            VadSignal::Muted => unreachable!("handled above"),
        }

        events
    }

    fn begin_next_focus_block(&mut self, next_state: SessionState, events: &mut Vec<SessionEvent>) {
        self.budget.reset_to_grace_period();
        self.nudge_policy.reset();
        self.clear_ephemeral_state();
        self.focus_block_elapsed = Duration::ZERO;
        self.focus_block_number = self.focus_block_number.saturating_add(1);
        self.pause_elapsed = Duration::ZERO;
        self.break_kind = None;
        self.break_remaining = Duration::ZERO;
        self.break_total = Duration::ZERO;
        self.break_elapsed = Duration::ZERO;
        self.break_counts_for_cycle = false;
        self.pending_block_advance = false;
        self.awaiting_resume_elapsed = Duration::ZERO;
        self.drift.reset(self.focus_config.min_block_duration());
        if let Some(ev) = self.transition_to(next_state) {
            events.push(ev);
        }
        events.push(SessionEvent::FocusBlockStarted {
            block_number: self.focus_block_number,
        });
    }

    fn restart_current_focus_block(
        &mut self,
        next_state: SessionState,
        events: &mut Vec<SessionEvent>,
    ) {
        self.budget.reset_to_grace_period();
        self.nudge_policy.reset();
        self.clear_ephemeral_state();
        self.focus_block_elapsed = Duration::ZERO;
        self.pause_elapsed = Duration::ZERO;
        self.break_kind = None;
        self.break_remaining = Duration::ZERO;
        self.break_total = Duration::ZERO;
        self.break_elapsed = Duration::ZERO;
        self.break_counts_for_cycle = false;
        self.pending_block_advance = false;
        self.awaiting_resume_elapsed = Duration::ZERO;
        self.drift.reset(self.focus_config.min_block_duration());
        if let Some(ev) = self.transition_to(next_state) {
            events.push(ev);
        }
    }

    fn reset_focus_state(&mut self) {
        self.focus_block_elapsed = Duration::ZERO;
        self.focus_block_number = 0;
        self.completed_blocks_in_cycle = 0;
        self.pause_elapsed = Duration::ZERO;
        self.break_kind = None;
        self.break_remaining = Duration::ZERO;
        self.break_total = Duration::ZERO;
        self.break_elapsed = Duration::ZERO;
        self.break_counts_for_cycle = false;
        self.pending_block_advance = false;
        self.awaiting_resume_elapsed = Duration::ZERO;
        self.break_suggestion = BreakSuggestionState::None;
        self.break_suggestion_reason = None;
        self.snooze_remaining = Duration::ZERO;
        self.drift.reset(self.focus_config.min_block_duration());
    }

    fn clear_ephemeral_state(&mut self) {
        self.needs_recovery_floor = false;
        self.pre_alert_emitted = false;
        self.thinking_remaining = Duration::ZERO;
        self.thinking_total = Duration::ZERO;
        self.break_suggestion = BreakSuggestionState::None;
        self.break_suggestion_reason = None;
    }

    fn maybe_stage_break_suggestion(&mut self) {
        if !self.focus_config.enabled
            || self.break_suggestion != BreakSuggestionState::None
            || !self.snooze_remaining.is_zero()
            || self.focus_block_elapsed < self.focus_config.min_block_duration()
        {
            return;
        }
        let reason = match self.focus_config.mode {
            FocusMode::Fixed => {
                (self.focus_block_elapsed >= self.focus_config.target_block_duration())
                    .then_some(BreakSuggestionReason::FixedInterval)
            }
            FocusMode::Adaptive => {
                if self.focus_block_elapsed >= self.focus_config.max_block_duration() {
                    Some(BreakSuggestionReason::HardCeiling)
                } else if self.drift.should_suggest_break(
                    self.focus_block_elapsed,
                    self.budget.reserve_ratio(),
                    self.focus_config.drift_sensitivity,
                ) {
                    Some(BreakSuggestionReason::FocusDrift)
                } else {
                    None
                }
            }
        };
        if let Some(reason) = reason {
            self.break_suggestion = BreakSuggestionState::Pending;
            self.break_suggestion_reason = Some(reason);
        }
    }

    fn maybe_emit_break_suggestion(&mut self, events: &mut Vec<SessionEvent>) {
        if self.break_suggestion != BreakSuggestionState::Pending
            || !self.snooze_remaining.is_zero()
        {
            return;
        }
        let Some(reason) = self.break_suggestion_reason else {
            self.break_suggestion = BreakSuggestionState::None;
            return;
        };
        self.break_suggestion = BreakSuggestionState::Active;
        let next_block_count = self.completed_blocks_in_cycle.saturating_add(1);
        let (kind, duration) = self
            .focus_config
            .next_break_duration(next_block_count, self.focus_block_elapsed);
        events.push(SessionEvent::BreakSuggested {
            kind,
            duration,
            reason,
        });
    }

    fn dismiss_break_suggestion_with_cooldown(&mut self) -> Vec<SessionEvent> {
        self.break_suggestion = BreakSuggestionState::None;
        self.break_suggestion_reason = None;
        self.snooze_remaining = self.focus_config.snooze_duration();
        vec![SessionEvent::BreakSuggestionDismissed]
    }

    fn enter_nudging(&mut self, first_tone: NudgeTone, events: &mut Vec<SessionEvent>) {
        self.budget.reset_thinking_reserve();
        self.pre_alert_emitted = false;
        self.needs_recovery_floor = true;
        if self.focus_config.enabled {
            self.drift.cancel_active_burst();
            self.drift.record_nudge(self.focus_block_elapsed);
            self.maybe_stage_break_suggestion();
        }
        if let Some(ev) = self.transition_to(SessionState::Nudging) {
            events.push(ev);
        }
        events.push(SessionEvent::Nudge(
            self.nudge_policy.trigger_with_tone(first_tone),
        ));
        self.maybe_emit_break_suggestion(events);
    }

    fn maybe_emit_pre_alert(&mut self, events: &mut Vec<SessionEvent>) {
        if self.pre_alert_emitted {
            return;
        }
        let lead = self.preset_config().pre_alert_lead;
        if !lead.is_zero() && self.budget.remaining() <= lead {
            self.pre_alert_emitted = true;
            if self.focus_config.enabled {
                self.drift.record_pre_alert(self.focus_block_elapsed);
            }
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
