mod audio;
mod config_store;
mod ipc;
mod ui;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::Application;
use rushknow_core::config::OverlayPosition;
use rushknow_core::preset::Preset;
use rushknow_core::{Session, SessionEvent, SessionState, VadPort, VadSignal};

use audio::{detect_pipewire_aec_status, AecStatus, MicCapture, NudgePlayer, VadEngine};
use ipc::{send_command, IpcCommand, IpcServer};
use ui::overlay::{OverlayCallbacks, OverlayWindow};
use ui::settings::{AudioDiagnostics, SettingsWindow};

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
    /// Ferme complètement le programme
    Quit,
}

impl From<CliCommand> for IpcCommand {
    fn from(value: CliCommand) -> Self {
        match value {
            CliCommand::Toggle => IpcCommand::Toggle,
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
    quitting: bool,
    last_tick: Instant,
}

impl AppState {
    fn new(mute_flag: Arc<AtomicBool>) -> Self {
        let config = config_store::load_config();
        let session = Session::new(config.preset);
        let player = NudgePlayer::new(Arc::clone(&mute_flag));

        let (capture, vad, diagnostics) = match MicCapture::start() {
            Ok(cap) => {
                let info = cap.mic_info().clone();
                let aec = cap.aec_status().clone();
                let buffer = cap.sample_buffer();
                let vad = VadEngine::from_buffer(buffer, Arc::clone(&mute_flag));
                let diag = build_diagnostics(
                    &aec,
                    format!("{} ({} Hz, {} ch)", info.name, info.sample_rate, info.channels),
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
            quitting: false,
            last_tick: Instant::now(),
        }
    }

    fn toggle(&mut self) {
        match self.session.state() {
            SessionState::Idle => {
                self.session.start();
            }
            SessionState::Listening | SessionState::Speaking | SessionState::Nudging => {
                self.session.pause();
            }
            SessionState::Paused => {
                self.session.resume();
            }
        }
        self.refresh_overlay();
    }

    fn pause(&mut self) {
        self.session.pause();
        self.refresh_overlay();
    }

    fn stop(&mut self) {
        self.session.stop();
        self.refresh_overlay();
    }

    fn shutdown(&mut self) {
        self.quitting = true;
        self.session.stop();
        self.capture.take();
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
        format!(
            "state={state} preset={} budget={remaining:.1}s ({ratio}%) nudges={}",
            self.session.preset().label(),
            self.session.nudge_count()
        )
    }

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick);
        self.last_tick = now;

        let signal = if self.session.is_active() {
            self.vad.poll()
        } else {
            // Drain any stale audio while idle or paused without running transitions.
            let _ = self.vad.poll();
            VadSignal::Silence
        };

        if self.session.is_active() {
            let events = self.session.tick(dt, signal);
            for event in events {
                if let SessionEvent::Nudge(nudge) = event {
                    self.player.play_nudge(nudge.tone);
                }
            }
        }

        self.refresh_overlay();
    }

    fn refresh_overlay(&self) {
        if let Some(overlay) = &self.overlay {
            overlay.update(
                self.session.state(),
                self.session.fill_ratio(),
                self.session.remaining_budget().as_secs_f64(),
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
        let on_quit: Rc<dyn Fn()> = {
            let app_weak = app.downgrade();
            let state = Rc::clone(&state_for_activate);
            let ipc = Rc::clone(&ipc_for_activate);
            Rc::new(move || request_quit(&app_weak, &state, &ipc))
        };
        let on_settings = {
            let state = Rc::clone(&state_for_activate);
            let app_weak = app.downgrade();
            let on_quit = Rc::clone(&on_quit);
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
                let (preset, diagnostics) = {
                    let s = state.borrow();
                    (s.session.preset(), s.diagnostics.clone())
                };
                let state_for_preset = Rc::clone(&state);
                let on_quit_cb = Rc::clone(&on_quit);
                let win = SettingsWindow::show(
                    &app,
                    preset,
                    diagnostics,
                    move |new_preset| {
                        state_for_preset.borrow_mut().set_preset(new_preset);
                    },
                    move || (on_quit_cb)(),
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
                on_settings,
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
}
