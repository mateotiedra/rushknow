mod audio;
mod config_store;
mod ipc;
mod transcript;
mod transcript_controller;
mod ui;

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::Application;
use rushknow_core::config::{OverlayPosition, TranscriptionConfig};
use rushknow_core::preset::Preset;
use rushknow_core::{Session, SessionEvent, SessionState};

use audio::{detect_pipewire_aec_status, AecStatus, MicCapture, NudgePlayer, VadEngine};
use ipc::{send_command, IpcCommand, IpcServer};
use transcript::{open_path_in_system, resolve_transcripts_dir};
use transcript_controller::TranscriptController;
use ui::overlay::{OverlayCallbacks, OverlayWindow};
use ui::settings::{AudioDiagnostics, SettingsCallbacks, SettingsWindow};
use ui::transcript::TranscriptWindow;

const APP_ID: &str = "org.rushknow.Rushknow";
const TICK_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Debug, Parser)]
#[command(
    name = "rushknow",
    version,
    about = "Compagnon de révision orale avec jauge de silence et relances vocales"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<CliCommand>,
}

#[derive(Debug, Subcommand)]
enum CliCommand {
    /// Démarre, met en pause ou reprend la session en cours
    Toggle,
    /// Met la session active en pause
    Pause,
    /// Arrête la session en cours
    Stop,
    /// Affiche l'état actuel de la session
    Status,
}

impl From<CliCommand> for IpcCommand {
    fn from(value: CliCommand) -> Self {
        match value {
            CliCommand::Toggle => IpcCommand::Toggle,
            CliCommand::Pause => IpcCommand::Pause,
            CliCommand::Stop => IpcCommand::Stop,
            CliCommand::Status => IpcCommand::Status,
        }
    }
}

struct AppState {
    config: rushknow_core::config::AppConfig,
    session: Session,
    vad: VadEngine,
    player: NudgePlayer,
    _capture: Option<MicCapture>,
    diagnostics: AudioDiagnostics,
    overlay: Option<OverlayWindow>,
    settings_window: Option<SettingsWindow>,
    transcript_window: Option<TranscriptWindow>,
    transcript: TranscriptController,
    last_tick: Instant,
}

impl AppState {
    fn new(mute_flag: Arc<AtomicBool>) -> Self {
        let config = config_store::load_config();
        let session = Session::new(config.preset);
        let player = NudgePlayer::new(Arc::clone(&mute_flag));
        let transcript = TranscriptController::new(&config.transcription);

        let (capture, vad, diagnostics) = match MicCapture::start() {
            Ok(cap) => {
                let info = cap.mic_info().clone();
                let aec = cap.aec_status().clone();
                let buffer = cap.sample_buffer();
                let vad = VadEngine::from_buffer(buffer, Arc::clone(&mute_flag));
                let diag = build_diagnostics(
                    &aec,
                    format!(
                        "{} ({} Hz, {} ch)",
                        info.name, info.sample_rate, info.channels
                    ),
                );
                (Some(cap), vad, diag)
            }
            Err(err) => {
                let aec = detect_pipewire_aec_status();
                eprintln!("rushknow: capture micro indisponible ({err})");
                let diag = build_diagnostics(&aec, format!("Indisponible ({err})"));
                (None, VadEngine::new(Arc::clone(&mute_flag)), diag)
            }
        };

        Self {
            config,
            session,
            vad,
            player,
            _capture: capture,
            diagnostics,
            overlay: None,
            settings_window: None,
            transcript_window: None,
            transcript,
            last_tick: Instant::now(),
        }
    }

    fn toggle(&mut self) {
        match self.session.state() {
            SessionState::Idle => {
                self.session.start();
                self.transcript
                    .on_revision_started(&self.config.transcription, self.session.preset());
                self.refresh_transcript_window();
            }
            SessionState::Listening | SessionState::Speaking | SessionState::Nudging => {
                self.pause();
                return;
            }
            SessionState::Paused => {
                self.session.resume();
            }
        }
        self.refresh_overlay();
    }

    fn pause(&mut self) {
        self.session.pause();
        self.transcript
            .flush_pending_segment(&self.config.transcription);
        self.refresh_overlay();
    }

    fn stop(&mut self) {
        self.session.stop();
        self.transcript.finish_session(&self.config.transcription);
        self.refresh_overlay();
    }

    fn shutdown(&mut self) {
        self.transcript.shutdown(&self.config.transcription);
    }

    fn set_preset(&mut self, preset: Preset) {
        self.session.set_preset(preset);
        self.config.preset = preset;
        if let Err(err) = config_store::save_config(&self.config) {
            eprintln!("rushknow: impossible de sauvegarder la configuration : {err}");
        }
        self.refresh_overlay();
    }

    fn set_transcription_config(&mut self, cfg: TranscriptionConfig) {
        self.config.transcription = cfg;
        self.transcript.on_config_changed(
            &self.config.transcription,
            self.session.state(),
            self.session.preset(),
        );
        if let Err(err) = config_store::save_config(&self.config) {
            eprintln!("rushknow: impossible de sauvegarder la configuration STT : {err}");
        }
        self.refresh_transcript_window();
        self.refresh_overlay();
    }

    fn set_overlay_position(&mut self, pos: OverlayPosition) {
        self.config.overlay_position = pos;
        if let Err(err) = config_store::save_config(&self.config) {
            eprintln!("rushknow: impossible de sauvegarder la position : {err}");
        }
    }

    fn status_text(&self) -> String {
        let state = match self.session.state() {
            SessionState::Idle => "idle",
            SessionState::Listening => "listening",
            SessionState::Speaking => "speaking",
            SessionState::Nudging => "nudging",
            SessionState::Paused => "paused",
        };
        let remaining = self.session.remaining_budget().as_secs_f64();
        let ratio = (self.session.fill_ratio() * 100.0).round() as u32;
        let transcript = if self.config.transcription.is_ready() {
            "on"
        } else {
            "off"
        };
        format!(
            "state={state} preset={} budget={remaining:.1}s ({ratio}%) nudges={} transcript={transcript}",
            self.session.preset().label(),
            self.session.nudge_count()
        )
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;

        if self.transcript.drain_events(&self.config.transcription) {
            self.refresh_transcript_window();
        }

        if self.session.is_active() {
            let (signal, samples) = self.vad.poll_with_samples();
            self.transcript
                .on_audio_tick(dt, &samples, signal, &self.config.transcription);

            let events = self.session.tick(dt, signal);
            for event in events {
                if let SessionEvent::Nudge(nudge) = event {
                    self.transcript.record_nudge();
                    self.player.play_nudge(nudge.tone);
                }
            }
        } else {
            // Drain any stale audio while idle or paused without running transitions.
            let _ = self.vad.poll_with_samples();
        }

        self.refresh_overlay();
    }

    fn refresh_transcript_window(&self) {
        if let Some(win) = &self.transcript_window {
            if win.is_visible() {
                win.update(self.transcript.view_state());
            }
        }
    }

    fn refresh_overlay(&self) {
        if let Some(overlay) = &self.overlay {
            overlay.update(
                self.session.state(),
                self.session.fill_ratio(),
                self.session.remaining_budget().as_secs_f64(),
            );
            overlay.update_transcript_indicator(
                self.transcript.indicator_state(&self.config.transcription),
            );
        }
    }
}

fn build_diagnostics(aec: &AecStatus, mic_name: String) -> AudioDiagnostics {
    AudioDiagnostics {
        aec_active: aec.is_active(),
        aec_status_label: aec.label_fr().to_string(),
        aec_hint: aec.hint().map(str::to_string),
        mic_name,
    }
}

fn main() {
    let cli = Cli::parse();

    if let Some(cmd) = cli.command {
        match send_command(cmd.into()) {
            Ok(response) => {
                if !response.is_empty() {
                    println!("{response}");
                }
            }
            Err(err) => {
                eprintln!("rushknow: impossible de joindre l'instance en cours ({err})");
                std::process::exit(1);
            }
        }
        return;
    }

    let ipc_server = match IpcServer::start() {
        Ok(server) => Some(server),
        Err(err) => {
            eprintln!("rushknow: serveur IPC non démarré ({err})");
            None
        }
    };
    let ipc_server = Rc::new(RefCell::new(ipc_server));

    let app = Application::builder().application_id(APP_ID).build();

    let mute_flag = Arc::new(AtomicBool::new(false));
    let state = Rc::new(RefCell::new(AppState::new(mute_flag)));

    let ipc_for_activate = Rc::clone(&ipc_server);
    let state_for_activate = Rc::clone(&state);
    app.connect_activate(move |app| {
        if let Some(overlay) = &state_for_activate.borrow().overlay {
            overlay.present();
            return;
        }

        ui::load_css();

        let initial_pos = state_for_activate.borrow().config.overlay_position;

        let on_toggle = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().toggle())
        };
        let on_stop = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().stop())
        };
        let on_position_changed = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move |pos: OverlayPosition| state.borrow_mut().set_overlay_position(pos))
        };
        let on_transcript: Rc<dyn Fn()> = {
            let state = Rc::clone(&state_for_activate);
            let app_weak = app.downgrade();
            Rc::new(move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if let Some(win) = &state.borrow().transcript_window {
                    if win.is_visible() {
                        win.update(state.borrow().transcript.view_state());
                        win.present();
                        return;
                    }
                }
                let view_state = {
                    let mut s = state.borrow_mut();
                    let cfg = s.config.transcription.clone();
                    s.transcript.prepare_view_state(&cfg)
                };
                let win = TranscriptWindow::show(&app, &view_state);
                state.borrow_mut().transcript_window = Some(win);
            })
        };
        let on_settings = {
            let state = Rc::clone(&state_for_activate);
            let on_open_transcript = Rc::clone(&on_transcript);
            let app_weak = app.downgrade();
            Rc::new(move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if let Some(win) = &state.borrow().settings_window {
                    if win.is_visible() {
                        win.present();
                        return;
                    }
                }
                let (preset, transcription, diagnostics) = {
                    let s = state.borrow();
                    (
                        s.session.preset(),
                        s.config.transcription.clone(),
                        s.diagnostics.clone(),
                    )
                };
                let state_for_preset = Rc::clone(&state);
                let state_for_stt = Rc::clone(&state);
                let win = SettingsWindow::show(
                    &app,
                    preset,
                    transcription,
                    diagnostics,
                    SettingsCallbacks {
                        on_preset_change: Rc::new(move |new_preset| {
                            state_for_preset.borrow_mut().set_preset(new_preset);
                        }),
                        on_transcription_change: Rc::new(move |new_cfg| {
                            state_for_stt.borrow_mut().set_transcription_config(new_cfg);
                        }),
                        on_open_transcript: Rc::clone(&on_open_transcript),
                        on_open_transcripts_dir: Rc::new(|cfg| {
                            let dir = resolve_transcripts_dir(&cfg);
                            let _ = fs::create_dir_all(&dir);
                            if let Err(err) = open_path_in_system(&dir) {
                                eprintln!("rushknow: {err}");
                            }
                        }),
                    },
                );
                state.borrow_mut().settings_window = Some(win);
            })
        };

        let overlay = OverlayWindow::new(
            app,
            initial_pos,
            OverlayCallbacks {
                on_toggle,
                on_stop,
                on_transcript,
                on_settings,
                on_position_changed,
            },
        );

        {
            let mut s = state_for_activate.borrow_mut();
            s.overlay = Some(overlay);
            s.refresh_overlay();
        }

        let state_for_tick = Rc::clone(&state_for_activate);
        let ipc_for_tick = Rc::clone(&ipc_for_activate);
        glib::timeout_add_local(TICK_INTERVAL, move || {
            loop {
                let req = ipc_for_tick
                    .borrow()
                    .as_ref()
                    .and_then(IpcServer::try_recv);
                let Some(req) = req else {
                    break;
                };
                let reply = {
                    let mut s = state_for_tick.borrow_mut();
                    match req.command {
                        IpcCommand::Toggle => {
                            s.toggle();
                            s.status_text()
                        }
                        IpcCommand::Pause => {
                            s.pause();
                            s.status_text()
                        }
                        IpcCommand::Stop => {
                            s.stop();
                            s.status_text()
                        }
                        IpcCommand::Status => s.status_text(),
                    }
                };
                let _ = req.reply.send(reply);
            }

            state_for_tick.borrow_mut().tick();
            glib::ControlFlow::Continue
        });
    });

    // Ensure CLI args already parsed by clap don't trip GTK's argument parser.
    let exit_code = app.run_with_args::<&str>(&[]);
    state.borrow_mut().shutdown();
    std::process::exit(exit_code.value());
}
