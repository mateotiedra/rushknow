use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk4::gdk::Display;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, Box as GtkBox, Button, Label, Orientation, PolicyType, ScrolledWindow,
    TextView, Window, WrapMode,
};

use crate::transcript::open_path_in_system;

/// Snapshot rendered inside [`TranscriptWindow`].
#[derive(Debug, Clone)]
pub struct TranscriptViewState {
    pub title_status: String,
    pub file_path: Option<PathBuf>,
    pub transcripts_dir: PathBuf,
    pub content: String,
    pub error_message: Option<String>,
    pub is_busy: bool,
}

impl TranscriptViewState {
    pub fn empty(transcripts_dir: PathBuf) -> Self {
        Self {
            title_status: "Aucun transcript pour le moment".to_string(),
            file_path: None,
            transcripts_dir,
            content: String::new(),
            error_message: None,
            is_busy: false,
        }
    }

    pub fn from_file(
        path: PathBuf,
        transcripts_dir: PathBuf,
        status_title: String,
        content: String,
        is_busy: bool,
    ) -> Self {
        Self {
            title_status: status_title,
            file_path: Some(path),
            transcripts_dir,
            content,
            error_message: None,
            is_busy,
        }
    }
}

/// Resizable viewer displaying the live or most recent session Markdown transcript.
pub struct TranscriptWindow {
    window: Window,
    status_label: Label,
    error_label: Label,
    text_view: TextView,
    open_file_btn: Button,
    copy_btn: Button,
    current_file: Rc<RefCell<Option<PathBuf>>>,
    transcripts_dir: Rc<RefCell<PathBuf>>,
}

impl TranscriptWindow {
    pub fn show(app: &Application, initial: &TranscriptViewState) -> Self {
        let window = Window::builder()
            .application(app)
            .title("Transcript Rushknow")
            .default_width(540)
            .default_height(460)
            .resizable(true)
            .modal(false)
            .build();
        window.add_css_class("rushknow-settings-window");

        let root = GtkBox::new(Orientation::Vertical, 10);
        root.add_css_class("rushknow-settings-root");

        let title = Label::new(Some("Transcript Rushknow"));
        title.set_halign(Align::Start);
        title.add_css_class("rushknow-settings-title");
        root.append(&title);

        let status_label = Label::new(Some(&initial.title_status));
        status_label.set_halign(Align::Start);
        status_label.set_wrap(true);
        status_label.add_css_class("rushknow-hint");
        root.append(&status_label);

        let error_label = Label::new(None);
        error_label.set_halign(Align::Start);
        error_label.set_wrap(true);
        error_label.add_css_class("rushknow-status-warn");
        error_label.set_visible(false);
        root.append(&error_label);

        let text_view = TextView::new();
        text_view.set_editable(false);
        text_view.set_cursor_visible(false);
        text_view.set_wrap_mode(WrapMode::WordChar);
        text_view.set_top_margin(10);
        text_view.set_bottom_margin(10);
        text_view.set_left_margin(12);
        text_view.set_right_margin(12);
        text_view.add_css_class("rushknow-transcript-view");

        let scroller = ScrolledWindow::builder()
            .hscrollbar_policy(PolicyType::Never)
            .vscrollbar_policy(PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .child(&text_view)
            .build();
        scroller.add_css_class("rushknow-transcript-scroll");
        root.append(&scroller);

        let current_file = Rc::new(RefCell::new(initial.file_path.clone()));
        let transcripts_dir = Rc::new(RefCell::new(initial.transcripts_dir.clone()));

        let btn_row = GtkBox::new(Orientation::Horizontal, 8);
        btn_row.set_halign(Align::End);

        let copy_btn = Button::with_label("Copier");
        copy_btn.add_css_class("rushknow-btn");
        {
            let tv = text_view.clone();
            let btn_clone = copy_btn.clone();
            copy_btn.connect_clicked(move |_| {
                let buf = tv.buffer();
                let start = buf.start_iter();
                let end = buf.end_iter();
                let text = buf.text(&start, &end, false);
                if let Some(display) = Display::default() {
                    display.clipboard().set_text(&text);
                }
                btn_clone.set_label("Copié ✓");
                let btn_reset = btn_clone.clone();
                glib::timeout_add_local_once(Duration::from_millis(1500), move || {
                    btn_reset.set_label("Copier");
                });
            });
        }
        btn_row.append(&copy_btn);

        let open_file_btn = Button::with_label("Ouvrir le fichier");
        open_file_btn.add_css_class("rushknow-btn");
        {
            let file_ref = Rc::clone(&current_file);
            let err_lbl = error_label.clone();
            open_file_btn.connect_clicked(move |_| {
                if let Some(path) = file_ref.borrow().as_ref() {
                    if let Err(err) = open_path_in_system(path) {
                        err_lbl.set_text(&err);
                        err_lbl.set_visible(true);
                    }
                }
            });
        }
        btn_row.append(&open_file_btn);

        let open_dir_btn = Button::with_label("Ouvrir le dossier");
        open_dir_btn.add_css_class("rushknow-btn");
        {
            let dir_ref = Rc::clone(&transcripts_dir);
            let err_lbl = error_label.clone();
            open_dir_btn.connect_clicked(move |_| {
                let dir = dir_ref.borrow().clone();
                if let Err(err) = fs::create_dir_all(&dir) {
                    err_lbl.set_text(&format!("Impossible de créer le dossier : {err}"));
                    err_lbl.set_visible(true);
                    return;
                }
                if let Err(err) = open_path_in_system(&dir) {
                    err_lbl.set_text(&err);
                    err_lbl.set_visible(true);
                }
            });
        }
        btn_row.append(&open_dir_btn);

        let close_btn = Button::with_label("Fermer");
        close_btn.add_css_class("rushknow-btn");
        let win_weak = window.downgrade();
        close_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                win.close();
            }
        });
        btn_row.append(&close_btn);

        root.append(&btn_row);
        window.set_child(Some(&root));

        let view = Self {
            window,
            status_label,
            error_label,
            text_view,
            open_file_btn,
            copy_btn,
            current_file,
            transcripts_dir,
        };
        view.update(initial);
        view.window.present();
        view
    }

    pub fn update(&self, state: &TranscriptViewState) {
        let status_text = if state.is_busy {
            format!("{} (transcription...)", state.title_status)
        } else {
            state.title_status.clone()
        };
        self.status_label.set_text(&status_text);

        if let Some(err) = &state.error_message {
            self.error_label.set_text(err);
            self.error_label.set_visible(true);
        } else {
            self.error_label.set_text("");
            self.error_label.set_visible(false);
        }

        let buf = self.text_view.buffer();
        let current_text = buf.text(&buf.start_iter(), &buf.end_iter(), false);
        let target = if state.content.is_empty() {
            "Aucun texte transcrit pour cette session."
        } else {
            state.content.as_str()
        };
        if current_text.as_str() != target {
            buf.set_text(target);
        }

        *self.current_file.borrow_mut() = state.file_path.clone();
        *self.transcripts_dir.borrow_mut() = state.transcripts_dir.clone();
        self.open_file_btn.set_sensitive(state.file_path.is_some());
        self.copy_btn.set_sensitive(!state.content.is_empty());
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
