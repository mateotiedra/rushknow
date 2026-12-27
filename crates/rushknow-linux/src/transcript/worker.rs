use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use rushknow_core::config::TranscriptionConfig;
use rushknow_core::transcript::{
    encode_wav_pcm16, format_segment_line, format_session_footer, prompt_tail, AudioSegment,
};

use crate::audio::vad_engine::SAMPLE_RATE_HZ;
use crate::transcript::client::transcribe_wav;

const PROMPT_TAIL_MAX_CHARS: usize = 180;

/// Events emitted by the background transcription worker to the GTK main thread.
#[derive(Debug, Clone)]
pub enum TranscriptEvent {
    SegmentTranscribed {
        session_id: u64,
        path: PathBuf,
        segment_count: usize,
        full_markdown: String,
    },
    MarkerAppended {
        session_id: u64,
        path: PathBuf,
        segment_count: usize,
        full_markdown: String,
    },
    SessionFinished {
        session_id: u64,
        path: Option<PathBuf>,
        segment_count: usize,
        full_markdown: Option<String>,
    },
    Error {
        session_id: u64,
        message: String,
    },
}

impl TranscriptEvent {
    pub fn session_id(&self) -> u64 {
        match self {
            Self::SegmentTranscribed { session_id, .. }
            | Self::MarkerAppended { session_id, .. }
            | Self::SessionFinished { session_id, .. }
            | Self::Error { session_id, .. } => *session_id,
        }
    }
}

enum WorkerCommand {
    StartSession {
        session_id: u64,
        path: PathBuf,
        header_markdown: String,
    },
    TranscribeSegment {
        session_id: u64,
        segment: AudioSegment,
        config: TranscriptionConfig,
    },
    AppendBreakMarker {
        session_id: u64,
        marker_markdown: String,
    },
    FinishSession {
        session_id: u64,
        duration_ms: u64,
        nudge_count: u32,
    },
    Shutdown,
}

struct ActiveWriterState {
    session_id: u64,
    path: PathBuf,
    header_markdown: String,
    file_created: bool,
    segment_count: usize,
    full_markdown: String,
    pending_markers: String,
    last_text_tail: Option<String>,
}

impl ActiveWriterState {
    fn new(session_id: u64, path: PathBuf, header_markdown: String) -> Self {
        Self {
            session_id,
            path,
            header_markdown,
            file_created: false,
            segment_count: 0,
            full_markdown: String::new(),
            pending_markers: String::new(),
            last_text_tail: None,
        }
    }

    fn append_to_disk(&self, content: &str) -> std::io::Result<()> {
        OpenOptions::new()
            .append(true)
            .open(&self.path)
            .and_then(|mut file| {
                file.write_all(content.as_bytes())?;
                file.flush()
            })
    }

    fn append_marker(&mut self, marker_markdown: &str) -> Option<TranscriptEvent> {
        if marker_markdown.is_empty() {
            return None;
        }
        if !self.file_created {
            self.pending_markers.push_str(marker_markdown);
            return None;
        }
        if let Err(err) = self.append_to_disk(marker_markdown) {
            return Some(TranscriptEvent::Error {
                session_id: self.session_id,
                message: format!("Impossible d'ajouter le marqueur de pause : {err}"),
            });
        }
        self.full_markdown.push_str(marker_markdown);
        Some(TranscriptEvent::MarkerAppended {
            session_id: self.session_id,
            path: self.path.clone(),
            segment_count: self.segment_count,
            full_markdown: self.full_markdown.clone(),
        })
    }

    fn append_segment(&mut self, offset_ms: u64, raw_text: &str) -> Option<TranscriptEvent> {
        let formatted = format_segment_line(offset_ms, raw_text)?;

        if !self.file_created {
            if let Some(parent) = self.path.parent() {
                if let Err(err) = fs::create_dir_all(parent) {
                    return Some(TranscriptEvent::Error {
                        session_id: self.session_id,
                        message: format!(
                            "Impossible de créer le dossier des transcripts : {err}"
                        ),
                    });
                }
            }
            let initial = format!(
                "{}{}{}",
                self.header_markdown, self.pending_markers, formatted
            );
            if let Err(err) = fs::write(&self.path, initial.as_bytes()) {
                return Some(TranscriptEvent::Error {
                    session_id: self.session_id,
                    message: format!("Impossible d'écrire le transcript : {err}"),
                });
            }
            self.file_created = true;
            self.pending_markers.clear();
            self.full_markdown = initial;
        } else {
            if let Err(err) = self.append_to_disk(&formatted) {
                return Some(TranscriptEvent::Error {
                    session_id: self.session_id,
                    message: format!("Impossible d'ajouter le segment au transcript : {err}"),
                });
            }
            self.full_markdown.push_str(&formatted);
        }

        self.segment_count += 1;
        self.last_text_tail = prompt_tail(raw_text, PROMPT_TAIL_MAX_CHARS);

        Some(TranscriptEvent::SegmentTranscribed {
            session_id: self.session_id,
            path: self.path.clone(),
            segment_count: self.segment_count,
            full_markdown: self.full_markdown.clone(),
        })
    }

    fn finish_session(mut self, duration_ms: u64, nudge_count: u32) -> Vec<TranscriptEvent> {
        if self.file_created && self.segment_count > 0 {
            let footer = format_session_footer(duration_ms, self.segment_count, nudge_count);
            let footer_err = match self.append_to_disk(&footer) {
                Ok(()) => {
                    self.full_markdown.push_str(&footer);
                    None
                }
                Err(err) => Some(TranscriptEvent::Error {
                    session_id: self.session_id,
                    message: format!("Impossible d'ajouter le résumé au transcript : {err}"),
                }),
            };

            let mut events = vec![TranscriptEvent::SessionFinished {
                session_id: self.session_id,
                path: Some(self.path),
                segment_count: self.segment_count,
                full_markdown: Some(self.full_markdown),
            }];
            if let Some(err_event) = footer_err {
                events.push(err_event);
            }
            events
        } else {
            vec![TranscriptEvent::SessionFinished {
                session_id: self.session_id,
                path: None,
                segment_count: 0,
                full_markdown: None,
            }]
        }
    }
}

/// Asynchronous single-threaded transcription pipeline preserving segment order.
pub struct TranscriptWorker {
    cmd_tx: Sender<WorkerCommand>,
    event_rx: Receiver<TranscriptEvent>,
    pending: Arc<AtomicUsize>,
    join_handle: Option<JoinHandle<()>>,
}

impl Default for TranscriptWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptWorker {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let (event_tx, event_rx) = mpsc::channel::<TranscriptEvent>();
        let pending = Arc::new(AtomicUsize::new(0));
        let pending_worker = Arc::clone(&pending);

        let join_handle = thread::Builder::new()
            .name("rushknow-transcriber".to_string())
            .spawn(move || run_worker_loop(cmd_rx, event_tx, pending_worker))
            .expect("impossible de démarrer le thread de transcription");

        Self {
            cmd_tx,
            event_rx,
            pending,
            join_handle: Some(join_handle),
        }
    }

    pub fn start_session(&self, session_id: u64, path: PathBuf, header_markdown: String) {
        let _ = self.cmd_tx.send(WorkerCommand::StartSession {
            session_id,
            path,
            header_markdown,
        });
    }

    pub fn submit_segment(
        &self,
        session_id: u64,
        segment: AudioSegment,
        config: TranscriptionConfig,
    ) {
        self.pending.fetch_add(1, Ordering::AcqRel);
        if self
            .cmd_tx
            .send(WorkerCommand::TranscribeSegment {
                session_id,
                segment,
                config,
            })
            .is_err()
        {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }

    pub fn append_break_marker(&self, session_id: u64, marker_markdown: String) {
        let _ = self.cmd_tx.send(WorkerCommand::AppendBreakMarker {
            session_id,
            marker_markdown,
        });
    }

    pub fn finish_session(&self, session_id: u64, duration_ms: u64, nudge_count: u32) {
        let _ = self.cmd_tx.send(WorkerCommand::FinishSession {
            session_id,
            duration_ms,
            nudge_count,
        });
    }

    pub fn shutdown(&mut self) {
        if let Some(handle) = self.join_handle.take() {
            let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
            let _ = handle.join();
        }
    }

    pub fn try_recv(&self) -> Option<TranscriptEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.load(Ordering::Acquire)
    }
}

impl Drop for TranscriptWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker_loop(
    cmd_rx: Receiver<WorkerCommand>,
    event_tx: Sender<TranscriptEvent>,
    pending: Arc<AtomicUsize>,
) {
    let mut active: Option<ActiveWriterState> = None;

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::StartSession {
                session_id,
                path,
                header_markdown,
            } => {
                active = Some(ActiveWriterState::new(session_id, path, header_markdown));
            }
            WorkerCommand::TranscribeSegment {
                session_id,
                segment,
                config,
            } => {
                let tail = active
                    .as_ref()
                    .filter(|s| s.session_id == session_id)
                    .and_then(|s| s.last_text_tail.clone());

                let wav = encode_wav_pcm16(&segment.samples, SAMPLE_RATE_HZ);
                let result = transcribe_wav(&wav, &config, tail.as_deref());
                pending.fetch_sub(1, Ordering::AcqRel);

                match result {
                    Ok(text) => {
                        let Some(state) = active.as_mut().filter(|s| s.session_id == session_id)
                        else {
                            continue;
                        };
                        if let Some(event) = state.append_segment(segment.offset_ms, &text) {
                            let _ = event_tx.send(event);
                        }
                    }
                    Err(message) => {
                        let _ = event_tx.send(TranscriptEvent::Error {
                            session_id,
                            message,
                        });
                    }
                }
            }
            WorkerCommand::AppendBreakMarker {
                session_id,
                marker_markdown,
            } => {
                let Some(state) = active.as_mut().filter(|s| s.session_id == session_id) else {
                    continue;
                };
                if let Some(event) = state.append_marker(&marker_markdown) {
                    let _ = event_tx.send(event);
                }
            }
            WorkerCommand::FinishSession {
                session_id,
                duration_ms,
                nudge_count,
            } => {
                let Some(state) = active.take() else {
                    continue;
                };
                if state.session_id != session_id {
                    active = Some(state);
                    continue;
                }

                for event in state.finish_session(duration_ms, nudge_count) {
                    let _ = event_tx.send(event);
                }
            }
            WorkerCommand::Shutdown => break,
        }
    }
}

#[cfg(test)]
pub(crate) fn spawn_mock_stt_server(responses: Vec<&'static str>) -> (String, JoinHandle<()>) {
    let (url, handle, _) = spawn_mock_stt_server_counted(responses);
    (url, handle)
}

#[cfg(test)]
pub(crate) fn spawn_mock_stt_server_counted(
    responses: Vec<&'static str>,
) -> (String, JoinHandle<()>, Arc<AtomicUsize>) {
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};

    fn drain_http_request(stream: &mut TcpStream) {
        let mut received = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            match stream.read(&mut chunk) {
                Ok(0) => return,
                Ok(n) => {
                    received.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = received
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                    {
                        break pos;
                    }
                }
                Err(_) => return,
            }
        };

        let headers = String::from_utf8_lossy(&received[..header_end]);
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);

        let body_received = received.len().saturating_sub(header_end);
        let mut remaining = content_length.saturating_sub(body_received);
        while remaining > 0 {
            let to_read = remaining.min(chunk.len());
            match stream.read(&mut chunk[..to_read]) {
                Ok(0) | Err(_) => break,
                Ok(n) => remaining -= n,
            }
        }
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let requests_seen = Arc::new(AtomicUsize::new(0));
    let requests_seen_srv = Arc::clone(&requests_seen);
    let handle = thread::spawn(move || {
        for text in responses {
            let (mut stream, _) = listener.accept().expect("accept");
            drain_http_request(&mut stream);
            requests_seen_srv.fetch_add(1, Ordering::AcqRel);
            let body = format!(r#"{{"text":"{text}"}}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write");
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/v1"), handle, requests_seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use rushknow_core::transcript::format_session_header;

    fn wait_for_event(worker: &TranscriptWorker) -> TranscriptEvent {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if let Some(ev) = worker.try_recv() {
                return ev;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for TranscriptEvent");
    }

    #[test]
    fn writes_markdown_incrementally_and_skips_empty_session() {
        let (api_base_url, server) =
            spawn_mock_stt_server(vec!["Premier segment.", "Deuxième segment."]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-transcript-worker-incremental-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let session_path = dir.join("session.md");
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            ..Default::default()
        };

        let worker = TranscriptWorker::new();
        let header = format_session_header("2026-12-27 13:00", "Normal", "test-model", Some("fr"));
        worker.start_session(1, session_path.clone(), header);

        worker.submit_segment(
            1,
            AudioSegment {
                samples: vec![0.1; 1600],
                offset_ms: 2_000,
                duration_ms: 100,
            },
            cfg.clone(),
        );
        let ev = wait_for_event(&worker);
        assert_eq!(ev.session_id(), 1);
        match ev {
            TranscriptEvent::SegmentTranscribed { segment_count, .. } => {
                assert_eq!(segment_count, 1);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        worker.submit_segment(
            1,
            AudioSegment {
                samples: vec![0.2; 1600],
                offset_ms: 15_000,
                duration_ms: 100,
            },
            cfg,
        );
        let ev = wait_for_event(&worker);
        assert_eq!(ev.session_id(), 1);
        match ev {
            TranscriptEvent::SegmentTranscribed { segment_count, .. } => {
                assert_eq!(segment_count, 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        worker.finish_session(1, 30_000, 1);
        let ev = wait_for_event(&worker);
        assert_eq!(ev.session_id(), 1);
        match ev {
            TranscriptEvent::SessionFinished {
                path,
                segment_count,
                ..
            } => {
                assert_eq!(path, Some(session_path.clone()));
                assert_eq!(segment_count, 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let content = fs::read_to_string(&session_path).expect("read markdown");
        assert!(content.contains("# Session Rushknow (2026-12-27 13:00)"));
        assert!(content.contains("[00:02] Premier segment."));
        assert!(content.contains("[00:15] Deuxième segment."));
        assert!(content.contains("* Segments : 2"));
        assert!(content.contains("* Relances : 1"));

        // Second session with no segments must not create an empty file.
        let empty_path = dir.join("empty.md");
        worker.start_session(2, empty_path.clone(), "# Empty\n".to_string());
        worker.finish_session(2, 1_000, 0);
        let ev = wait_for_event(&worker);
        assert_eq!(ev.session_id(), 2);
        match ev {
            TranscriptEvent::SessionFinished {
                path,
                segment_count,
                ..
            } => {
                assert_eq!(path, None);
                assert_eq!(segment_count, 0);
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(!empty_path.exists());

        server.join().expect("server");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn graceful_shutdown_flushes_pending_segment_and_footer() {
        let (api_base_url, server) = spawn_mock_stt_server(vec!["Dernier segment avant arrêt."]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-transcript-worker-shutdown-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let session_path = dir.join("shutdown.md");
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            ..Default::default()
        };

        let mut worker = TranscriptWorker::new();
        let header = format_session_header("2026-12-27 14:00", "Normal", "test-model", Some("fr"));
        worker.start_session(7, session_path.clone(), header);
        worker.submit_segment(
            7,
            AudioSegment {
                samples: vec![0.15; 1600],
                offset_ms: 5_000,
                duration_ms: 100,
            },
            cfg,
        );
        worker.finish_session(7, 12_000, 2);

        // Calling shutdown immediately must drain queued transcription and footer writes.
        worker.shutdown();
        // Calling shutdown again must be a safe no-op.
        worker.shutdown();

        assert_eq!(worker.pending_count(), 0);
        let content = fs::read_to_string(&session_path).expect("read markdown after shutdown");
        assert!(content.contains("[00:05] Dernier segment avant arrêt."));
        assert!(content.contains("## Résumé"));
        assert!(content.contains("* Segments : 1"));
        assert!(content.contains("* Relances : 2"));

        server.join().expect("server");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emits_error_event_when_footer_write_fails() {
        let (api_base_url, server) = spawn_mock_stt_server(vec!["Segment initial."]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-transcript-worker-footer-err-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let session_path = dir.join("session.md");
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            ..Default::default()
        };

        let mut worker = TranscriptWorker::new();
        let header = format_session_header("2026-12-27 15:00", "Normal", "test-model", Some("fr"));
        worker.start_session(9, session_path.clone(), header);
        worker.submit_segment(
            9,
            AudioSegment {
                samples: vec![0.1; 1600],
                offset_ms: 1_000,
                duration_ms: 100,
            },
            cfg,
        );
        match wait_for_event(&worker) {
            TranscriptEvent::SegmentTranscribed { session_id, .. } => assert_eq!(session_id, 9),
            other => panic!("unexpected event: {other:?}"),
        }

        // Replace the file with a directory so appending the footer fails deterministically.
        fs::remove_file(&session_path).expect("remove session file");
        fs::create_dir(&session_path).expect("create blocking dir");

        worker.finish_session(9, 10_000, 0);
        worker.shutdown();

        let mut saw_finished = false;
        let mut saw_error = false;
        while let Some(ev) = worker.try_recv() {
            assert_eq!(ev.session_id(), 9);
            match ev {
                TranscriptEvent::SessionFinished { .. } => saw_finished = true,
                TranscriptEvent::Error { message, .. } => {
                    assert!(message.contains("résumé"));
                    saw_error = true;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(saw_finished, "expected SessionFinished event");
        assert!(saw_error, "expected Error event on footer append failure");

        server.join().expect("server");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn appends_break_marker_into_single_session_file_and_resumes_segments() {
        let (api_base_url, server) =
            spawn_mock_stt_server(vec!["Avant la pause.", "Après la pause."]);

        let dir = std::env::temp_dir().join(format!(
            "rushknow-transcript-worker-break-marker-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let session_path = dir.join("session.md");
        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url,
            model: "test-model".to_string(),
            ..Default::default()
        };

        let mut worker = TranscriptWorker::new();
        let header = format_session_header("2026-12-27 16:00", "Normal", "test-model", Some("fr"));
        worker.start_session(3, session_path.clone(), header);

        worker.submit_segment(
            3,
            AudioSegment {
                samples: vec![0.1; 1600],
                offset_ms: 2_000,
                duration_ms: 100,
            },
            cfg.clone(),
        );
        match wait_for_event(&worker) {
            TranscriptEvent::SegmentTranscribed { segment_count, .. } => {
                assert_eq!(segment_count, 1);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let marker = "---\n*Pause courte (05:00)*\n---\n\n".to_string();
        worker.append_break_marker(3, marker);
        match wait_for_event(&worker) {
            TranscriptEvent::MarkerAppended {
                session_id,
                path,
                segment_count,
                full_markdown,
            } => {
                assert_eq!(session_id, 3);
                assert_eq!(path, session_path);
                assert_eq!(segment_count, 1);
                assert!(full_markdown.contains("Pause courte (05:00)"));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        worker.submit_segment(
            3,
            AudioSegment {
                samples: vec![0.2; 1600],
                offset_ms: 310_000,
                duration_ms: 100,
            },
            cfg,
        );
        match wait_for_event(&worker) {
            TranscriptEvent::SegmentTranscribed { segment_count, .. } => {
                assert_eq!(segment_count, 2);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        worker.finish_session(3, 320_000, 0);
        worker.shutdown();

        let content = fs::read_to_string(&session_path).expect("read markdown");
        let before_pos = content.find("Avant la pause.").expect("before segment");
        let marker_pos = content.find("Pause courte (05:00)").expect("marker");
        let after_pos = content.find("Après la pause.").expect("after segment");
        assert!(before_pos < marker_pos);
        assert!(marker_pos < after_pos);
        assert!(content.contains("* Segments : 2"));

        // Verify only one transcript file was created in the directory.
        let entries: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(entries, vec![session_path]);

        server.join().expect("server");
        let _ = fs::remove_dir_all(&dir);
    }
}
