use std::time::Duration;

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

/// Pacing mode for Focus Blocks and Rest Breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FocusMode {
    #[default]
    Adaptive,
    Fixed,
}

/// Sensitivity level for Focus Drift detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DriftSensitivity {
    Gentle,
    #[default]
    Normal,
    Sensitive,
}

/// Whether a Rest Break is a short recovery break or a periodic long break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BreakKind {
    Short,
    Long,
}

fn default_min_block_mins() -> u32 {
    20
}

fn default_target_block_mins() -> u32 {
    30
}

fn default_max_block_mins() -> u32 {
    50
}

fn default_short_break_ratio() -> f64 {
    0.20
}

fn default_short_break_min_mins() -> u32 {
    5
}

fn default_short_break_max_mins() -> u32 {
    10
}

fn default_fixed_short_break_mins() -> u32 {
    5
}

fn default_long_break_mins() -> u32 {
    15
}

fn default_blocks_before_long_break() -> u32 {
    3
}

fn default_snooze_mins() -> u32 {
    5
}

fn default_post_break_idle_mins() -> u32 {
    5
}

/// Configuration for adaptive Focus Blocks and Rest Breaks within a Session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FocusConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub mode: FocusMode,
    #[serde(default = "default_min_block_mins")]
    pub min_block_mins: u32,
    #[serde(default = "default_target_block_mins")]
    pub target_block_mins: u32,
    #[serde(default = "default_max_block_mins")]
    pub max_block_mins: u32,
    #[serde(default = "default_short_break_ratio")]
    pub short_break_ratio: f64,
    #[serde(default = "default_short_break_min_mins")]
    pub short_break_min_mins: u32,
    #[serde(default = "default_short_break_max_mins")]
    pub short_break_max_mins: u32,
    #[serde(default = "default_fixed_short_break_mins")]
    pub fixed_short_break_mins: u32,
    #[serde(default = "default_long_break_mins")]
    pub long_break_mins: u32,
    #[serde(default = "default_blocks_before_long_break")]
    pub blocks_before_long_break: u32,
    #[serde(default = "default_snooze_mins")]
    pub snooze_mins: u32,
    #[serde(default = "default_post_break_idle_mins")]
    pub post_break_idle_mins: u32,
    #[serde(default)]
    pub drift_sensitivity: DriftSensitivity,
}

impl Default for FocusConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: FocusMode::Adaptive,
            min_block_mins: default_min_block_mins(),
            target_block_mins: default_target_block_mins(),
            max_block_mins: default_max_block_mins(),
            short_break_ratio: default_short_break_ratio(),
            short_break_min_mins: default_short_break_min_mins(),
            short_break_max_mins: default_short_break_max_mins(),
            fixed_short_break_mins: default_fixed_short_break_mins(),
            long_break_mins: default_long_break_mins(),
            blocks_before_long_break: default_blocks_before_long_break(),
            snooze_mins: default_snooze_mins(),
            post_break_idle_mins: default_post_break_idle_mins(),
            drift_sensitivity: DriftSensitivity::Normal,
        }
    }
}

impl FocusConfig {
    /// Enforces ordered duration bounds and safe ratio limits.
    pub fn normalized(mut self) -> Self {
        if self.target_block_mins < self.min_block_mins {
            self.target_block_mins = self.min_block_mins;
        }
        if self.max_block_mins < self.target_block_mins {
            self.max_block_mins = self.target_block_mins;
        }
        if self.short_break_max_mins < self.short_break_min_mins {
            self.short_break_max_mins = self.short_break_min_mins;
        }
        self.short_break_ratio = self.short_break_ratio.clamp(0.05, 1.0);
        self
    }

    pub fn min_block_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.min_block_mins) * 60)
    }

    pub fn target_block_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.target_block_mins) * 60)
    }

    pub fn max_block_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.max_block_mins) * 60)
    }

    pub fn short_break_floor(&self) -> Duration {
        match self.mode {
            FocusMode::Adaptive => Duration::from_secs(u64::from(self.short_break_min_mins) * 60),
            FocusMode::Fixed => Duration::from_secs(u64::from(self.fixed_short_break_mins) * 60),
        }
    }

    pub fn long_break_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.long_break_mins) * 60)
    }

    pub fn snooze_duration(&self) -> Duration {
        Duration::from_secs(u64::from(self.snooze_mins) * 60)
    }

    pub fn post_break_idle_timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.post_break_idle_mins) * 60)
    }

    /// Computes the short Rest Break duration based on active mode and elapsed work time.
    pub fn compute_short_break_duration(&self, block_elapsed: Duration) -> Duration {
        match self.mode {
            FocusMode::Fixed => Duration::from_secs(u64::from(self.fixed_short_break_mins) * 60),
            FocusMode::Adaptive => {
                let min_secs = f64::from(self.short_break_min_mins) * 60.0;
                let max_secs = f64::from(self.short_break_max_mins.max(self.short_break_min_mins)) * 60.0;
                let raw_secs = block_elapsed.as_secs_f64() * self.short_break_ratio.max(0.0);
                Duration::from_secs(raw_secs.clamp(min_secs, max_secs).round() as u64)
            }
        }
    }

    /// Selects Short vs Long Rest Break duration for the given completed block count in the cycle.
    pub fn next_break_duration(
        &self,
        completed_blocks_in_cycle: u32,
        block_elapsed: Duration,
    ) -> (BreakKind, Duration) {
        if self.blocks_before_long_break > 0
            && completed_blocks_in_cycle >= self.blocks_before_long_break
        {
            (BreakKind::Long, self.long_break_duration())
        } else {
            (
                BreakKind::Short,
                self.compute_short_break_duration(block_elapsed),
            )
        }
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
    #[serde(default)]
    pub focus: FocusConfig,
}
