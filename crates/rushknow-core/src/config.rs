use serde::{Deserialize, Serialize};

use crate::preset::Preset;

/// Screen edge where the overlay is anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverlayEdge {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

/// Overlay anchor position along a screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OverlayPosition {
    pub edge: OverlayEdge,
    /// Normalized position along the edge (`0.0` start, `0.5` center, `1.0` end).
    pub offset: f64,
}

impl Default for OverlayPosition {
    fn default() -> Self {
        Self {
            edge: OverlayEdge::Left,
            offset: 0.5,
        }
    }
}

impl OverlayPosition {
    /// Returns the offset clamped to the valid range `0.0..=1.0`.
    pub fn clamped_offset(self) -> f64 {
        self.offset.clamp(0.0, 1.0)
    }
}

/// Default OpenAI-compatible transcription server URL (local Speaches instance).
pub const DEFAULT_TRANSCRIPTION_API_URL: &str = "http://127.0.0.1:8090/v1";

/// Default Whisper model ID pre-installed in local Speaches.
pub const DEFAULT_TRANSCRIPTION_MODEL: &str = "deepdml/faster-whisper-large-v3-turbo-ct2";

/// Default transcription language code.
pub const DEFAULT_TRANSCRIPTION_LANGUAGE: &str = "fr";

fn default_true() -> bool {
    true
}

fn default_api_base_url() -> String {
    DEFAULT_TRANSCRIPTION_API_URL.to_string()
}

fn default_model() -> String {
    DEFAULT_TRANSCRIPTION_MODEL.to_string()
}

fn default_language() -> String {
    DEFAULT_TRANSCRIPTION_LANGUAGE.to_string()
}

/// Configuration for optional OpenAI-compatible speech-to-text transcription.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptionConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_api_base_url")]
    pub api_base_url: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default)]
    pub keyterms: String,
    #[serde(default)]
    pub output_dir: Option<String>,
}

impl Default for TranscriptionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            api_base_url: default_api_base_url(),
            model: default_model(),
            api_key: None,
            language: default_language(),
            keyterms: String::new(),
            output_dir: None,
        }
    }
}

impl TranscriptionConfig {
    /// Returns the base URL trimmed and without trailing slashes.
    pub fn normalized_base_url(&self) -> String {
        self.api_base_url.trim().trim_end_matches('/').to_string()
    }

    /// Returns the OpenAI-compatible audio transcriptions endpoint URL.
    pub fn transcriptions_endpoint(&self) -> String {
        format!("{}/audio/transcriptions", self.normalized_base_url())
    }

    /// Returns the OpenAI-compatible models listing endpoint URL.
    pub fn models_endpoint(&self) -> String {
        format!("{}/models", self.normalized_base_url())
    }

    /// Returns `true` when the configured endpoint targets loopback (`127.0.0.1`, `localhost`, `[::1]`).
    pub fn is_local_endpoint(&self) -> bool {
        let base = self.normalized_base_url();
        let after_scheme = base
            .strip_prefix("http://")
            .or_else(|| base.strip_prefix("https://"))
            .unwrap_or(&base);
        let authority = after_scheme
            .split('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if let Some(rest) = authority.strip_prefix("[::1]") {
            return rest.is_empty() || rest.starts_with(':');
        }
        let host = authority.split(':').next().unwrap_or("");
        matches!(host, "127.0.0.1" | "localhost")
    }

    /// Returns the language code if configured, or `None` for automatic detection.
    pub fn normalized_language(&self) -> Option<&str> {
        let raw = self.language.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("auto") {
            None
        } else {
            Some(raw)
        }
    }

    /// Parses comma, semicolon, or newline-separated keyterms/hotwords.
    pub fn keyterms_list(&self) -> Vec<String> {
        self.keyterms
            .split([',', ';', '\n', '\r'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Joins non-empty keyterms with `", "` for Whisper `hotwords` or `prompt`.
    pub fn keyterms_joined(&self) -> Option<String> {
        let terms = self.keyterms_list();
        if terms.is_empty() {
            None
        } else {
            Some(terms.join(", "))
        }
    }

    /// Returns the trimmed API key if non-empty.
    pub fn normalized_api_key(&self) -> Option<&str> {
        let raw = self.api_key.as_deref()?.trim();
        if raw.is_empty() {
            None
        } else {
            Some(raw)
        }
    }

    /// Returns the trimmed custom output directory if non-empty.
    pub fn normalized_output_dir(&self) -> Option<&str> {
        let raw = self.output_dir.as_deref()?.trim();
        if raw.is_empty() {
            None
        } else {
            Some(raw)
        }
    }

    /// Returns `true` when transcription is enabled and has a valid base URL and model.
    pub fn is_ready(&self) -> bool {
        self.enabled && !self.normalized_base_url().is_empty() && !self.model.trim().is_empty()
    }
}

/// Persistent application configuration shared across platforms.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub preset: Preset,
    #[serde(default)]
    pub overlay_position: OverlayPosition,
    #[serde(default)]
    pub preferred_mic: Option<String>,
    #[serde(default)]
    pub transcription: TranscriptionConfig,
}
