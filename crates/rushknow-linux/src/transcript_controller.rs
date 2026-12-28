use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::Local;
use rushknow_core::config::{BreakKind, TranscriptionConfig};
use rushknow_core::preset::Preset;
use rushknow_core::transcript::{format_break_marker, format_session_header};
use rushknow_core::{SessionState, SpeechSegmenter, VadSignal};

use crate::transcript::{
    find_latest_transcript, make_session_file_path, resolve_transcripts_dir, TranscriptEvent,
    TranscriptWorker,
};
use crate::ui::TranscriptIndicatorState;
use crate::ui::transcript::TranscriptViewState;

/// Coordinates speech segmentation, background STT requests, and viewer state
/// across revision sessions.
pub struct TranscriptController {
    segmenter: SpeechSegmenter,
    transcriber: TranscriptWorker,
    active_session_id: Option<u64>,
    latest_session_id: u64,
    active_session_elapsed: Duration,
    session_total_nudges: u32,
    on_break: bool,
    view_state: TranscriptViewState,
}

impl TranscriptController {
    pub fn new(cfg: &TranscriptionConfig) -> Self {
        Self {
            segmenter: SpeechSegmenter::default(),
            transcriber: TranscriptWorker::new(),
            active_session_id: None,
            latest_session_id: 0,
            active_session_elapsed: Duration::ZERO,
            session_total_nudges: 0,
            on_break: false,
            view_state: load_latest_transcript_state(cfg),
        }
    }

    pub fn view_state(&self) -> &TranscriptViewState {
        &self.view_state
    }

    pub fn prepare_view_state(&mut self, cfg: &TranscriptionConfig) -> TranscriptViewState {
        if self.active_session_id.is_none() && self.view_state.content.trim().is_empty() {
            let preserved_error = self.view_state.error_message.take();
            self.view_state = load_latest_transcript_state(cfg);
            self.view_state.error_message = preserved_error;
        }
        self.view_state.clone()
    }

    pub fn on_revision_started(&mut self, cfg: &TranscriptionConfig, preset: Preset) {
        self.active_session_elapsed = Duration::ZERO;
        self.session_total_nudges = 0;
        self.on_break = false;
        self.segmenter.reset();
        self.begin_session(cfg, preset);
    }

    pub fn begin_session(&mut self, cfg: &TranscriptionConfig, preset: Preset) {
        if !cfg.is_ready() {
            self.active_session_id = None;
            return;
        }

        self.latest_session_id = self.latest_session_id.saturating_add(1);
        let session_id = self.latest_session_id;
        self.active_session_id = Some(session_id);
        self.segmenter.reset();

        let dir = resolve_transcripts_dir(cfg);
        let now = Local::now();
        let path = make_session_file_path(&dir, now);
        let header = format_session_header(
            &now.format("%Y-%m-%d %H:%M").to_string(),
            preset.label(),
            cfg.model.trim(),
            cfg.normalized_language(),
        );
        self.transcriber.start_session(session_id, path, header);

        self.view_state = TranscriptViewState {
            title_status: "Session en cours (en attente de parole...)".to_string(),
            file_path: None,
            transcripts_dir: dir,
            content: String::new(),
            error_message: None,
            is_busy: false,
        };
    }

    pub fn flush_pending_segment(&mut self, cfg: &TranscriptionConfig) {
        if let Some(session_id) = self.active_session_id {
            if cfg.is_ready() {
                if let Some(seg) = self.segmenter.flush() {
                    self.transcriber
                        .submit_segment(session_id, seg, cfg.clone());
                }
            }
        }
    }

    pub fn on_break_started(&mut self, cfg: &TranscriptionConfig) {
        self.flush_pending_segment(cfg);
        self.on_break = true;
    }

    pub fn append_break_marker(
        &mut self,
        cfg: &TranscriptionConfig,
        kind: BreakKind,
        duration: Duration,
    ) {
        if let Some(session_id) = self.active_session_id {
            if cfg.is_ready() {
                let marker = format_break_marker(kind, duration);
                self.transcriber.append_break_marker(session_id, marker);
            }
        }
    }

    pub fn on_break_ended(&mut self) {
        self.on_break = false;
        self.segmenter.reset();
    }

    pub fn finish_session(&mut self, cfg: &TranscriptionConfig) {
        self.flush_pending_segment(cfg);
        if let Some(session_id) = self.active_session_id.take() {
            self.transcriber.finish_session(
                session_id,
                self.active_session_elapsed.as_millis() as u64,
                self.session_total_nudges,
            );
        }
        self.on_break = false;
        self.segmenter.reset();
    }

    pub fn on_config_changed(
        &mut self,
        cfg: &TranscriptionConfig,
        session_state: SessionState,
        preset: Preset,
    ) {
        self.view_state.transcripts_dir = resolve_transcripts_dir(cfg);
        if cfg.is_ready()
            && self.active_session_id.is_none()
            && matches!(
                session_state,
                SessionState::Listening
                    | SessionState::Speaking
                    | SessionState::Thinking
                    | SessionState::Nudging
                    | SessionState::Paused
            )
        {
            self.begin_session(cfg, preset);
        }
    }

    pub fn on_audio_tick(
        &mut self,
        dt: Duration,
        samples: &[f32],
        signal: VadSignal,
        cfg: &TranscriptionConfig,
    ) {
        self.active_session_elapsed += dt;

        if self.on_break {
            return;
        }

        if let Some(session_id) = self.active_session_id {
            if cfg.is_ready() {
                if let Some(seg) = self.segmenter.push(
                    samples,
                    signal,
                    self.active_session_elapsed.as_millis() as u64,
                ) {
                    self.transcriber
                        .submit_segment(session_id, seg, cfg.clone());
                }
            }
        }
    }

    pub fn record_nudge(&mut self) {
        self.session_total_nudges = self.session_total_nudges.saturating_add(1);
    }

    pub fn drain_events(&mut self, cfg: &TranscriptionConfig) -> bool {
        let mut changed = false;
        while let Some(event) = self.transcriber.try_recv() {
            if self.apply_event(event, cfg) {
                changed = true;
            }
        }

        let busy = self.transcriber.pending_count() > 0;
        if self.view_state.is_busy != busy {
            self.view_state.is_busy = busy;
            changed = true;
        }

        changed
    }

    fn apply_event(&mut self, event: TranscriptEvent, cfg: &TranscriptionConfig) -> bool {
        if event.session_id() != self.latest_session_id {
            return false;
        }

        match event {
            TranscriptEvent::SegmentTranscribed {
                path,
                segment_count,
                full_markdown,
                ..
            }
            | TranscriptEvent::MarkerAppended {
                path,
                segment_count,
                full_markdown,
                ..
            } => {
                let title = format_file_title(&path, Some(segment_count));
                self.view_state = TranscriptViewState::from_file(
                    path,
                    resolve_transcripts_dir(cfg),
                    title,
                    full_markdown,
                    self.transcriber.pending_count() > 0,
                );
                true
            }
            TranscriptEvent::SessionFinished {
                path,
                segment_count,
                full_markdown,
                ..
            } => {
                if let (Some(p), Some(md)) = (path, full_markdown) {
                    let title = format_file_title(&p, Some(segment_count));
                    self.view_state = TranscriptViewState::from_file(
                        p,
                        resolve_transcripts_dir(cfg),
                        title,
                        md,
                        false,
                    );
                } else if self.view_state.content.trim().is_empty() {
                    let preserved_error = self.view_state.error_message.take();
                    self.view_state = load_latest_transcript_state(cfg);
                    self.view_state.error_message = preserved_error;
                }
                true
            }
            TranscriptEvent::Error { message, .. } => {
                eprintln!("rushknow-stt: {message}");
                self.view_state.error_message = Some(message);
                true
            }
        }
    }

    pub fn indicator_state(&self, cfg: &TranscriptionConfig) -> TranscriptIndicatorState {
        if self.view_state.error_message.is_some() {
            TranscriptIndicatorState::Error
        } else if !cfg.is_ready() {
            TranscriptIndicatorState::Disabled
        } else if self.transcriber.pending_count() > 0 {
            TranscriptIndicatorState::Transcribing
        } else {
            TranscriptIndicatorState::Idle
        }
    }

    pub fn shutdown(&mut self, cfg: &TranscriptionConfig) {
        self.finish_session(cfg);
        self.transcriber.shutdown();
    }
}

fn format_file_title(path: &Path, segment_count: Option<usize>) -> String {
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("transcript.md");
    match segment_count {
        Some(count) => format!("{filename} ({count} segments)"),
        None => filename.to_string(),
    }
}

fn load_latest_transcript_state(cfg: &TranscriptionConfig) -> TranscriptViewState {
    let dir = resolve_transcripts_dir(cfg);
    if let Some(latest) = find_latest_transcript(&dir) {
        if let Ok(content) = fs::read_to_string(&latest) {
            let title = format_file_title(&latest, None);
            return TranscriptViewState::from_file(latest, dir, title, content, false);
        }
    }
    TranscriptViewState::empty(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_config(dir: &Path, enabled: bool) -> TranscriptionConfig {
        TranscriptionConfig {
            enabled,
            output_dir: Some(dir.display().to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn stale_events_from_older_session_are_ignored_after_stop() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-controller-stale-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cfg = test_config(&dir, true);

        let mut controller = TranscriptController::new(&cfg);
        controller.on_revision_started(&cfg, Preset::Normal);
        assert_eq!(controller.latest_session_id, 1);

        // Start a second session and stop it so active_session_id is None while latest is 2.
        controller.on_revision_started(&cfg, Preset::Normal);
        assert_eq!(controller.latest_session_id, 2);
        let session2_path = dir.join("session2.md");
        assert!(controller.apply_event(
            TranscriptEvent::SegmentTranscribed {
                session_id: 2,
                path: session2_path.clone(),
                segment_count: 1,
                full_markdown: "Session 2 text".to_string(),
            },
            &cfg,
        ));
        controller.finish_session(&cfg);
        assert!(controller.active_session_id.is_none());

        // Late events from session 1 must be dropped even though active_session_id is None.
        assert!(!controller.apply_event(
            TranscriptEvent::SegmentTranscribed {
                session_id: 1,
                path: dir.join("session1.md"),
                segment_count: 1,
                full_markdown: "Stale session 1".to_string(),
            },
            &cfg,
        ));
        assert!(!controller.apply_event(
            TranscriptEvent::Error {
                session_id: 1,
                message: "Stale error".to_string(),
            },
            &cfg,
        ));
        assert_eq!(controller.view_state().content, "Session 2 text");
        assert_eq!(controller.view_state().file_path, Some(session2_path));
        assert_eq!(controller.view_state().error_message, None);

        controller.shutdown(&cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn error_message_is_preserved_on_empty_session_finished() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-controller-error-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        let saved = dir.join("2026-12-27_10-00-00.md");
        fs::write(&saved, "# Previous\n").expect("write saved");

        let cfg = test_config(&dir, true);
        let mut controller = TranscriptController::new(&cfg);
        controller.on_revision_started(&cfg, Preset::Normal);
        let session_id = controller.latest_session_id;

        assert!(controller.apply_event(
            TranscriptEvent::Error {
                session_id,
                message: "Serveur inaccessible".to_string(),
            },
            &cfg,
        ));
        assert!(controller.apply_event(
            TranscriptEvent::SessionFinished {
                session_id,
                path: None,
                segment_count: 0,
                full_markdown: None,
            },
            &cfg,
        ));

        assert_eq!(
            controller.view_state().error_message.as_deref(),
            Some("Serveur inaccessible")
        );
        assert_eq!(controller.view_state().file_path, Some(saved));
        assert_eq!(
            controller.indicator_state(&cfg),
            TranscriptIndicatorState::Error
        );

        controller.shutdown(&cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mid_session_enable_starts_transcript_session() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-controller-toggle-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let disabled_cfg = test_config(&dir, false);
        let enabled_cfg = test_config(&dir, true);

        let mut controller = TranscriptController::new(&disabled_cfg);
        assert_eq!(
            controller.indicator_state(&disabled_cfg),
            TranscriptIndicatorState::Disabled
        );

        // Starting revision while disabled leaves active_session_id as None.
        controller.on_revision_started(&disabled_cfg, Preset::Normal);
        assert!(controller.active_session_id.is_none());

        // Enabling while Idle does not start a transcript session.
        controller.on_config_changed(&enabled_cfg, SessionState::Idle, Preset::Normal);
        assert!(controller.active_session_id.is_none());

        // Enabling while Listening immediately starts a transcript session.
        controller.on_config_changed(&enabled_cfg, SessionState::Listening, Preset::Normal);
        assert_eq!(controller.active_session_id, Some(1));
        assert_eq!(controller.latest_session_id, 1);
        assert_eq!(
            controller.indicator_state(&enabled_cfg),
            TranscriptIndicatorState::Idle
        );

        controller.shutdown(&enabled_cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_file_title_handles_optional_segment_count() {
        let path = PathBuf::from("/tmp/2026-12-27_13-00-00.md");
        assert_eq!(format_file_title(&path, None), "2026-12-27_13-00-00.md");
        assert_eq!(
            format_file_title(&path, Some(3)),
            "2026-12-27_13-00-00.md (3 segments)"
        );
    }

    #[test]
    fn rest_break_flushes_pending_suppresses_audio_inserts_marker_and_resumes_single_file() {
        use std::sync::atomic::Ordering;
        use std::thread;
        use std::time::Instant;

        use rushknow_core::config::BreakKind;

        let (api_base_url, server, requests_seen) =
            crate::transcript::worker::spawn_mock_stt_server_counted(vec![
                "Bloc un.",
                "Bloc deux.",
            ]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-controller-break-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            output_dir: Some(dir.display().to_string()),
            ..Default::default()
        };

        let mut controller = TranscriptController::new(&cfg);
        controller.on_revision_started(&cfg, Preset::Normal);

        // Speak long enough to exceed min_speech_ms (350ms), without trailing end silence.
        let chunk = vec![0.2f32; 8_000]; // 500ms at 16kHz
        controller.on_audio_tick(Duration::from_millis(500), &chunk, VadSignal::Speech, &cfg);
        assert_eq!(requests_seen.load(Ordering::Acquire), 0);

        // Entering a short break must flush the pending segment without writing a marker yet.
        controller.on_break_started(&cfg);
        controller.append_break_marker(&cfg, BreakKind::Short, Duration::from_secs(5 * 60));

        // Feed multiple seconds of speech and silence during the Rest Break: zero segments emitted.
        for _ in 0..4 {
            controller.on_audio_tick(Duration::from_millis(500), &chunk, VadSignal::Speech, &cfg);
        }
        for _ in 0..4 {
            controller.on_audio_tick(
                Duration::from_millis(500),
                &vec![0.0; 8_000],
                VadSignal::Silence,
                &cfg,
            );
        }

        // Wait for the flushed first segment and marker to land in the transcript file.
        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(5) {
            controller.drain_events(&cfg);
            if controller.view_state().content.contains("Pause courte (05:00)") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(requests_seen.load(Ordering::Acquire), 1);
        assert!(controller.view_state().content.contains("Bloc un."));
        assert!(controller.view_state().content.contains("Pause courte (05:00)"));

        // Resume next Focus Block and also record a long break marker check on the same file.
        controller.on_break_ended();
        controller.on_audio_tick(Duration::from_millis(500), &chunk, VadSignal::Speech, &cfg);
        controller.on_break_started(&cfg);
        controller.append_break_marker(&cfg, BreakKind::Long, Duration::from_secs(15 * 60));

        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(5) {
            controller.drain_events(&cfg);
            if controller.view_state().content.contains("Pause longue (15:00)") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        controller.shutdown(&cfg);
        server.join().expect("server");

        assert_eq!(requests_seen.load(Ordering::Acquire), 2);
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(entries.len(), 1, "expected a single continuous transcript file");

        let content = fs::read_to_string(&entries[0]).expect("read transcript");
        let b1 = content.find("Bloc un.").expect("block 1");
        let m1 = content.find("Pause courte (05:00)").expect("short marker");
        let b2 = content.find("Bloc deux.").expect("block 2");
        let m2 = content.find("Pause longue (15:00)").expect("long marker");
        assert!(b1 < m1 && m1 < b2 && b2 < m2);
        assert!(content.contains("* Segments : 2"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_interruption_omits_break_marker_from_transcript() {
        use std::thread;
        use std::time::Instant;

        let (api_base_url, server, _requests_seen) =
            crate::transcript::worker::spawn_mock_stt_server_counted(vec![
                "Avant.",
                "Apres.",
            ]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-controller-short-break-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            output_dir: Some(dir.display().to_string()),
            ..Default::default()
        };

        let mut controller = TranscriptController::new(&cfg);
        controller.on_revision_started(&cfg, Preset::Normal);

        let chunk = vec![0.2f32; 8_000];
        controller.on_audio_tick(Duration::from_millis(500), &chunk, VadSignal::Speech, &cfg);

        // Short interruption: on_break_started followed by on_break_ended without append_break_marker.
        controller.on_break_started(&cfg);
        controller.on_break_ended();

        controller.on_audio_tick(Duration::from_millis(500), &chunk, VadSignal::Speech, &cfg);
        controller.on_audio_tick(
            Duration::from_millis(1000),
            &vec![0.0; 16_000],
            VadSignal::Silence,
            &cfg,
        );

        let wait_start = Instant::now();
        while wait_start.elapsed() < Duration::from_secs(5) {
            controller.drain_events(&cfg);
            if controller.view_state().content.contains("Apres.") {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        controller.shutdown(&cfg);
        server.join().expect("server");

        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(entries.len(), 1);
        let content = fs::read_to_string(&entries[0]).expect("read transcript");
        assert!(content.contains("Avant."));
        assert!(content.contains("Apres."));
        assert!(!content.contains("Pause courte"));
        assert!(!content.contains("Pause longue"));

        let _ = fs::remove_dir_all(&dir);
    }
}
