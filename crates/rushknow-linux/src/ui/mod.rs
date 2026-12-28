pub mod overlay;
pub mod settings;
pub mod transcript;

use std::time::Duration;

use gtk4::gdk::Display;
use gtk4::prelude::WidgetExt;
use gtk4::{CssProvider, STYLE_PROVIDER_PRIORITY_APPLICATION, STYLE_PROVIDER_PRIORITY_USER};
use rushknow_core::config::{BreakKind, DriftSensitivity, FocusConfig, FocusMode};
use rushknow_core::session::{BreakSuggestionReason, BreakSuggestionState, SessionState};

const SESSION_STATE_CLASSES: [&str; 8] = [
    "state-idle",
    "state-listening",
    "state-speaking",
    "state-thinking",
    "state-nudging",
    "state-paused",
    "state-on-break",
    "state-awaiting-resume",
];

const MOMENTUM_CLASSES: [&str; 3] = [
    "momentum-warming",
    "momentum-building",
    "momentum-surge",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptIndicatorState {
    Disabled,
    Idle,
    Transcribing,
    Error,
}

impl TranscriptIndicatorState {
    pub fn css_class(self) -> Option<&'static str> {
        match self {
            Self::Disabled | Self::Idle => None,
            Self::Transcribing => Some("rushknow-btn-transcribing"),
            Self::Error => Some("rushknow-btn-error"),
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Disabled => "Transcript (désactivé dans les réglages)",
            Self::Idle => "Voir le transcript",
            Self::Transcribing => "Transcript (transcription en cours...)",
            Self::Error => "Transcript (erreur récente, cliquer pour voir)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionUiSnapshot {
    pub state: SessionState,
    pub budget_ratio: f64,
    pub burst_momentum: f64,
    pub in_speech_burst: bool,
    pub is_pre_alert: bool,
    pub thinking_remaining: Option<Duration>,
    pub thinking_progress: f64,
    pub focus_enabled: bool,
    pub focus_block_number: u32,
    pub focus_block_elapsed: Duration,
    pub focus_block_target: Duration,
    pub focus_block_progress: f64,
    pub break_kind: Option<BreakKind>,
    pub break_remaining: Option<Duration>,
    pub break_progress: f64,
    pub break_suggestion: BreakSuggestionState,
    pub break_suggestion_reason: Option<BreakSuggestionReason>,
    pub snooze_remaining: Duration,
}

impl SessionUiSnapshot {
    pub fn from_session(session: &rushknow_core::Session) -> Self {
        let state = session.state();
        Self {
            state,
            budget_ratio: session.fill_ratio(),
            burst_momentum: session.burst_momentum(),
            in_speech_burst: session.is_in_speech_burst(),
            is_pre_alert: session.is_pre_alert(),
            thinking_remaining: (state == SessionState::Thinking)
                .then(|| session.thinking_remaining()),
            thinking_progress: session.thinking_progress(),
            focus_enabled: session.focus_config().enabled,
            focus_block_number: session.focus_block_number(),
            focus_block_elapsed: session.focus_block_elapsed(),
            focus_block_target: session.focus_config().target_block_duration(),
            focus_block_progress: session.focus_block_progress(),
            break_kind: (state == SessionState::OnBreak)
                .then(|| session.break_kind())
                .flatten(),
            break_remaining: (state == SessionState::OnBreak).then(|| session.break_remaining()),
            break_progress: session.break_progress(),
            break_suggestion: session.break_suggestion_state(),
            break_suggestion_reason: session.break_suggestion_reason(),
            snooze_remaining: session.snooze_remaining(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionUiState {
    pub css_class: &'static str,
    pub label: &'static str,
    pub compact_toggle_icon: &'static str,
    pub menu_toggle_label: &'static str,
    pub stop_enabled: bool,
}

pub fn session_ui_state(state: SessionState) -> SessionUiState {
    match state {
        SessionState::Idle => SessionUiState {
            css_class: "state-idle",
            label: "Prêt",
            compact_toggle_icon: "▶",
            menu_toggle_label: "▶ Démarrer",
            stop_enabled: false,
        },
        SessionState::Listening => SessionUiState {
            css_class: "state-listening",
            label: "Écoute",
            compact_toggle_icon: "⏸",
            menu_toggle_label: "⏸ Pause",
            stop_enabled: true,
        },
        SessionState::Speaking => SessionUiState {
            css_class: "state-speaking",
            label: "Parole",
            compact_toggle_icon: "⏸",
            menu_toggle_label: "⏸ Pause",
            stop_enabled: true,
        },
        SessionState::Thinking => SessionUiState {
            css_class: "state-thinking",
            label: "Réflexion",
            compact_toggle_icon: "⏸",
            menu_toggle_label: "⏸ Pause",
            stop_enabled: true,
        },
        SessionState::Nudging => SessionUiState {
            css_class: "state-nudging",
            label: "Relance",
            compact_toggle_icon: "⏸",
            menu_toggle_label: "⏸ Pause",
            stop_enabled: true,
        },
        SessionState::Paused => SessionUiState {
            css_class: "state-paused",
            label: "En veille",
            compact_toggle_icon: "▶",
            menu_toggle_label: "▶ Reprendre",
            stop_enabled: true,
        },
        SessionState::OnBreak => SessionUiState {
            css_class: "state-on-break",
            label: "Pause",
            compact_toggle_icon: "▶",
            menu_toggle_label: "▶ Reprendre",
            stop_enabled: true,
        },
        SessionState::AwaitingResume => SessionUiState {
            css_class: "state-awaiting-resume",
            label: "Prêt à reprendre",
            compact_toggle_icon: "▶",
            menu_toggle_label: "▶ Reprendre",
            stop_enabled: true,
        },
    }
}

/// Returns the display label for a session state, distinguishing Standby (`"En veille"`)
/// from a manual pause when Focus Blocks are disabled (`"En pause"`).
pub fn session_state_label(state: SessionState, focus_enabled: bool) -> &'static str {
    if state == SessionState::Paused && !focus_enabled {
        "En pause"
    } else {
        session_ui_state(state).label
    }
}

/// Formats a remaining countdown duration concisely (e.g. `4m59` or `42s`).
pub fn format_countdown(remaining: Duration) -> String {
    let secs = remaining.as_secs_f64().ceil() as u64;
    if secs >= 60 {
        format!("{}m{:02}", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Unified overlay pause/resume control `(icon, tooltip, is_break_suggested)`.
pub fn overlay_toggle_control(
    focus_enabled: bool,
    state: SessionState,
    suggestion: BreakSuggestionState,
) -> (&'static str, &'static str, bool) {
    match state {
        SessionState::Idle => ("▶", "Démarrer la session", false),
        SessionState::OnBreak => ("▶", "Reprendre la session", false),
        SessionState::AwaitingResume => ("▶", "Reprendre le prochain bloc", false),
        SessionState::Paused => (
            "▶",
            if focus_enabled {
                "Sortir de veille"
            } else {
                "Reprendre la session"
            },
            false,
        ),
        SessionState::Listening
        | SessionState::Speaking
        | SessionState::Thinking
        | SessionState::Nudging => {
            if focus_enabled {
                match suggestion {
                    BreakSuggestionState::Active => ("☕", "Accepter la pause proposée", true),
                    BreakSuggestionState::Pending => {
                        ("☕", "Pause prête (en attente de fin de parole)", true)
                    }
                    BreakSuggestionState::None => ("⏸", "Pause", false),
                }
            } else {
                ("⏸", "Pause", false)
            }
        }
    }
}

/// Unified settings pause/resume control `(label, tooltip, is_break_suggested)`.
pub fn settings_toggle_control(
    focus_enabled: bool,
    state: SessionState,
    suggestion: BreakSuggestionState,
) -> (&'static str, &'static str, bool) {
    match state {
        SessionState::Idle => ("▶ Démarrer", "Démarrer la session", false),
        SessionState::OnBreak => ("▶ Reprendre", "Reprendre la session", false),
        SessionState::AwaitingResume => ("▶ Reprendre", "Reprendre le prochain bloc", false),
        SessionState::Paused => (
            "▶ Reprendre",
            if focus_enabled {
                "Sortir de veille"
            } else {
                "Reprendre la session"
            },
            false,
        ),
        SessionState::Listening
        | SessionState::Speaking
        | SessionState::Thinking
        | SessionState::Nudging => {
            if focus_enabled {
                match suggestion {
                    BreakSuggestionState::Active => {
                        ("☕ Pause", "Accepter la pause proposée", true)
                    }
                    BreakSuggestionState::Pending => {
                        ("☕ Pause", "Pause prête (en attente de fin de parole)", true)
                    }
                    BreakSuggestionState::None => ("⏸ Pause", "Mettre en pause", false),
                }
            } else {
                ("⏸ Pause", "Mettre en pause", false)
            }
        }
    }
}

/// Returns whether the Thinking Window (`💭`) control should be visible.
pub fn think_control_visible(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Idle
            | SessionState::Listening
            | SessionState::Speaking
            | SessionState::Thinking
            | SessionState::Nudging
    )
}

/// Returns whether the contextual Snooze button should be shown.
pub fn overlay_snooze_visible(focus_enabled: bool, suggestion: BreakSuggestionState) -> bool {
    focus_enabled
        && matches!(
            suggestion,
            BreakSuggestionState::Pending | BreakSuggestionState::Active
        )
}

/// Adds or removes a CSS class idempotently.
pub fn apply_css_flag(widget: &impl WidgetExt, class: &str, active: bool) {
    if active {
        if !widget.has_css_class(class) {
            widget.add_css_class(class);
        }
    } else if widget.has_css_class(class) {
        widget.remove_css_class(class);
    }
}

/// Visibility state of adaptive Focus Block and Rest Break settings controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusSettingsVisibility {
    pub shared_controls_visible: bool,
    pub adaptive_controls_visible: bool,
    pub fixed_controls_visible: bool,
}

impl FocusSettingsVisibility {
    pub fn from_config(cfg: &FocusConfig) -> Self {
        Self {
            shared_controls_visible: cfg.enabled,
            adaptive_controls_visible: cfg.enabled && cfg.mode == FocusMode::Adaptive,
            fixed_controls_visible: cfg.enabled && cfg.mode == FocusMode::Fixed,
        }
    }
}

pub fn focus_mode_label(mode: FocusMode) -> &'static str {
    match mode {
        FocusMode::Adaptive => "Adaptatif",
        FocusMode::Fixed => "Fixe",
    }
}

pub fn focus_mode_description(mode: FocusMode) -> &'static str {
    match mode {
        FocusMode::Adaptive => {
            "Adaptatif : détecte la dérive de concentration et propose une pause proportionnelle."
        }
        FocusMode::Fixed => {
            "Fixe : suggère une pause à la durée cible avec une durée de pause constante."
        }
    }
}

pub fn drift_sensitivity_label(sensitivity: DriftSensitivity) -> &'static str {
    match sensitivity {
        DriftSensitivity::Gentle => "Douce",
        DriftSensitivity::Normal => "Normale",
        DriftSensitivity::Sensitive => "Sensible",
    }
}

pub fn drift_sensitivity_description(sensitivity: DriftSensitivity) -> &'static str {
    match sensitivity {
        DriftSensitivity::Gentle => {
            "Douce : tolère davantage de pauses avant de suggérer une pause."
        }
        DriftSensitivity::Normal => {
            "Normale : équilibre recommandé pour la détection de dérive."
        }
        DriftSensitivity::Sensitive => {
            "Sensible : suggère une pause plus tôt dès que le rythme fléchit."
        }
    }
}

/// Applies the `is-pre-alert` CSS class idempotently.
pub fn apply_pre_alert_class(widget: &impl WidgetExt, active: bool) {
    if active {
        if !widget.has_css_class("is-pre-alert") {
            widget.add_css_class("is-pre-alert");
        }
    } else if widget.has_css_class("is-pre-alert") {
        widget.remove_css_class("is-pre-alert");
    }
}

/// Applies `target_class` idempotently so periodic ticks do not restart CSS transitions.
pub fn apply_session_state_class(widget: &impl WidgetExt, target_class: &str) {
    for class in SESSION_STATE_CLASSES {
        if class != target_class && widget.has_css_class(class) {
            widget.remove_css_class(class);
        }
    }
    if !widget.has_css_class(target_class) {
        widget.add_css_class(target_class);
    }
}

/// Maps the current speaking momentum to a CSS class for visual feedback.
pub fn momentum_css_class(
    state: SessionState,
    burst_momentum: f64,
    in_speech_burst: bool,
) -> Option<&'static str> {
    if state != SessionState::Speaking || burst_momentum <= 0.0 {
        return None;
    }
    if !in_speech_burst {
        return Some("momentum-warming");
    }
    if burst_momentum >= 0.75 {
        return Some("momentum-surge");
    }
    Some("momentum-building")
}

/// Applies `target_class` idempotently so periodic ticks do not restart CSS transitions.
pub fn apply_momentum_class(widget: &impl WidgetExt, target_class: Option<&str>) {
    for class in MOMENTUM_CLASSES {
        if target_class != Some(class) && widget.has_css_class(class) {
            widget.remove_css_class(class);
        }
    }
    if let Some(class) = target_class {
        if !widget.has_css_class(class) {
            widget.add_css_class(class);
        }
    }
}

pub fn load_css() {
    let provider = CssProvider::new();
    provider.load_from_data(include_str!("style.css"));

    // Keep overlay shell windows transparent even when user GTK4 themes paint all
    // windows opaque, without overriding the user's theme colors for widgets.
    let overlay_transparency_provider = CssProvider::new();
    overlay_transparency_provider.load_from_data(
        "window.rushknow-overlay-window,\n\
         window.rushknow-overlay-window.background,\n\
         window.rushknow-drag-canvas,\n\
         window.rushknow-drag-canvas.background {\n\
             background-color: transparent;\n\
             background-image: none;\n\
             box-shadow: none;\n\
         }\n",
    );

    if let Some(display) = Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        gtk4::style_context_add_provider_for_display(
            &display,
            &overlay_transparency_provider,
            STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_indicator_state_maps_css_and_tooltips() {
        assert_eq!(TranscriptIndicatorState::Disabled.css_class(), None);
        assert_eq!(TranscriptIndicatorState::Idle.css_class(), None);
        assert_eq!(
            TranscriptIndicatorState::Transcribing.css_class(),
            Some("rushknow-btn-transcribing")
        );
        assert_eq!(
            TranscriptIndicatorState::Error.css_class(),
            Some("rushknow-btn-error")
        );
        assert!(TranscriptIndicatorState::Disabled
            .tooltip()
            .contains("désactivé"));
        assert!(TranscriptIndicatorState::Idle.tooltip().contains("Voir"));
        assert!(TranscriptIndicatorState::Transcribing
            .tooltip()
            .contains("en cours"));
        assert!(TranscriptIndicatorState::Error
            .tooltip()
            .contains("erreur"));
    }

    #[test]
    fn session_ui_state_maps_all_variants() {
        let idle = session_ui_state(SessionState::Idle);
        assert_eq!(idle.css_class, "state-idle");
        assert_eq!(idle.label, "Prêt");
        assert_eq!(idle.compact_toggle_icon, "▶");
        assert_eq!(idle.menu_toggle_label, "▶ Démarrer");
        assert!(!idle.stop_enabled);

        let listening = session_ui_state(SessionState::Listening);
        assert_eq!(listening.css_class, "state-listening");
        assert_eq!(listening.label, "Écoute");
        assert_eq!(listening.compact_toggle_icon, "⏸");
        assert_eq!(listening.menu_toggle_label, "⏸ Pause");
        assert!(listening.stop_enabled);

        let speaking = session_ui_state(SessionState::Speaking);
        assert_eq!(speaking.css_class, "state-speaking");
        assert_eq!(speaking.label, "Parole");
        assert_eq!(speaking.compact_toggle_icon, "⏸");
        assert_eq!(speaking.menu_toggle_label, "⏸ Pause");
        assert!(speaking.stop_enabled);

        let thinking = session_ui_state(SessionState::Thinking);
        assert_eq!(thinking.css_class, "state-thinking");
        assert_eq!(thinking.label, "Réflexion");
        assert_eq!(thinking.compact_toggle_icon, "⏸");
        assert_eq!(thinking.menu_toggle_label, "⏸ Pause");
        assert!(thinking.stop_enabled);

        let nudging = session_ui_state(SessionState::Nudging);
        assert_eq!(nudging.css_class, "state-nudging");
        assert_eq!(nudging.label, "Relance");
        assert_eq!(nudging.compact_toggle_icon, "⏸");
        assert_eq!(nudging.menu_toggle_label, "⏸ Pause");
        assert!(nudging.stop_enabled);

        let paused = session_ui_state(SessionState::Paused);
        assert_eq!(paused.css_class, "state-paused");
        assert_eq!(paused.label, "En veille");
        assert_eq!(paused.compact_toggle_icon, "▶");
        assert_eq!(paused.menu_toggle_label, "▶ Reprendre");
        assert!(paused.stop_enabled);

        let on_break = session_ui_state(SessionState::OnBreak);
        assert_eq!(on_break.css_class, "state-on-break");
        assert_eq!(on_break.label, "Pause");
        assert_eq!(on_break.compact_toggle_icon, "▶");
        assert_eq!(on_break.menu_toggle_label, "▶ Reprendre");
        assert!(on_break.stop_enabled);

        let awaiting = session_ui_state(SessionState::AwaitingResume);
        assert_eq!(awaiting.css_class, "state-awaiting-resume");
        assert_eq!(awaiting.label, "Prêt à reprendre");
        assert_eq!(awaiting.compact_toggle_icon, "▶");
        assert_eq!(awaiting.menu_toggle_label, "▶ Reprendre");
        assert!(awaiting.stop_enabled);

        assert_eq!(session_state_label(SessionState::Paused, true), "En veille");
        assert_eq!(session_state_label(SessionState::Paused, false), "En pause");
        assert_eq!(format_countdown(Duration::from_secs(42)), "42s");
        assert_eq!(format_countdown(Duration::from_secs(299)), "4m59");
    }

    #[test]
    fn focus_block_and_break_ui_snapshot_helpers() {
        let mut session = rushknow_core::Session::new(rushknow_core::Preset::Normal);
        let idle = SessionUiSnapshot::from_session(&session);
        assert_eq!(idle.focus_block_number, 0);
        assert_eq!(idle.break_remaining, None);
        assert_eq!(idle.break_suggestion, BreakSuggestionState::None);
        assert_eq!(
            overlay_toggle_control(true, SessionState::Idle, BreakSuggestionState::None),
            ("▶", "Démarrer la session", false)
        );
        assert_eq!(
            overlay_toggle_control(false, SessionState::Listening, BreakSuggestionState::None),
            ("⏸", "Pause", false)
        );
        assert_eq!(
            overlay_toggle_control(false, SessionState::Speaking, BreakSuggestionState::Active),
            ("⏸", "Pause", false)
        );
        assert_eq!(
            settings_toggle_control(true, SessionState::Paused, BreakSuggestionState::None),
            ("▶ Reprendre", "Sortir de veille", false)
        );
        assert_eq!(
            settings_toggle_control(false, SessionState::Paused, BreakSuggestionState::None),
            ("▶ Reprendre", "Reprendre la session", false)
        );
        assert!(think_control_visible(SessionState::Idle));
        assert!(think_control_visible(SessionState::Listening));
        assert!(think_control_visible(SessionState::Speaking));
        assert!(!think_control_visible(SessionState::OnBreak));
        assert!(!think_control_visible(SessionState::Paused));
        assert!(!think_control_visible(SessionState::AwaitingResume));
        assert!(!overlay_snooze_visible(true, BreakSuggestionState::None));
        assert!(!overlay_snooze_visible(false, BreakSuggestionState::Active));

        session.start();
        session.tick(Duration::from_secs(12 * 60), rushknow_core::VadSignal::Speech);
        let active = SessionUiSnapshot::from_session(&session);
        assert_eq!(active.focus_block_number, 1);
        assert_eq!(active.focus_block_elapsed, Duration::from_secs(12 * 60));
        assert_eq!(
            overlay_toggle_control(true, SessionState::Speaking, BreakSuggestionState::None),
            ("⏸", "Pause", false)
        );

        // Reaching hard ceiling mid-speech exposes Pending discreet visual cue.
        session.tick(Duration::from_secs(38 * 60), rushknow_core::VadSignal::Speech);
        let pending = SessionUiSnapshot::from_session(&session);
        assert_eq!(pending.break_suggestion, BreakSuggestionState::Pending);
        assert!(overlay_snooze_visible(true, pending.break_suggestion));
        assert_eq!(
            overlay_toggle_control(true, pending.state, pending.break_suggestion),
            ("☕", "Pause prête (en attente de fin de parole)", true)
        );
        assert_eq!(
            settings_toggle_control(true, pending.state, pending.break_suggestion),
            (
                "☕ Pause",
                "Pause prête (en attente de fin de parole)",
                true
            )
        );

        // Returning to listening silence promotes suggestion to Active.
        session.tick(Duration::from_secs(2), rushknow_core::VadSignal::Silence);
        let suggested = SessionUiSnapshot::from_session(&session);
        assert_eq!(suggested.break_suggestion, BreakSuggestionState::Active);
        assert!(overlay_snooze_visible(true, suggested.break_suggestion));
        assert_eq!(
            overlay_toggle_control(true, suggested.state, suggested.break_suggestion),
            ("☕", "Accepter la pause proposée", true)
        );
        assert_eq!(
            settings_toggle_control(true, suggested.state, suggested.break_suggestion),
            ("☕ Pause", "Accepter la pause proposée", true)
        );

        // Snooze clears suggestion and surfaces cooldown.
        session.snooze();
        let snoozed = SessionUiSnapshot::from_session(&session);
        assert_eq!(snoozed.break_suggestion, BreakSuggestionState::None);
        assert_eq!(snoozed.snooze_remaining, Duration::from_secs(5 * 60));
        assert!(!overlay_snooze_visible(true, snoozed.break_suggestion));

        session.start_break();
        let on_break = SessionUiSnapshot::from_session(&session);
        assert_eq!(on_break.state, SessionState::OnBreak);
        assert_eq!(on_break.break_kind, Some(BreakKind::Short));
        assert_eq!(on_break.break_remaining, Some(Duration::from_secs(10 * 60)));
        assert_eq!(
            overlay_toggle_control(true, SessionState::OnBreak, BreakSuggestionState::None),
            ("▶", "Reprendre la session", false)
        );

        session.tick(Duration::from_secs(10 * 60), rushknow_core::VadSignal::Silence);
        let awaiting = SessionUiSnapshot::from_session(&session);
        assert_eq!(awaiting.state, SessionState::AwaitingResume);
        assert_eq!(awaiting.break_remaining, None);
        assert_eq!(
            overlay_toggle_control(true, SessionState::AwaitingResume, BreakSuggestionState::None),
            ("▶", "Reprendre le prochain bloc", false)
        );
    }

    #[test]
    fn momentum_css_class_maps_phases() {
        assert_eq!(momentum_css_class(SessionState::Idle, 0.5, true), None);
        assert_eq!(momentum_css_class(SessionState::Listening, 0.5, true), None);
        assert_eq!(momentum_css_class(SessionState::Speaking, 0.0, false), None);
        assert_eq!(
            momentum_css_class(SessionState::Speaking, 0.2, false),
            Some("momentum-warming")
        );
        assert_eq!(
            momentum_css_class(SessionState::Speaking, 0.4, true),
            Some("momentum-building")
        );
        assert_eq!(
            momentum_css_class(SessionState::Speaking, 0.75, true),
            Some("momentum-surge")
        );
        assert_eq!(
            momentum_css_class(SessionState::Speaking, 1.0, true),
            Some("momentum-surge")
        );
    }

    #[test]
    fn focus_settings_visibility_reflects_enabled_and_mode() {
        use rushknow_core::config::{FocusConfig, FocusMode};

        let adaptive = FocusConfig {
            enabled: true,
            mode: FocusMode::Adaptive,
            ..FocusConfig::default()
        };
        let vis = FocusSettingsVisibility::from_config(&adaptive);
        assert!(vis.shared_controls_visible);
        assert!(vis.adaptive_controls_visible);
        assert!(!vis.fixed_controls_visible);

        let fixed = FocusConfig {
            enabled: true,
            mode: FocusMode::Fixed,
            ..FocusConfig::default()
        };
        let vis = FocusSettingsVisibility::from_config(&fixed);
        assert!(vis.shared_controls_visible);
        assert!(!vis.adaptive_controls_visible);
        assert!(vis.fixed_controls_visible);

        let disabled = FocusConfig {
            enabled: false,
            mode: FocusMode::Adaptive,
            ..FocusConfig::default()
        };
        let vis = FocusSettingsVisibility::from_config(&disabled);
        assert!(!vis.shared_controls_visible);
        assert!(!vis.adaptive_controls_visible);
        assert!(!vis.fixed_controls_visible);
    }

    #[test]
    fn focus_mode_and_sensitivity_labels_and_descriptions() {
        use rushknow_core::config::{DriftSensitivity, FocusMode};

        assert_eq!(focus_mode_label(FocusMode::Adaptive), "Adaptatif");
        assert_eq!(focus_mode_label(FocusMode::Fixed), "Fixe");
        assert!(!focus_mode_description(FocusMode::Adaptive).is_empty());
        assert!(!focus_mode_description(FocusMode::Fixed).is_empty());

        assert_eq!(drift_sensitivity_label(DriftSensitivity::Gentle), "Douce");
        assert_eq!(drift_sensitivity_label(DriftSensitivity::Normal), "Normale");
        assert_eq!(
            drift_sensitivity_label(DriftSensitivity::Sensitive),
            "Sensible"
        );
        assert!(!drift_sensitivity_description(DriftSensitivity::Gentle).is_empty());
        assert!(!drift_sensitivity_description(DriftSensitivity::Normal).is_empty());
        assert!(!drift_sensitivity_description(DriftSensitivity::Sensitive).is_empty());
    }

    #[test]
    fn focus_config_normalized_enforces_ordered_bounds() {
        use rushknow_core::config::FocusConfig;

        let inverted = FocusConfig {
            min_block_mins: 40,
            target_block_mins: 20,
            max_block_mins: 30,
            short_break_ratio: 1.5,
            short_break_min_mins: 12,
            short_break_max_mins: 5,
            ..FocusConfig::default()
        };
        let normalized = inverted.normalized();
        assert_eq!(normalized.min_block_mins, 40);
        assert_eq!(normalized.target_block_mins, 40);
        assert_eq!(normalized.max_block_mins, 40);
        assert!((normalized.short_break_ratio - 1.0).abs() < f64::EPSILON);
        assert_eq!(normalized.short_break_min_mins, 12);
        assert_eq!(normalized.short_break_max_mins, 12);

        let low_ratio = FocusConfig {
            short_break_ratio: 0.0,
            ..FocusConfig::default()
        };
        assert!((low_ratio.normalized().short_break_ratio - 0.05).abs() < f64::EPSILON);
    }
}
