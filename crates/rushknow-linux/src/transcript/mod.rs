pub mod client;
pub mod worker;

pub use worker::{TranscriptEvent, TranscriptWorker};

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{DateTime, Local};
use directories::BaseDirs;
use rushknow_core::config::TranscriptionConfig;

pub fn default_transcripts_dir() -> PathBuf {
    BaseDirs::new()
        .map(|dirs| dirs.data_local_dir().join("rushknow").join("transcripts"))
        .unwrap_or_else(|| PathBuf::from("/tmp/rushknow/transcripts"))
}

pub fn resolve_transcripts_dir(cfg: &TranscriptionConfig) -> PathBuf {
    let Some(raw) = cfg.normalized_output_dir() else {
        return default_transcripts_dir();
    };
    if raw == "~" {
        if let Some(dirs) = BaseDirs::new() {
            return dirs.home_dir().to_path_buf();
        }
    } else if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(dirs) = BaseDirs::new() {
            return dirs.home_dir().join(rest);
        }
    }
    PathBuf::from(raw)
}

pub fn make_session_file_path(dir: &Path, now: DateTime<Local>) -> PathBuf {
    dir.join(format!("{}.md", now.format("%Y-%m-%d_%H-%M-%S")))
}

pub fn find_latest_transcript(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("md"))
        .filter_map(|path| {
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

pub fn open_path_in_system(path: &Path) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("Impossible d'ouvrir {} : {err}", path.display()))
}
