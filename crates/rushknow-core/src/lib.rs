pub mod budget;
pub mod config;
pub mod drift;
pub mod nudge;
pub mod preset;
pub mod session;
pub mod transcript;
pub mod vad;

pub use budget::PauseBudget;
pub use config::{
    AppConfig, BreakKind, DriftSensitivity, FocusConfig, FocusMode, OverlayEdge, OverlayPosition,
    TranscriptionConfig,
};
pub use drift::{FocusDriftBaseline, FocusDriftSnapshot, FocusDriftTracker};
pub use nudge::{NudgeEvent, NudgePolicy, NudgeTickOutcome, NudgeTone, SplitMix64, DEFAULT_SEED};
pub use preset::{Preset, PresetConfig};
pub use session::{
    BreakSuggestionReason, BreakSuggestionState, Session, SessionEvent, SessionState,
};
pub use transcript::{encode_wav_pcm16, AudioSegment, SegmenterConfig, SpeechSegmenter};
pub use vad::{VadPort, VadSignal};
