use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, Box as GtkBox, Button, Entry, Label, Orientation, PasswordEntry,
    PolicyType, ProgressBar, ScrolledWindow, SpinButton, Switch, TextView, ToggleButton, Window,
    WrapMode,
};
use rushknow_core::config::{
    DriftSensitivity, FocusConfig, FocusMode, TranscriptionConfig, DEFAULT_TRANSCRIPTION_API_URL,
    DEFAULT_TRANSCRIPTION_MODEL,
};
use rushknow_core::preset::Preset;
use rushknow_core::session::SessionState;

use super::{
    apply_css_flag, apply_momentum_class, apply_pre_alert_class, apply_session_state_class,
    drift_sensitivity_description, drift_sensitivity_label, focus_mode_description,
    focus_mode_label, format_countdown, momentum_css_class, overlay_snooze_visible,
    session_state_label, session_ui_state, settings_toggle_control, think_control_visible,
    FocusSettingsVisibility, SessionUiSnapshot, TranscriptIndicatorState,
};
use crate::transcript::client::check_server_connection;
use crate::transcript::default_transcripts_dir;

#[derive(Debug, Clone)]
pub struct AudioDiagnostics {
    pub aec_active: bool,
    pub aec_status_label: String,
    pub aec_hint: Option<String>,
    pub mic_name: String,
}

impl Default for AudioDiagnostics {
    fn default() -> Self {
        Self {
            aec_active: false,
            aec_status_label: "Annulation d'écho non détectée".to_string(),
            aec_hint: None,
            mic_name: "Microphone par défaut".to_string(),
        }
    }
}

#[derive(Clone)]
pub struct SettingsCallbacks {
    pub on_toggle: Rc<dyn Fn()>,
    pub on_think: Rc<dyn Fn()>,
    pub on_snooze: Rc<dyn Fn()>,
    pub on_stop: Rc<dyn Fn()>,
    pub on_preset_change: Rc<dyn Fn(Preset)>,
    pub on_focus_change: Rc<dyn Fn(FocusConfig)>,
    pub on_transcription_change: Rc<dyn Fn(TranscriptionConfig)>,
    pub on_open_transcript: Rc<dyn Fn()>,
    pub on_open_transcripts_dir: Rc<dyn Fn(TranscriptionConfig)>,
    pub on_quit: Rc<dyn Fn()>,
}

pub struct SettingsWindow {
    window: Window,
    session_card: GtkBox,
    state_label: Label,
    budget_bar: ProgressBar,
    toggle_btn: Button,
    snooze_btn: Button,
    think_btn: Button,
    stop_btn: Button,
    transcript_btn: Button,
}

impl SettingsWindow {
    pub fn show(
        app: &Application,
        current_preset: Preset,
        current_focus: FocusConfig,
        current_transcription: TranscriptionConfig,
        diagnostics: AudioDiagnostics,
        callbacks: SettingsCallbacks,
    ) -> Self {
        let window = Window::builder()
            .application(app)
            .title("Rushknow")
            .default_width(450)
            .default_height(720)
            .resizable(true)
            .modal(false)
            .build();
        window.add_css_class("rushknow-settings-window");

        let root = GtkBox::new(Orientation::Vertical, 14);
        root.add_css_class("rushknow-settings-root");

        let title = Label::new(Some("Rushknow"));
        title.set_halign(Align::Start);
        title.add_css_class("rushknow-settings-title");
        root.append(&title);

        // Live session controls section
        let session_header = Label::new(Some("SESSION"));
        session_header.set_halign(Align::Start);
        session_header.add_css_class("rushknow-section-label");
        root.append(&session_header);

        let session_card = GtkBox::new(Orientation::Vertical, 10);
        session_card.add_css_class("rushknow-card");
        session_card.add_css_class("rushknow-session-card");
        session_card.add_css_class("state-idle");

        let status_row = GtkBox::new(Orientation::Horizontal, 8);
        let state_dot = GtkBox::new(Orientation::Horizontal, 0);
        state_dot.add_css_class("rushknow-state-dot");
        state_dot.set_halign(Align::Center);
        state_dot.set_valign(Align::Center);
        let state_label = Label::new(Some("Prêt"));
        state_label.add_css_class("rushknow-session-state-label");
        state_label.set_halign(Align::Start);
        status_row.append(&state_dot);
        status_row.append(&state_label);
        session_card.append(&status_row);

        let budget_bar = ProgressBar::new();
        budget_bar.add_css_class("rushknow-budget");
        budget_bar.set_orientation(Orientation::Horizontal);
        budget_bar.set_hexpand(true);
        budget_bar.set_size_request(-1, 8);
        session_card.append(&budget_bar);

        let controls_row = GtkBox::new(Orientation::Horizontal, 8);
        let toggle_btn = Button::with_label("▶ Démarrer");
        toggle_btn.add_css_class("rushknow-btn");
        toggle_btn.add_css_class("rushknow-btn-primary");
        toggle_btn.set_hexpand(true);
        toggle_btn.set_tooltip_text(Some("Démarrer la session"));
        {
            let on_toggle = Rc::clone(&callbacks.on_toggle);
            toggle_btn.connect_clicked(move |_| (on_toggle)());
        }
        controls_row.append(&toggle_btn);

        let snooze_btn = Button::with_label("⏱ Reporter");
        snooze_btn.add_css_class("rushknow-btn");
        snooze_btn.add_css_class("rushknow-btn-snooze");
        snooze_btn.set_tooltip_text(Some("Reporter la pause (snooze)"));
        snooze_btn.set_visible(false);
        {
            let on_snooze = Rc::clone(&callbacks.on_snooze);
            snooze_btn.connect_clicked(move |_| (on_snooze)());
        }
        controls_row.append(&snooze_btn);

        let think_btn = Button::with_label("💭 Réfléchir");
        think_btn.add_css_class("rushknow-btn");
        think_btn.add_css_class("rushknow-btn-think");
        think_btn.set_tooltip_text(Some("Ouvrir une fenêtre de réflexion silencieuse"));
        {
            let on_think = Rc::clone(&callbacks.on_think);
            think_btn.connect_clicked(move |_| (on_think)());
        }
        controls_row.append(&think_btn);

        let stop_btn = Button::with_label("■ Arrêter");
        stop_btn.add_css_class("rushknow-btn");
        stop_btn.add_css_class("rushknow-btn-stop");
        stop_btn.set_sensitive(false);
        stop_btn.set_tooltip_text(Some("Arrêter la session"));
        {
            let on_stop = Rc::clone(&callbacks.on_stop);
            stop_btn.connect_clicked(move |_| (on_stop)());
        }
        controls_row.append(&stop_btn);

        let transcript_btn = Button::with_label("📝 Transcript");
        transcript_btn.add_css_class("rushknow-btn");
        transcript_btn.set_tooltip_text(Some("Voir le transcript"));
        {
            let on_open_transcript = Rc::clone(&callbacks.on_open_transcript);
            transcript_btn.connect_clicked(move |_| (on_open_transcript)());
        }
        controls_row.append(&transcript_btn);

        session_card.append(&controls_row);
        root.append(&session_card);

        // Preset selector section
        let preset_header = Label::new(Some("PROFIL DE DIFFICULTÉ"));
        preset_header.set_halign(Align::Start);
        preset_header.add_css_class("rushknow-section-label");
        root.append(&preset_header);

        let preset_card = GtkBox::new(Orientation::Vertical, 10);
        preset_card.add_css_class("rushknow-card");

        let btn_row = GtkBox::new(Orientation::Horizontal, 8);
        btn_row.set_homogeneous(true);

        let btn_strict = ToggleButton::with_label("Strict");
        btn_strict.add_css_class("rushknow-preset-btn");
        let btn_normal = ToggleButton::with_label("Normal");
        btn_normal.add_css_class("rushknow-preset-btn");
        let btn_souple = ToggleButton::with_label("Souple");
        btn_souple.add_css_class("rushknow-preset-btn");

        btn_normal.set_group(Some(&btn_strict));
        btn_souple.set_group(Some(&btn_strict));

        let desc_label = Label::new(Some(preset_description(current_preset)));
        desc_label.set_halign(Align::Start);
        desc_label.set_wrap(true);
        desc_label.add_css_class("rushknow-hint");

        match current_preset {
            Preset::Strict => btn_strict.set_active(true),
            Preset::Normal => btn_normal.set_active(true),
            Preset::Souple => btn_souple.set_active(true),
        }

        for (btn, preset) in [
            (&btn_strict, Preset::Strict),
            (&btn_normal, Preset::Normal),
            (&btn_souple, Preset::Souple),
        ] {
            let cb = Rc::clone(&callbacks.on_preset_change);
            let desc = desc_label.clone();
            btn.connect_toggled(move |toggle| {
                if toggle.is_active() {
                    desc.set_text(preset_description(preset));
                    (cb)(preset);
                }
            });
            btn_row.append(btn);
        }

        preset_card.append(&btn_row);
        preset_card.append(&desc_label);
        root.append(&preset_card);

        // Adaptive Focus Blocks and Rest Breaks section
        root.append(&build_focus_section(&current_focus, &callbacks));

        // Transcription section
        root.append(&build_transcription_section(
            &current_transcription,
            &callbacks,
        ));

        // Audio / PipeWire AEC diagnostics section
        let audio_header = Label::new(Some("AUDIO & ANNULATION D'ÉCHO"));
        audio_header.set_halign(Align::Start);
        audio_header.add_css_class("rushknow-section-label");
        root.append(&audio_header);

        let audio_card = GtkBox::new(Orientation::Vertical, 8);
        audio_card.add_css_class("rushknow-card");

        let mic_title = Label::new(Some("Microphone actif"));
        mic_title.set_halign(Align::Start);
        mic_title.add_css_class("rushknow-hint");
        let mic_value = Label::new(Some(&diagnostics.mic_name));
        mic_value.set_halign(Align::Start);
        mic_value.set_wrap(true);

        let aec_title = Label::new(Some("PipeWire AEC"));
        aec_title.set_halign(Align::Start);
        aec_title.add_css_class("rushknow-hint");
        let aec_value = Label::new(Some(&diagnostics.aec_status_label));
        aec_value.set_halign(Align::Start);
        aec_value.set_wrap(true);
        if diagnostics.aec_active {
            aec_value.add_css_class("rushknow-status-ok");
        } else {
            aec_value.add_css_class("rushknow-status-warn");
        }

        audio_card.append(&mic_title);
        audio_card.append(&mic_value);
        audio_card.append(&aec_title);
        audio_card.append(&aec_value);

        if let Some(hint) = diagnostics.aec_hint {
            let hint_label = Label::new(Some(&hint));
            hint_label.set_halign(Align::Start);
            hint_label.set_wrap(true);
            hint_label.set_selectable(true);
            hint_label.add_css_class("rushknow-hint");
            audio_card.append(&hint_label);
        }

        root.append(&audio_card);

        // Action row (Quit / Close)
        let action_row = GtkBox::new(Orientation::Horizontal, 8);
        action_row.set_hexpand(true);

        let quit_btn = Button::with_label("Quitter Rushknow");
        quit_btn.add_css_class("rushknow-btn");
        quit_btn.add_css_class("rushknow-btn-stop");
        quit_btn.set_tooltip_text(Some("Fermer complètement l'application"));
        {
            let on_quit = Rc::clone(&callbacks.on_quit);
            quit_btn.connect_clicked(move |_| (on_quit)());
        }
        action_row.append(&quit_btn);

        let spacer = GtkBox::new(Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        action_row.append(&spacer);

        let close_btn = Button::with_label("Fermer");
        close_btn.add_css_class("rushknow-btn");
        let win_weak = window.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.close();
            }
        });
        action_row.append(&close_btn);
        root.append(&action_row);

        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .child(&root)
            .build();

        window.set_child(Some(&scroller));
        window.present();

        Self {
            window,
            session_card,
            state_label,
            budget_bar,
            toggle_btn,
            snooze_btn,
            think_btn,
            stop_btn,
            transcript_btn,
        }
    }

    pub fn update_session(&self, snapshot: &SessionUiSnapshot) {
        let meta = session_ui_state(snapshot.state);
        apply_session_state_class(&self.session_card, meta.css_class);
        apply_pre_alert_class(&self.session_card, snapshot.is_pre_alert);
        apply_momentum_class(
            &self.session_card,
            momentum_css_class(
                snapshot.state,
                snapshot.burst_momentum,
                snapshot.in_speech_burst,
            ),
        );
        if snapshot.state == SessionState::Thinking {
            if let Some(remaining) = snapshot.thinking_remaining {
                self.state_label
                    .set_text(&format!("Réflexion ({})", format_countdown(remaining)));
            } else {
                self.state_label.set_text(meta.label);
            }
            self.budget_bar
                .set_fraction(snapshot.thinking_progress.clamp(0.0, 1.0));
        } else if snapshot.state == SessionState::OnBreak {
            if let Some(remaining) = snapshot.break_remaining {
                self.state_label
                    .set_text(&format!("Pause ({})", format_countdown(remaining)));
            } else {
                self.state_label.set_text(meta.label);
            }
            self.budget_bar
                .set_fraction(snapshot.break_progress.clamp(0.0, 1.0));
        } else {
            self.state_label
                .set_text(session_state_label(snapshot.state, snapshot.focus_enabled));
            self.budget_bar
                .set_fraction(snapshot.budget_ratio.clamp(0.0, 1.0));
        }
        let (toggle_label, toggle_tooltip, is_break_suggested) = settings_toggle_control(
            snapshot.focus_enabled,
            snapshot.state,
            snapshot.break_suggestion,
        );
        self.toggle_btn.set_label(toggle_label);
        self.toggle_btn.set_tooltip_text(Some(toggle_tooltip));
        apply_css_flag(
            &self.toggle_btn,
            "rushknow-btn-break-suggested",
            is_break_suggested,
        );
        self.snooze_btn.set_visible(overlay_snooze_visible(
            snapshot.focus_enabled,
            snapshot.break_suggestion,
        ));
        self.think_btn
            .set_visible(think_control_visible(snapshot.state));
        self.stop_btn.set_sensitive(meta.stop_enabled);
    }

    pub fn update_transcript_indicator(&self, state: TranscriptIndicatorState) {
        let target = state.css_class();
        for class in ["rushknow-btn-transcribing", "rushknow-btn-error"] {
            if target != Some(class) && self.transcript_btn.has_css_class(class) {
                self.transcript_btn.remove_css_class(class);
            }
        }
        if let Some(css_class) = target {
            if !self.transcript_btn.has_css_class(css_class) {
                self.transcript_btn.add_css_class(css_class);
            }
        }
        self.transcript_btn.set_tooltip_text(Some(state.tooltip()));
    }

    pub fn is_visible(&self) -> bool {
        self.window.is_visible()
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn close(&self) {
        self.window.close();
    }
}

fn build_focus_section(current_focus: &FocusConfig, callbacks: &SettingsCallbacks) -> GtkBox {
    let section = GtkBox::new(Orientation::Vertical, 14);

    let header = Label::new(Some("BLOCS DE FOCUS & PAUSES"));
    header.set_halign(Align::Start);
    header.add_css_class("rushknow-section-label");
    section.append(&header);

    let card = GtkBox::new(Orientation::Vertical, 10);
    card.add_css_class("rushknow-card");

    let enable_row = GtkBox::new(Orientation::Horizontal, 8);
    let enable_label = Label::new(Some("Activer les blocs de focus adaptatifs"));
    enable_label.set_halign(Align::Start);
    enable_label.set_hexpand(true);
    let enable_switch = Switch::new();
    enable_switch.set_active(current_focus.enabled);
    enable_switch.set_valign(Align::Center);
    enable_row.append(&enable_label);
    enable_row.append(&enable_switch);
    card.append(&enable_row);

    let shared_box = GtkBox::new(Orientation::Vertical, 8);

    // Mode selector (Adaptive vs Fixed)
    shared_box.append(&field_label("Mode de rythme"));
    let mode_row = GtkBox::new(Orientation::Horizontal, 8);
    mode_row.set_homogeneous(true);
    let btn_adaptive = ToggleButton::with_label(focus_mode_label(FocusMode::Adaptive));
    btn_adaptive.add_css_class("rushknow-preset-btn");
    let btn_fixed = ToggleButton::with_label(focus_mode_label(FocusMode::Fixed));
    btn_fixed.add_css_class("rushknow-preset-btn");
    btn_fixed.set_group(Some(&btn_adaptive));
    mode_row.append(&btn_adaptive);
    mode_row.append(&btn_fixed);
    shared_box.append(&mode_row);

    let mode_desc = Label::new(Some(focus_mode_description(current_focus.mode)));
    mode_desc.set_halign(Align::Start);
    mode_desc.set_wrap(true);
    mode_desc.add_css_class("rushknow-hint");
    shared_box.append(&mode_desc);

    match current_focus.mode {
        FocusMode::Adaptive => btn_adaptive.set_active(true),
        FocusMode::Fixed => btn_fixed.set_active(true),
    }

    // Work duration bounds
    shared_box.append(&field_label("Durée des blocs de travail (minutes)"));
    let min_block_spin = int_spin(current_focus.min_block_mins, 1, 180);
    let target_block_spin = int_spin(current_focus.target_block_mins, 1, 180);
    let max_block_spin = int_spin(current_focus.max_block_mins, 1, 240);
    shared_box.append(&spin_row("Minimum", &min_block_spin));
    shared_box.append(&spin_row("Cible", &target_block_spin));
    shared_box.append(&spin_row("Plafond", &max_block_spin));

    // Adaptive-only controls (Drift sensitivity + proportional short break)
    let adaptive_box = GtkBox::new(Orientation::Vertical, 8);
    adaptive_box.append(&field_label("Sensibilité de dérive de concentration"));
    let sens_row = GtkBox::new(Orientation::Horizontal, 8);
    sens_row.set_homogeneous(true);
    let btn_gentle = ToggleButton::with_label(drift_sensitivity_label(DriftSensitivity::Gentle));
    btn_gentle.add_css_class("rushknow-preset-btn");
    let btn_sens_normal =
        ToggleButton::with_label(drift_sensitivity_label(DriftSensitivity::Normal));
    btn_sens_normal.add_css_class("rushknow-preset-btn");
    let btn_sensitive =
        ToggleButton::with_label(drift_sensitivity_label(DriftSensitivity::Sensitive));
    btn_sensitive.add_css_class("rushknow-preset-btn");
    btn_sens_normal.set_group(Some(&btn_gentle));
    btn_sensitive.set_group(Some(&btn_gentle));
    sens_row.append(&btn_gentle);
    sens_row.append(&btn_sens_normal);
    sens_row.append(&btn_sensitive);
    adaptive_box.append(&sens_row);

    let sens_desc = Label::new(Some(drift_sensitivity_description(
        current_focus.drift_sensitivity,
    )));
    sens_desc.set_halign(Align::Start);
    sens_desc.set_wrap(true);
    sens_desc.add_css_class("rushknow-hint");
    adaptive_box.append(&sens_desc);

    match current_focus.drift_sensitivity {
        DriftSensitivity::Gentle => btn_gentle.set_active(true),
        DriftSensitivity::Normal => btn_sens_normal.set_active(true),
        DriftSensitivity::Sensitive => btn_sensitive.set_active(true),
    }

    adaptive_box.append(&field_label("Pause courte adaptative"));
    let ratio_pct = (current_focus.short_break_ratio * 100.0).round().clamp(5.0, 100.0) as u32;
    let short_ratio_spin = int_spin_step(ratio_pct, 5, 100, 5);
    let short_min_spin = int_spin(current_focus.short_break_min_mins, 1, 60);
    let short_max_spin = int_spin(current_focus.short_break_max_mins, 1, 60);
    adaptive_box.append(&spin_row("Ratio (%)", &short_ratio_spin));
    adaptive_box.append(&spin_row("Minimum (min)", &short_min_spin));
    adaptive_box.append(&spin_row("Maximum (min)", &short_max_spin));
    shared_box.append(&adaptive_box);

    // Fixed-only controls
    let fixed_box = GtkBox::new(Orientation::Vertical, 8);
    fixed_box.append(&field_label("Pause courte fixe"));
    let fixed_short_spin = int_spin(current_focus.fixed_short_break_mins, 1, 60);
    fixed_box.append(&spin_row("Durée (min)", &fixed_short_spin));
    shared_box.append(&fixed_box);

    // Long break & timers
    shared_box.append(&field_label("Pause longue et délais"));
    let long_break_spin = int_spin(current_focus.long_break_mins, 1, 120);
    let blocks_before_long_spin = int_spin(current_focus.blocks_before_long_break, 0, 20);
    let snooze_spin = int_spin(current_focus.snooze_mins, 1, 60);
    let idle_timeout_spin = int_spin(current_focus.post_break_idle_mins, 1, 60);
    shared_box.append(&spin_row("Pause longue (min)", &long_break_spin));
    shared_box.append(&spin_row(
        "Blocs avant pause longue",
        &blocks_before_long_spin,
    ));
    shared_box.append(&spin_row("Report / snooze (min)", &snooze_spin));
    shared_box.append(&spin_row("Veille après pause (min)", &idle_timeout_spin));

    card.append(&shared_box);

    let status_label = Label::new(Some(""));
    status_label.set_halign(Align::Start);
    status_label.set_wrap(true);
    status_label.add_css_class("rushknow-hint");
    status_label.set_visible(false);
    card.append(&status_label);

    let initial_vis = FocusSettingsVisibility::from_config(current_focus);
    shared_box.set_visible(initial_vis.shared_controls_visible);
    adaptive_box.set_visible(initial_vis.adaptive_controls_visible);
    fixed_box.set_visible(initial_vis.fixed_controls_visible);

    let updating = Rc::new(Cell::new(false));
    let state_cfg = Rc::new(RefCell::new(current_focus.clone().normalized()));

    let emit_change: Rc<dyn Fn(bool)> = {
        let state_cfg = Rc::clone(&state_cfg);
        let updating = Rc::clone(&updating);
        let on_change = Rc::clone(&callbacks.on_focus_change);
        let shared_box = shared_box.clone();
        let adaptive_box = adaptive_box.clone();
        let fixed_box = fixed_box.clone();
        let mode_desc = mode_desc.clone();
        let sens_desc = sens_desc.clone();
        let min_block_spin = min_block_spin.clone();
        let target_block_spin = target_block_spin.clone();
        let max_block_spin = max_block_spin.clone();
        let short_ratio_spin = short_ratio_spin.clone();
        let short_min_spin = short_min_spin.clone();
        let short_max_spin = short_max_spin.clone();
        let status_label = status_label.clone();
        Rc::new(move |sync_spins: bool| {
            if updating.get() {
                return;
            }
            updating.set(true);
            let normalized = state_cfg.borrow().clone().normalized();
            *state_cfg.borrow_mut() = normalized.clone();

            if sync_spins {
                if min_block_spin.value_as_int() as u32 != normalized.min_block_mins {
                    min_block_spin.set_value(f64::from(normalized.min_block_mins));
                }
                if target_block_spin.value_as_int() as u32 != normalized.target_block_mins {
                    target_block_spin.set_value(f64::from(normalized.target_block_mins));
                }
                if max_block_spin.value_as_int() as u32 != normalized.max_block_mins {
                    max_block_spin.set_value(f64::from(normalized.max_block_mins));
                }
                let expected_pct = (normalized.short_break_ratio * 100.0).round();
                if (short_ratio_spin.value() - expected_pct).abs() >= 0.5 {
                    short_ratio_spin.set_value(expected_pct);
                }
                if short_min_spin.value_as_int() as u32 != normalized.short_break_min_mins {
                    short_min_spin.set_value(f64::from(normalized.short_break_min_mins));
                }
                if short_max_spin.value_as_int() as u32 != normalized.short_break_max_mins {
                    short_max_spin.set_value(f64::from(normalized.short_break_max_mins));
                }
            }

            let vis = FocusSettingsVisibility::from_config(&normalized);
            shared_box.set_visible(vis.shared_controls_visible);
            adaptive_box.set_visible(vis.adaptive_controls_visible);
            fixed_box.set_visible(vis.fixed_controls_visible);
            mode_desc.set_text(focus_mode_description(normalized.mode));
            sens_desc.set_text(drift_sensitivity_description(normalized.drift_sensitivity));

            (on_change)(normalized.clone());
            set_status(
                &status_label,
                if normalized.enabled {
                    "Réglages enregistrés ✓"
                } else {
                    "Blocs de focus désactivés"
                },
                false,
            );
            updating.set(false);
        })
    };

    // Enable/disable switch
    {
        let state_cfg = Rc::clone(&state_cfg);
        let emit = Rc::clone(&emit_change);
        enable_switch.connect_state_set(move |sw, active| {
            sw.set_state(active);
            state_cfg.borrow_mut().enabled = active;
            emit(false);
            glib::Propagation::Stop
        });
    }

    // Mode toggle buttons
    for (btn, mode) in [
        (&btn_adaptive, FocusMode::Adaptive),
        (&btn_fixed, FocusMode::Fixed),
    ] {
        let state_cfg = Rc::clone(&state_cfg);
        let emit = Rc::clone(&emit_change);
        btn.connect_toggled(move |toggle| {
            if toggle.is_active() {
                state_cfg.borrow_mut().mode = mode;
                emit(false);
            }
        });
    }

    // Drift sensitivity toggle buttons
    for (btn, sens) in [
        (&btn_gentle, DriftSensitivity::Gentle),
        (&btn_sens_normal, DriftSensitivity::Normal),
        (&btn_sensitive, DriftSensitivity::Sensitive),
    ] {
        let state_cfg = Rc::clone(&state_cfg);
        let emit = Rc::clone(&emit_change);
        btn.connect_toggled(move |toggle| {
            if toggle.is_active() {
                state_cfg.borrow_mut().drift_sensitivity = sens;
                emit(false);
            }
        });
    }

    // Spin buttons
    connect_u32_spin(&min_block_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.min_block_mins = v;
    });
    connect_u32_spin(&target_block_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.target_block_mins = v;
    });
    connect_u32_spin(&max_block_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.max_block_mins = v;
    });
    {
        let state_cfg = Rc::clone(&state_cfg);
        let emit = Rc::clone(&emit_change);
        short_ratio_spin.connect_value_changed(move |spin| {
            state_cfg.borrow_mut().short_break_ratio = (spin.value() / 100.0).clamp(0.05, 1.0);
            emit(true);
        });
    }
    connect_u32_spin(&short_min_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.short_break_min_mins = v;
    });
    connect_u32_spin(&short_max_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.short_break_max_mins = v;
    });
    connect_u32_spin(&fixed_short_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.fixed_short_break_mins = v;
    });
    connect_u32_spin(&long_break_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.long_break_mins = v;
    });
    connect_u32_spin(
        &blocks_before_long_spin,
        &state_cfg,
        &emit_change,
        |cfg, v| {
            cfg.blocks_before_long_break = v;
        },
    );
    connect_u32_spin(&snooze_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.snooze_mins = v;
    });
    connect_u32_spin(&idle_timeout_spin, &state_cfg, &emit_change, |cfg, v| {
        cfg.post_break_idle_mins = v;
    });

    section.append(&card);
    section
}

fn int_spin(value: u32, min: u32, max: u32) -> SpinButton {
    int_spin_step(value, min, max, 1)
}

fn int_spin_step(value: u32, min: u32, max: u32, step: u32) -> SpinButton {
    let spin = SpinButton::with_range(f64::from(min), f64::from(max), f64::from(step));
    spin.set_numeric(true);
    spin.set_value(f64::from(value.clamp(min, max)));
    spin.set_width_chars(4);
    spin
}

fn spin_row(label_text: &str, spin: &SpinButton) -> GtkBox {
    let row = GtkBox::new(Orientation::Horizontal, 8);
    let label = Label::new(Some(label_text));
    label.set_halign(Align::Start);
    label.set_hexpand(true);
    label.add_css_class("rushknow-hint");
    row.append(&label);
    row.append(spin);
    row
}

fn connect_u32_spin(
    spin: &SpinButton,
    state_cfg: &Rc<RefCell<FocusConfig>>,
    emit_change: &Rc<dyn Fn(bool)>,
    setter: impl Fn(&mut FocusConfig, u32) + 'static,
) {
    let state_cfg = Rc::clone(state_cfg);
    let emit = Rc::clone(emit_change);
    spin.connect_value_changed(move |s| {
        let v = s.value_as_int().max(0) as u32;
        setter(&mut state_cfg.borrow_mut(), v);
        emit(true);
    });
}

fn build_transcription_section(
    current_transcription: &TranscriptionConfig,
    callbacks: &SettingsCallbacks,
) -> GtkBox {
    let section = GtkBox::new(Orientation::Vertical, 14);

    let stt_header = Label::new(Some("TRANSCRIPTION (OPENAI / SPEACHES)"));
    stt_header.set_halign(Align::Start);
    stt_header.add_css_class("rushknow-section-label");
    section.append(&stt_header);

    let stt_card = GtkBox::new(Orientation::Vertical, 8);
    stt_card.add_css_class("rushknow-card");

    let enable_row = GtkBox::new(Orientation::Horizontal, 8);
    let enable_label = Label::new(Some("Activer la transcription"));
    enable_label.set_halign(Align::Start);
    enable_label.set_hexpand(true);
    let enable_switch = Switch::new();
    enable_switch.set_active(current_transcription.enabled);
    enable_switch.set_valign(Align::Center);
    enable_row.append(&enable_label);
    enable_row.append(&enable_switch);
    stt_card.append(&enable_row);

    let url_entry = Entry::new();
    url_entry.set_text(&current_transcription.api_base_url);
    url_entry.set_placeholder_text(Some(DEFAULT_TRANSCRIPTION_API_URL));
    url_entry.add_css_class("rushknow-entry");
    stt_card.append(&field_label("URL du serveur OpenAI"));
    stt_card.append(&url_entry);

    let model_entry = Entry::new();
    model_entry.set_text(&current_transcription.model);
    model_entry.set_placeholder_text(Some(DEFAULT_TRANSCRIPTION_MODEL));
    model_entry.add_css_class("rushknow-entry");
    stt_card.append(&field_label("Modèle"));
    stt_card.append(&model_entry);

    let api_key_entry = PasswordEntry::new();
    api_key_entry.set_show_peek_icon(true);
    api_key_entry.set_text(current_transcription.api_key.as_deref().unwrap_or(""));
    api_key_entry.add_css_class("rushknow-entry");
    stt_card.append(&field_label("Clé API (optionnelle)"));
    stt_card.append(&api_key_entry);

    let lang_entry = Entry::new();
    lang_entry.set_text(&current_transcription.language);
    lang_entry.set_placeholder_text(Some("fr, en, ou vide pour auto"));
    lang_entry.add_css_class("rushknow-entry");
    stt_card.append(&field_label("Langue (ex : fr, en, ou vide pour auto)"));
    stt_card.append(&lang_entry);

    let keyterms_view = TextView::new();
    keyterms_view.set_wrap_mode(WrapMode::WordChar);
    keyterms_view.set_top_margin(6);
    keyterms_view.set_bottom_margin(6);
    keyterms_view.set_left_margin(8);
    keyterms_view.set_right_margin(8);
    keyterms_view
        .buffer()
        .set_text(&current_transcription.keyterms);
    keyterms_view.add_css_class("rushknow-transcript-view");
    let keyterms_scroll = ScrolledWindow::builder()
        .hscrollbar_policy(PolicyType::Never)
        .vscrollbar_policy(PolicyType::Automatic)
        .min_content_height(64)
        .child(&keyterms_view)
        .build();
    keyterms_scroll.add_css_class("rushknow-transcript-scroll");
    stt_card.append(&field_label(
        "Keyterms / Hotwords (séparés par virgule ou retour à la ligne)",
    ));
    stt_card.append(&keyterms_scroll);

    let dir_row = GtkBox::new(Orientation::Horizontal, 6);
    let dir_entry = Entry::new();
    let default_dir = default_transcripts_dir();
    let default_dir_str = default_dir.display().to_string();
    dir_entry.set_text(current_transcription.output_dir.as_deref().unwrap_or(""));
    dir_entry.set_placeholder_text(Some(&default_dir_str));
    dir_entry.set_hexpand(true);
    dir_entry.add_css_class("rushknow-entry");
    let open_dir_btn = Button::with_label("Ouvrir");
    open_dir_btn.add_css_class("rushknow-btn");
    dir_row.append(&dir_entry);
    dir_row.append(&open_dir_btn);
    stt_card.append(&field_label("Dossier des transcripts"));
    stt_card.append(&dir_row);

    let status_label = Label::new(Some(""));
    status_label.set_halign(Align::Start);
    status_label.set_wrap(true);
    status_label.add_css_class("rushknow-hint");
    status_label.set_visible(false);

    let collect_config = {
        let sw = enable_switch.clone();
        let url = url_entry.clone();
        let model = model_entry.clone();
        let key = api_key_entry.clone();
        let lang = lang_entry.clone();
        let kt = keyterms_view.clone();
        let dir = dir_entry.clone();
        Rc::new(move || {
            let api_key_raw = key.text().to_string();
            let dir_raw = dir.text().to_string();
            let buf = kt.buffer();
            let keyterms = buf
                .text(&buf.start_iter(), &buf.end_iter(), false)
                .to_string();
            TranscriptionConfig {
                enabled: sw.is_active(),
                api_base_url: url.text().trim().to_string(),
                model: model.text().trim().to_string(),
                api_key: non_empty_opt(&api_key_raw),
                language: lang.text().trim().to_string(),
                keyterms,
                output_dir: non_empty_opt(&dir_raw),
            }
        })
    };

    // Toggling the switch saves immediately.
    {
        let collect = Rc::clone(&collect_config);
        let on_change = Rc::clone(&callbacks.on_transcription_change);
        let st = status_label.clone();
        enable_switch.connect_state_set(move |sw, active| {
            sw.set_state(active);
            let mut cfg = collect();
            cfg.enabled = active;
            (on_change)(cfg);
            set_status(
                &st,
                if active {
                    "Transcription activée ✓"
                } else {
                    "Transcription désactivée"
                },
                false,
            );
            glib::Propagation::Stop
        });
    }

    // Open transcripts directory button.
    {
        let collect = Rc::clone(&collect_config);
        let on_open_dir = Rc::clone(&callbacks.on_open_transcripts_dir);
        open_dir_btn.connect_clicked(move |_| {
            (on_open_dir)(collect());
        });
    }

    let stt_actions = GtkBox::new(Orientation::Horizontal, 8);

    let save_btn = Button::with_label("Enregistrer");
    save_btn.add_css_class("rushknow-btn");
    save_btn.add_css_class("rushknow-btn-primary");
    {
        let collect = Rc::clone(&collect_config);
        let on_change = Rc::clone(&callbacks.on_transcription_change);
        let st = status_label.clone();
        save_btn.connect_clicked(move |_| {
            let cfg = collect();
            (on_change)(cfg);
            set_status(&st, "Réglages enregistrés ✓", false);
        });
    }
    stt_actions.append(&save_btn);

    let test_btn = Button::with_label("Tester le serveur");
    test_btn.add_css_class("rushknow-btn");
    {
        let collect = Rc::clone(&collect_config);
        let st = status_label.clone();
        let btn_clone = test_btn.clone();
        let testing = Rc::new(RefCell::new(false));
        test_btn.connect_clicked(move |_| {
            if *testing.borrow() {
                return;
            }
            *testing.borrow_mut() = true;
            btn_clone.set_sensitive(false);
            set_status(&st, "Test de connexion...", false);

            let cfg = collect();
            let (tx, rx) = mpsc::channel::<Result<String, String>>();
            thread::Builder::new()
                .name("rushknow-stt-test".to_string())
                .spawn(move || {
                    let _ = tx.send(check_server_connection(&cfg));
                })
                .ok();

            let st_poll = st.clone();
            let btn_poll = btn_clone.clone();
            let testing_poll = Rc::clone(&testing);
            glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
                Ok(Ok(msg)) => {
                    set_status(&st_poll, &format!("{msg} ✓"), false);
                    btn_poll.set_sensitive(true);
                    *testing_poll.borrow_mut() = false;
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    set_status(&st_poll, &err, true);
                    btn_poll.set_sensitive(true);
                    *testing_poll.borrow_mut() = false;
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    set_status(&st_poll, "Test interrompu.", true);
                    btn_poll.set_sensitive(true);
                    *testing_poll.borrow_mut() = false;
                    glib::ControlFlow::Break
                }
            });
        });
    }
    stt_actions.append(&test_btn);

    let view_btn = Button::with_label("Voir le transcript");
    view_btn.add_css_class("rushknow-btn");
    {
        let on_open = Rc::clone(&callbacks.on_open_transcript);
        view_btn.connect_clicked(move |_| {
            (on_open)();
        });
    }
    stt_actions.append(&view_btn);

    stt_card.append(&stt_actions);
    stt_card.append(&status_label);
    section.append(&stt_card);

    section
}

fn field_label(text: &str) -> Label {
    let lbl = Label::new(Some(text));
    lbl.set_halign(Align::Start);
    lbl.set_wrap(true);
    lbl.add_css_class("rushknow-hint");
    lbl
}

fn non_empty_opt(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn set_status(label: &Label, text: &str, is_error: bool) {
    label.remove_css_class("rushknow-status-ok");
    label.remove_css_class("rushknow-status-warn");
    label.add_css_class(if is_error {
        "rushknow-status-warn"
    } else {
        "rushknow-status-ok"
    });
    label.set_text(text);
    label.set_visible(true);
}

fn preset_description(preset: Preset) -> &'static str {
    match preset {
        Preset::Strict => {
            "Strict : base 15 s (+15 s réserve), réflexion 45 s, check-ins rapprochés."
        }
        Preset::Normal => {
            "Normal : base 20 s (+25 s réserve), réflexion 60 s, équilibre recommandé."
        }
        Preset::Souple => {
            "Souple : base 25 s (+35 s réserve), réflexion 90 s, check-ins espacés."
        }
    }
}
