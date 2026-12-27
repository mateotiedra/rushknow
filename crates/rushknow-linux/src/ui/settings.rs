use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, Box as GtkBox, Button, Entry, Label, Orientation, PasswordEntry,
    PolicyType, ProgressBar, ScrolledWindow, Switch, TextView, ToggleButton, Window, WrapMode,
};
use rushknow_core::config::{
    TranscriptionConfig, DEFAULT_TRANSCRIPTION_API_URL, DEFAULT_TRANSCRIPTION_MODEL,
};
use rushknow_core::preset::Preset;
use rushknow_core::session::SessionState;

use super::{
    apply_momentum_class, apply_pre_alert_class, apply_session_state_class, momentum_css_class,
    session_ui_state, TranscriptIndicatorState,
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
    pub on_stop: Rc<dyn Fn()>,
    pub on_preset_change: Rc<dyn Fn(Preset)>,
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
    stop_btn: Button,
    transcript_btn: Button,
}

impl SettingsWindow {
    pub fn show(
        app: &Application,
        current_preset: Preset,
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
        toggle_btn.set_tooltip_text(Some("Démarrer / Pause"));
        {
            let on_toggle = Rc::clone(&callbacks.on_toggle);
            toggle_btn.connect_clicked(move |_| (on_toggle)());
        }
        controls_row.append(&toggle_btn);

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
            stop_btn,
            transcript_btn,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_session(
        &self,
        state: SessionState,
        budget_ratio: f64,
        burst_momentum: f64,
        in_speech_burst: bool,
        is_pre_alert: bool,
        thinking_remaining: Option<Duration>,
        thinking_progress: f64,
    ) {
        let meta = session_ui_state(state);
        apply_session_state_class(&self.session_card, meta.css_class);
        apply_pre_alert_class(&self.session_card, is_pre_alert);
        apply_momentum_class(
            &self.session_card,
            momentum_css_class(state, burst_momentum, in_speech_burst),
        );
        if state == SessionState::Thinking {
            if let Some(remaining) = thinking_remaining {
                let secs = remaining.as_secs_f64().ceil() as u64;
                self.state_label.set_text(&format!("Réflexion ({secs} s)"));
            } else {
                self.state_label.set_text(meta.label);
            }
            self.budget_bar
                .set_fraction(thinking_progress.clamp(0.0, 1.0));
        } else {
            self.state_label.set_text(meta.label);
            self.budget_bar.set_fraction(budget_ratio.clamp(0.0, 1.0));
        }
        self.toggle_btn.set_label(meta.menu_toggle_label);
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
