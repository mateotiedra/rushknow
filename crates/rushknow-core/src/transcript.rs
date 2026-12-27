use std::collections::VecDeque;
use std::time::Duration;

use crate::config::BreakKind;
use crate::vad::VadSignal;

/// Configuration controlling how live VAD audio is sliced into transcription segments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmenterConfig {
    pub sample_rate: u32,
    pub pre_roll_ms: u64,
    pub end_silence_ms: u64,
    pub min_speech_ms: u64,
    pub max_segment_ms: u64,
}

impl Default for SegmenterConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            pre_roll_ms: 400,
            end_silence_ms: 900,
            min_speech_ms: 350,
            max_segment_ms: 25_000,
        }
    }
}

impl SegmenterConfig {
    fn ms_to_samples(self, ms: u64) -> usize {
        ((self.sample_rate as u64).saturating_mul(ms) / 1000) as usize
    }

    fn samples_to_ms(self, samples: usize) -> u64 {
        (samples as u64).saturating_mul(1000) / self.sample_rate.max(1) as u64
    }
}

/// Completed mono PCM audio segment ready to be encoded and transcribed.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioSegment {
    pub samples: Vec<f32>,
    pub offset_ms: u64,
    pub duration_ms: u64,
}

/// Streaming VAD-driven audio segmenter with pre-roll, silence hang-time, and max-length splitting.
#[derive(Debug, Clone)]
pub struct SpeechSegmenter {
    config: SegmenterConfig,
    pre_roll: VecDeque<f32>,
    current_samples: Vec<f32>,
    in_speech: bool,
    speech_samples: usize,
    trailing_silence_samples: usize,
    segment_start_offset_ms: u64,
}

impl Default for SpeechSegmenter {
    fn default() -> Self {
        Self::new(SegmenterConfig::default())
    }
}

impl SpeechSegmenter {
    pub fn new(config: SegmenterConfig) -> Self {
        let pre_roll_cap = config.ms_to_samples(config.pre_roll_ms);
        Self {
            config,
            pre_roll: VecDeque::with_capacity(pre_roll_cap),
            current_samples: Vec::new(),
            in_speech: false,
            speech_samples: 0,
            trailing_silence_samples: 0,
            segment_start_offset_ms: 0,
        }
    }

    /// Feeds the latest chunk of samples and its corresponding [`VadSignal`].
    ///
    /// Returns `Some(AudioSegment)` when a segment completes due to trailing silence,
    /// reaching `max_segment_ms`, or entering `VadSignal::Muted`.
    pub fn push(
        &mut self,
        samples: &[f32],
        signal: VadSignal,
        session_elapsed_ms: u64,
    ) -> Option<AudioSegment> {
        let pre_roll_max = self.config.ms_to_samples(self.config.pre_roll_ms);
        let end_silence_max = self.config.ms_to_samples(self.config.end_silence_ms);
        let max_segment_samples = self.config.ms_to_samples(self.config.max_segment_ms).max(1);

        match signal {
            VadSignal::Muted => {
                self.pre_roll.clear();
                self.finish_current()
            }
            VadSignal::Speech => {
                if !self.in_speech {
                    let pre_roll_len = self.pre_roll.len();
                    let pre_roll_ms_actual = self.config.samples_to_ms(pre_roll_len);
                    self.current_samples.clear();
                    self.current_samples.extend(self.pre_roll.drain(..));
                    self.segment_start_offset_ms =
                        session_elapsed_ms.saturating_sub(pre_roll_ms_actual);
                    self.speech_samples = 0;
                    self.trailing_silence_samples = 0;
                    self.in_speech = true;
                }

                self.current_samples.extend_from_slice(samples);
                self.speech_samples = self.speech_samples.saturating_add(samples.len());
                self.trailing_silence_samples = 0;

                if self.current_samples.len() >= max_segment_samples {
                    self.finish_current()
                } else {
                    None
                }
            }
            VadSignal::Silence => {
                if self.in_speech {
                    self.current_samples.extend_from_slice(samples);
                    self.trailing_silence_samples =
                        self.trailing_silence_samples.saturating_add(samples.len());
                    if self.trailing_silence_samples >= end_silence_max {
                        self.finish_current()
                    } else {
                        None
                    }
                } else {
                    self.push_pre_roll(samples, pre_roll_max);
                    None
                }
            }
        }
    }

    /// Flushes any active audio segment that meets `min_speech_ms`, discarding pre-roll.
    pub fn flush(&mut self) -> Option<AudioSegment> {
        self.pre_roll.clear();
        self.finish_current()
    }

    /// Clears all buffered audio and state.
    pub fn reset(&mut self) {
        self.pre_roll.clear();
        self.current_samples.clear();
        self.in_speech = false;
        self.speech_samples = 0;
        self.trailing_silence_samples = 0;
        self.segment_start_offset_ms = 0;
    }

    fn push_pre_roll(&mut self, samples: &[f32], max_len: usize) {
        if max_len == 0 || samples.is_empty() {
            return;
        }
        if samples.len() >= max_len {
            self.pre_roll.clear();
            let start = samples.len() - max_len;
            self.pre_roll.extend(samples[start..].iter().copied());
            return;
        }
        let overflow = (self.pre_roll.len() + samples.len()).saturating_sub(max_len);
        if overflow > 0 {
            self.pre_roll.drain(..overflow);
        }
        self.pre_roll.extend(samples.iter().copied());
    }

    fn finish_current(&mut self) -> Option<AudioSegment> {
        if !self.in_speech {
            return None;
        }
        let min_speech_samples = self.config.ms_to_samples(self.config.min_speech_ms);
        let samples = std::mem::take(&mut self.current_samples);
        let offset_ms = self.segment_start_offset_ms;
        let speech_samples = self.speech_samples;

        self.in_speech = false;
        self.speech_samples = 0;
        self.trailing_silence_samples = 0;
        self.segment_start_offset_ms = 0;

        if speech_samples >= min_speech_samples && !samples.is_empty() {
            let duration_ms = self.config.samples_to_ms(samples.len());
            Some(AudioSegment {
                samples,
                offset_ms,
                duration_ms,
            })
        } else {
            None
        }
    }
}

/// Encodes mono `f32` PCM samples (`-1.0..=1.0`) as a 16-bit little-endian RIFF/WAVE file.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32) -> Vec<u8> {
    let data_bytes = (samples.len() as u32).saturating_mul(2);
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate.saturating_mul(2);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // Mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes()); // Block align
    out.extend_from_slice(&16u16.to_le_bytes()); // Bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for &sample in samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let quantized = (clamped * i16::MAX as f32).round() as i16;
        out.extend_from_slice(&quantized.to_le_bytes());
    }

    out
}

/// Formats an elapsed duration in milliseconds as `MM:SS` (or `HH:MM:SS` when >= 1 hour).
pub fn format_elapsed_timestamp(offset_ms: u64) -> String {
    let total_secs = offset_ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Formats the Markdown header written at the start of a session transcript file.
pub fn format_session_header(
    started_at_display: &str,
    preset_label: &str,
    model: &str,
    language: Option<&str>,
) -> String {
    let lang = language.unwrap_or("auto");
    format!(
        "# Session Rushknow ({started_at_display})\n\n\
* Preset : {preset_label}\n\
* Modèle : {model}\n\
* Langue : {lang}\n\n\
## Transcript\n\n"
    )
}

/// Formats a single transcribed segment as a timestamped Markdown paragraph.
pub fn format_segment_line(offset_ms: u64, text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let ts = format_elapsed_timestamp(offset_ms);
    Some(format!("[{ts}] {trimmed}\n\n"))
}

/// Formats a discreet Markdown marker inserted when a session enters a Rest Break.
pub fn format_break_marker(kind: BreakKind, duration: Duration) -> String {
    let label = match kind {
        BreakKind::Short => "Pause courte",
        BreakKind::Long => "Pause longue",
    };
    let formatted_duration = format_elapsed_timestamp(duration.as_millis() as u64);
    format!("---\n*{label} ({formatted_duration})*\n---\n\n")
}

/// Formats the Markdown summary footer appended when a session stops.
pub fn format_session_footer(duration_ms: u64, segment_count: usize, nudge_count: u32) -> String {
    let duration = format_elapsed_timestamp(duration_ms);
    format!(
        "## Résumé\n\n\
* Durée : {duration}\n\
* Segments : {segment_count}\n\
* Relances : {nudge_count}\n"
    )
}

/// Extracts up to `max_chars` trailing characters aligned cleanly on a UTF-8 word boundary.
pub fn prompt_tail(previous_text: &str, max_chars: usize) -> Option<String> {
    let trimmed = previous_text.trim();
    if trimmed.is_empty() || max_chars == 0 {
        return None;
    }
    let char_count = trimmed.chars().count();
    if char_count <= max_chars {
        return Some(trimmed.to_string());
    }
    let skip = char_count - max_chars;
    let byte_start = trimmed
        .char_indices()
        .nth(skip)
        .map(|(idx, _)| idx)
        .unwrap_or(0);
    let slice = &trimmed[byte_start..];
    let aligned = if let Some(ws_pos) = slice.find(char::is_whitespace) {
        slice[ws_pos..].trim_start()
    } else {
        slice.trim_start()
    };
    if aligned.is_empty() {
        None
    } else {
        Some(aligned.to_string())
    }
}
