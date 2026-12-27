use serde::{Deserialize, Serialize};

/// Discrete signal produced by a Voice Activity Detector for a single tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VadSignal {
    /// Human speech detected.
    Speech,
    /// No human speech detected.
    Silence,
    /// Detector is muted (for example during nudge playback).
    Muted,
}

/// Port implemented by platform-specific local acoustic VAD engines.
pub trait VadPort {
    /// Polls the detector for the latest speech activity signal.
    fn poll(&mut self) -> VadSignal;
}
