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
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::Application;
use rushknow_core::config::{BreakKind, FocusConfig, OverlayPosition, TranscriptionConfig};
use rushknow_core::preset::Preset;
use rushknow_core::{
    BreakSuggestionState, NudgeTone, Session, SessionEvent, SessionState, VadSignal, DEFAULT_SEED,
};

use audio::{detect_pipewire_aec_status, AecStatus, MicCapture, NudgePlayer, VadEngine, VadPollOutcome};
use ipc::{send_command, IpcCommand, IpcServer};
use transcript::{open_path_in_system, resolve_transcripts_dir};
use transcript_controller::TranscriptController;
use ui::overlay::{OverlayCallbacks, OverlayWindow};
use ui::settings::{AudioDiagnostics, SettingsCallbacks, SettingsWindow};
use ui::transcript::TranscriptWindow;
use ui::SessionUiSnapshot;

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
    /// Ouvre une fenêtre de réflexion silencieuse bornée
    Think {
        /// Durée en secondes (par défaut selon le preset actif)
        seconds: Option<u64>,
    },
    /// Démarre la pause unifiée (pause chronométrée si les blocs de focus sont actifs, veille sinon)
    Break,
    /// Reporte une suggestion de pause active (cooldown snooze)
    Snooze,
    /// Démarre la pause unifiée (pause chronométrée si les blocs de focus sont actifs, veille sinon)
    Pause,
    /// Arrête la session en cours
    Stop,
    /// Affiche l'état actuel de la session
    Status,
    /// Ferme complètement le programme
    Quit,
}

impl From<CliCommand> for IpcCommand {
    fn from(value: CliCommand) -> Self {
        match value {
            CliCommand::Toggle => IpcCommand::Toggle,
            CliCommand::Think { seconds } => IpcCommand::Think(seconds),
            CliCommand::Break => IpcCommand::Break,
            CliCommand::Snooze => IpcCommand::Snooze,
            CliCommand::Pause => IpcCommand::Pause,
            CliCommand::Stop => IpcCommand::Stop,
            CliCommand::Status => IpcCommand::Status,
            CliCommand::Quit => IpcCommand::Quit,
        }
    }
}

struct AppState {
    config: rushknow_core::config::AppConfig,
    session: Session,
    vad: VadEngine,
    player: NudgePlayer,
    capture: Option<MicCapture>,
    diagnostics: AudioDiagnostics,
    overlay: Option<OverlayWindow>,
    settings_window: Option<SettingsWindow>,
    transcript_window: Option<TranscriptWindow>,
    transcript: TranscriptController,
    quitting: bool,
    last_tick: Instant,
}

impl AppState {
    fn new(mute_flag: Arc<AtomicBool>) -> Self {
        let config = config_store::load_config();
        let runtime_seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(DEFAULT_SEED);
        let session = Session::new_with_focus(config.preset, runtime_seed, config.focus.clone());
        let player = NudgePlayer::new(Arc::clone(&mute_flag));
        let transcript = TranscriptController::new(&config.transcription);

        let (capture, vad, diagnostics) = match MicCapture::start() {
            Ok(cap) => {
                let info = cap.mic_info().clone();
                let aec = cap.aec_status().clone();
                let buffer = cap.sample_buffer();
                let mut vad = VadEngine::from_buffer(buffer, Arc::clone(&mute_flag));
                vad.set_barge_in_enabled(aec.is_active());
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
            capture,
            diagnostics,
            overlay: None,
            settings_window: None,
            transcript_window: None,
            transcript,
            quitting: false,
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
            SessionState::Listening
            | SessionState::Speaking
            | SessionState::Thinking
            | SessionState::Nudging => {
                self.pause();
                return;
            }
            SessionState::Paused
            | SessionState::OnBreak
            | SessionState::AwaitingResume => {
                let events = self.session.resume();
                self.handle_session_events(&events);
            }
        }
        self.refresh_overlay();
    }

    fn snooze(&mut self) {
        self.session.snooze();
        self.refresh_overlay();
    }

    fn handle_session_events(&mut self, events: &[SessionEvent]) {
        let has_break_suggestion = events
            .iter()
            .any(|event| matches!(event, SessionEvent::BreakSuggested { .. }));
        let break_expired = events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::StateChanged {
                    from: SessionState::OnBreak,
                    to: SessionState::AwaitingResume,
                }
            )
        });
        for event in events {
            match *event {
                SessionEvent::PreAlert => {
                    self.player.play_nudge(NudgeTone::PreAlert);
                }
                SessionEvent::Nudge(nudge) => {
                    self.transcript.record_nudge();
                    if !has_break_suggestion {
                        self.player.play_nudge(nudge.tone);
                    }
                }
                SessionEvent::BreakSuggested { .. } => {
                    self.player.play_break_suggestion();
                }
                SessionEvent::AutoPaused => {
                    self.transcript
                        .flush_pending_segment(&self.config.transcription);
                }
                SessionEvent::BreakStarted { .. } => {
                    self.transcript
                        .on_break_started(&self.config.transcription);
                }
                SessionEvent::BreakConfirmed { kind, duration } => {
                    self.transcript.append_break_marker(
                        &self.config.transcription,
                        kind,
                        duration,
                    );
                }
                SessionEvent::BreakEnded => {
                    self.transcript.on_break_ended();
                    if break_expired {
                        self.player.play_break_end();
                    }
                }
                SessionEvent::StateChanged {
                    from: SessionState::OnBreak,
                    ..
                } => {
                    self.transcript.on_break_ended();
                }
                SessionEvent::FocusBlockStarted { .. } => {
                    self.transcript.on_break_ended();
                }
                _ => {}
            }
        }
    }

    fn think(&mut self, seconds: Option<u64>) {
        self.player.stop();
        if self.session.state() == SessionState::Idle {
            self.transcript
                .on_revision_started(&self.config.transcription, self.session.preset());
            self.refresh_transcript_window();
        }
        let events = self.session.start_thinking(seconds.map(Duration::from_secs));
        self.handle_session_events(&events);
        self.refresh_overlay();
    }

    fn pause(&mut self) {
        self.player.stop();
        let events = self.session.pause();
        if events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::StateChanged {
                    to: SessionState::Paused,
                    ..
                }
            )
        }) {
            self.transcript
                .flush_pending_segment(&self.config.transcription);
        }
        self.handle_session_events(&events);
        self.refresh_overlay();
    }

    fn stop(&mut self) {
        self.player.stop();
        self.session.stop();
        self.transcript.finish_session(&self.config.transcription);
        self.refresh_overlay();
    }

    fn shutdown(&mut self) {
        self.quitting = true;
        self.player.stop();
        self.session.stop();
        self.transcript.shutdown(&self.config.transcription);
        self.capture.take();
        if let Some(transcript_win) = self.transcript_window.take() {
            transcript_win.close();
        }
        if let Some(settings) = self.settings_window.take() {
            settings.close();
        }
        if let Some(overlay) = self.overlay.take() {
            overlay.close();
        }
    }

    fn set_preset(&mut self, preset: Preset) {
        self.session.set_preset(preset);
        self.config.preset = preset;
        if let Err(err) = config_store::save_config(&self.config) {
            eprintln!("rushknow: impossible de sauvegarder la configuration : {err}");
        }
        self.refresh_overlay();
    }

    fn set_focus_config(&mut self, cfg: FocusConfig) {
        self.session.set_focus_config(cfg.clone());
        self.config.focus = cfg;
        if let Err(err) = config_store::save_config(&self.config) {
            eprintln!("rushknow: impossible de sauvegarder la configuration focus : {err}");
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
        format_session_status(&self.session, self.config.transcription.is_ready())
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;

        if self.transcript.drain_events(&self.config.transcription) {
            self.refresh_transcript_window();
        }

        if self.session.is_active() {
            let (signal, samples, session_dt) = match self.vad.poll_with_barge_in() {
                VadPollOutcome::Normal(signal, samples) => (signal, samples, dt),
                VadPollOutcome::Muted => (VadSignal::Muted, Vec::new(), dt),
                VadPollOutcome::BargeIn {
                    samples,
                    confirmed_duration,
                } => {
                    self.player.stop();
                    (VadSignal::Speech, samples, dt.max(confirmed_duration))
                }
            };
            self.transcript
                .on_audio_tick(dt, &samples, signal, &self.config.transcription);

            let events = self.session.tick(session_dt, signal);
            self.handle_session_events(&events);
        } else if self.session.state() == SessionState::AwaitingResume {
            let (signal, session_dt) = match self.vad.poll_with_barge_in() {
                VadPollOutcome::Normal(signal, _) => (signal, dt),
                VadPollOutcome::Muted => (VadSignal::Muted, dt),
                VadPollOutcome::BargeIn {
                    confirmed_duration, ..
                } => {
                    self.player.stop();
                    (VadSignal::Speech, dt.max(confirmed_duration))
                }
            };
            let events = self.session.tick(session_dt, signal);
            self.handle_session_events(&events);
        } else {
            // Drain any stale audio while idle, paused, or on break without running VAD transitions.
            let _ = self.vad.poll_with_barge_in();
            if matches!(
                self.session.state(),
                SessionState::Paused | SessionState::OnBreak
            ) {
                let events = self.session.tick(dt, VadSignal::Muted);
                self.handle_session_events(&events);
            }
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
        let snapshot = SessionUiSnapshot::from_session(&self.session);
        if let Some(overlay) = &self.overlay {
            overlay.update(&snapshot);
        }
        if let Some(settings) = &self.settings_window {
            if settings.is_visible() {
                settings.update_session(&snapshot);
                settings.update_transcript_indicator(
                    self.transcript.indicator_state(&self.config.transcription),
                );
            }
        }
    }
}

fn format_session_status(session: &Session, transcript_ready: bool) -> String {
    let state = match session.state() {
        SessionState::Idle => "idle",
        SessionState::Listening => "listening",
        SessionState::Speaking => "speaking",
        SessionState::Thinking => "thinking",
        SessionState::Nudging => "nudging",
        SessionState::Paused => "paused",
        SessionState::OnBreak => "on_break",
        SessionState::AwaitingResume => "awaiting_resume",
    };
    let remaining = session.remaining_budget().as_secs_f64();
    let ratio = (session.fill_ratio() * 100.0).round() as u32;
    let transcript = if transcript_ready { "on" } else { "off" };
    let mut line = format!(
        "state={state} preset={} budget={remaining:.1}s ({ratio}%)",
        session.preset().label(),
    );
    let reserve = session.thinking_reserve().as_secs_f64();
    if reserve > 0.0 {
        line.push_str(&format!(" reserve={reserve:.1}s"));
    }
    if session.state() == SessionState::Thinking {
        let think_secs = session.thinking_remaining().as_secs_f64().ceil() as u64;
        line.push_str(&format!(" think={think_secs}s"));
    }
    if session.focus_config().enabled && session.focus_block_number() > 0 {
        let block = session.focus_block_number();
        let elapsed_secs = session.focus_block_elapsed().as_secs();
        line.push_str(&format!(" block={block} block_elapsed={elapsed_secs}s"));
    }
    if session.state() == SessionState::OnBreak {
        let kind = match session.break_kind() {
            Some(BreakKind::Long) => "long",
            _ => "short",
        };
        let break_secs = session.break_remaining().as_secs_f64().ceil() as u64;
        line.push_str(&format!(" break={kind}:{break_secs}s"));
    }
    match session.break_suggestion_state() {
        BreakSuggestionState::None => {}
        BreakSuggestionState::Pending => line.push_str(" suggestion=pending"),
        BreakSuggestionState::Active => line.push_str(" suggestion=active"),
    }
    if !session.snooze_remaining().is_zero() {
        let snooze_secs = session.snooze_remaining().as_secs_f64().ceil() as u64;
        line.push_str(&format!(" snooze={snooze_secs}s"));
    }
    line.push_str(&format!(
        " nudges={} transcript={transcript}",
        session.nudge_count()
    ));
    line
}

fn build_diagnostics(aec: &AecStatus, mic_name: String) -> AudioDiagnostics {
    AudioDiagnostics {
        aec_active: aec.is_active(),
        aec_status_label: aec.label_fr().to_string(),
        aec_hint: aec.hint().map(str::to_string),
        mic_name,
    }
}

fn request_quit(
    app_weak: &glib::WeakRef<Application>,
    state: &Rc<RefCell<AppState>>,
    ipc_server: &Rc<RefCell<Option<IpcServer>>>,
) {
    state.borrow_mut().shutdown();
    ipc_server.borrow_mut().take();
    if let Some(app) = app_weak.upgrade() {
        app.quit();
    }
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();

    if let Some(cmd) = cli.command {
        return match send_command(cmd.into()) {
            Ok(response) => {
                if !response.is_empty() {
                    println!("{response}");
                }
                std::process::ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("rushknow: impossible de joindre l'instance en cours ({err})");
                std::process::ExitCode::FAILURE
            }
        };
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

    {
        let state_for_shutdown = Rc::clone(&state);
        let ipc_for_shutdown = Rc::clone(&ipc_server);
        app.connect_shutdown(move |_| {
            state_for_shutdown.borrow_mut().shutdown();
            ipc_for_shutdown.borrow_mut().take();
        });
    }

    let ipc_for_activate = Rc::clone(&ipc_server);
    let state_for_activate = Rc::clone(&state);
    app.connect_activate(move |app| {
        if let Some(overlay) = &state_for_activate.borrow().overlay {
            overlay.present();
            return;
        }

        ui::load_css();

        let initial_pos = state_for_activate.borrow().config.overlay_position;

        let on_toggle: Rc<dyn Fn()> = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().toggle())
        };
        let on_think: Rc<dyn Fn()> = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().think(None))
        };
        let on_snooze: Rc<dyn Fn()> = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().snooze())
        };
        let on_stop: Rc<dyn Fn()> = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move || state.borrow_mut().stop())
        };
        let on_position_changed = {
            let state = Rc::clone(&state_for_activate);
            Rc::new(move |pos: OverlayPosition| state.borrow_mut().set_overlay_position(pos))
        };
        let on_quit: Rc<dyn Fn()> = {
            let app_weak = app.downgrade();
            let state = Rc::clone(&state_for_activate);
            let ipc = Rc::clone(&ipc_for_activate);
            Rc::new(move || request_quit(&app_weak, &state, &ipc))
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
        let on_maximize = {
            let state = Rc::clone(&state_for_activate);
            let on_toggle = Rc::clone(&on_toggle);
            let on_think = Rc::clone(&on_think);
            let on_snooze = Rc::clone(&on_snooze);
            let on_stop = Rc::clone(&on_stop);
            let on_open_transcript = Rc::clone(&on_transcript);
            let app_weak = app.downgrade();
            let on_quit = Rc::clone(&on_quit);
            Rc::new(move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if let Some(win) = &state.borrow().settings_window {
                    if win.is_visible() {
                        let s = state.borrow();
                        let snapshot = SessionUiSnapshot::from_session(&s.session);
                        win.update_session(&snapshot);
                        win.update_transcript_indicator(
                            s.transcript.indicator_state(&s.config.transcription),
                        );
                        win.present();
                        return;
                    }
                }
                let (preset, focus, transcription, diagnostics, snapshot, transcript_indicator) = {
                    let s = state.borrow();
                    (
                        s.session.preset(),
                        s.config.focus.clone(),
                        s.config.transcription.clone(),
                        s.diagnostics.clone(),
                        SessionUiSnapshot::from_session(&s.session),
                        s.transcript.indicator_state(&s.config.transcription),
                    )
                };
                let state_for_preset = Rc::clone(&state);
                let state_for_focus = Rc::clone(&state);
                let state_for_stt = Rc::clone(&state);
                let on_quit_cb = Rc::clone(&on_quit);
                let win = SettingsWindow::show(
                    &app,
                    preset,
                    focus,
                    transcription,
                    diagnostics,
                    SettingsCallbacks {
                        on_toggle: Rc::clone(&on_toggle),
                        on_think: Rc::clone(&on_think),
                        on_snooze: Rc::clone(&on_snooze),
                        on_stop: Rc::clone(&on_stop),
                        on_preset_change: Rc::new(move |new_preset| {
                            state_for_preset.borrow_mut().set_preset(new_preset);
                        }),
                        on_focus_change: Rc::new(move |new_focus| {
                            state_for_focus.borrow_mut().set_focus_config(new_focus);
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
                        on_quit: on_quit_cb,
                    },
                );
                win.update_session(&snapshot);
                win.update_transcript_indicator(transcript_indicator);
                state.borrow_mut().settings_window = Some(win);
            })
        };

        let overlay = OverlayWindow::new(
            app,
            initial_pos,
            OverlayCallbacks {
                on_toggle,
                on_think,
                on_snooze,
                on_maximize,
                on_quit,
                on_position_changed,
            },
        );

        {
            let mut s = state_for_activate.borrow_mut();
            s.overlay = Some(overlay);
            s.refresh_overlay();
        }

        let app_weak_for_tick = app.downgrade();
        let state_for_tick = Rc::clone(&state_for_activate);
        let ipc_for_tick = Rc::clone(&ipc_for_activate);
        glib::timeout_add_local(TICK_INTERVAL, move || {
            if state_for_tick.borrow().quitting {
                return glib::ControlFlow::Break;
            }

            loop {
                let req = ipc_for_tick
                    .borrow()
                    .as_ref()
                    .and_then(IpcServer::try_recv);
                let Some(req) = req else {
                    break;
                };
                if req.command == IpcCommand::Quit {
                    state_for_tick.borrow_mut().quitting = true;
                    let _ = req.reply.send("quit".to_string());
                    let app_weak = app_weak_for_tick.clone();
                    let state = Rc::clone(&state_for_tick);
                    let ipc = Rc::clone(&ipc_for_tick);
                    glib::timeout_add_local_once(Duration::from_millis(40), move || {
                        request_quit(&app_weak, &state, &ipc);
                    });
                    return glib::ControlFlow::Break;
                }
                let reply = {
                    let mut s = state_for_tick.borrow_mut();
                    match req.command {
                        IpcCommand::Toggle => {
                            s.toggle();
                            s.status_text()
                        }
                        IpcCommand::Think(secs) => {
                            s.think(secs);
                            s.status_text()
                        }
                        IpcCommand::Break => {
                            s.pause();
                            s.status_text()
                        }
                        IpcCommand::Snooze => {
                            s.snooze();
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
                        IpcCommand::Quit => unreachable!(),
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
    ipc_server.borrow_mut().take();
    std::process::ExitCode::from(exit_code.value() as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_quit_subcommand() {
        let cli = Cli::try_parse_from(["rushknow", "quit"]).expect("quit should parse");
        assert!(matches!(cli.command, Some(CliCommand::Quit)));
        assert_eq!(IpcCommand::from(cli.command.unwrap()), IpcCommand::Quit);
    }

    #[test]
    fn cli_parses_think_subcommand() {
        let cli_default = Cli::try_parse_from(["rushknow", "think"]).expect("think should parse");
        assert_eq!(
            IpcCommand::from(cli_default.command.unwrap()),
            IpcCommand::Think(None)
        );

        let cli_secs =
            Cli::try_parse_from(["rushknow", "think", "90"]).expect("think 90 should parse");
        assert_eq!(
            IpcCommand::from(cli_secs.command.unwrap()),
            IpcCommand::Think(Some(90))
        );
    }

    #[test]
    fn cli_parses_break_subcommand() {
        let cli = Cli::try_parse_from(["rushknow", "break"]).expect("break should parse");
        assert_eq!(IpcCommand::from(cli.command.unwrap()), IpcCommand::Break);
    }

    #[test]
    fn cli_parses_snooze_subcommand() {
        let cli = Cli::try_parse_from(["rushknow", "snooze"]).expect("snooze should parse");
        assert_eq!(IpcCommand::from(cli.command.unwrap()), IpcCommand::Snooze);
    }

    #[test]
    fn status_reports_break_suggestion_and_snooze_state() {
        let mut session = Session::new(Preset::Normal);
        session.start();
        session.tick(Duration::from_secs(50 * 60), VadSignal::Speech);
        let pending = format_session_status(&session, true);
        assert!(pending.contains("suggestion=pending"));

        session.tick(Duration::from_secs(2), VadSignal::Silence);
        let active = format_session_status(&session, true);
        assert!(active.contains("suggestion=active"));

        session.snooze();
        let snoozed = format_session_status(&session, true);
        assert!(!snoozed.contains("suggestion="));
        assert!(snoozed.contains("snooze=300s"));
    }

    #[test]
    fn status_reports_focus_block_and_break_state() {
        let mut session = Session::new(Preset::Normal);
        assert!(format_session_status(&session, false).starts_with("state=idle "));

        session.start();
        session.tick(Duration::from_secs(90), VadSignal::Speech);
        let active = format_session_status(&session, true);
        assert!(active.contains("block=1"));
        assert!(active.contains("block_elapsed=90s"));

        session.start_break();
        let on_break = format_session_status(&session, true);
        assert!(on_break.contains("state=on_break"));
        assert!(on_break.contains("break=short:300s"));

        session.tick(Duration::from_secs(300), VadSignal::Silence);
        let awaiting = format_session_status(&session, true);
        assert!(awaiting.contains("state=awaiting_resume"));
    }
}
