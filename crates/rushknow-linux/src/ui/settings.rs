use std::cell::RefCell;
use std::rc::Rc;

use gtk4::prelude::*;
use gtk4::{
    Align, Application, Box as GtkBox, Button, Label, Orientation, ToggleButton, Window,
};
use rushknow_core::preset::Preset;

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

pub struct SettingsWindow {
    window: Window,
}

impl SettingsWindow {
    pub fn show<F, Q>(
        app: &Application,
        current_preset: Preset,
        diagnostics: AudioDiagnostics,
        on_preset_change: F,
        on_quit: Q,
    ) -> Self
    where
        F: Fn(Preset) + 'static,
        Q: Fn() + 'static,
    {
        let window = Window::builder()
            .application(app)
            .title("Réglages Rushknow")
            .default_width(380)
            .resizable(false)
            .modal(false)
            .build();
        window.add_css_class("rushknow-settings-window");

        let root = GtkBox::new(Orientation::Vertical, 14);
        root.add_css_class("rushknow-settings-root");

        let title = Label::new(Some("Réglages Rushknow"));
        title.set_halign(Align::Start);
        title.add_css_class("rushknow-settings-title");
        root.append(&title);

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

        let callback = Rc::new(RefCell::new(on_preset_change));
        for (btn, preset) in [
            (&btn_strict, Preset::Strict),
            (&btn_normal, Preset::Normal),
            (&btn_souple, Preset::Souple),
        ] {
            let cb = Rc::clone(&callback);
            let desc = desc_label.clone();
            btn.connect_toggled(move |toggle| {
                if toggle.is_active() {
                    desc.set_text(preset_description(preset));
                    (cb.borrow())(preset);
                }
            });
            btn_row.append(btn);
        }

        preset_card.append(&btn_row);
        preset_card.append(&desc_label);
        root.append(&preset_card);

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
        quit_btn.connect_clicked(move |_| on_quit());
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

        window.set_child(Some(&root));
        window.present();

        Self { window }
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

fn preset_description(preset: Preset) -> &'static str {
    match preset {
        Preset::Strict => {
            "Strict : délai de grâce court, recharge lente, relances fréquentes."
        }
        Preset::Normal => {
            "Normal : équilibre recommandé entre fluidité de parole et vigilance."
        }
        Preset::Souple => {
            "Souple : délai de grâce généreux, recharge rapide, relances espacées."
        }
    }
}
