use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use earshot::Detector;
use rushknow_core::vad::{VadPort, VadSignal};

/// Sample rate expected by `earshot::Detector`.
pub const SAMPLE_RATE_HZ: u32 = 16_000;

/// Frame length expected by `earshot::Detector` (256 samples = 16 ms at 16 kHz).
pub const FRAME_LEN: usize = 256;

/// Default probability threshold above which a frame is classified as speech.
const DEFAULT_SPEECH_THRESHOLD: f32 = 0.5;

/// Small hangover (8 * 16 ms = 128 ms) to avoid syllable-gap flickering.
const DEFAULT_HANGOVER_FRAMES: u32 = 8;

/// Pure local acoustic Voice Activity Detector backed by `earshot`.
pub struct AcousticVad {
    detector: Box<Detector>,
    pending: Vec<f32>,
    threshold: f32,
    hangover_frames: u32,
    hangover_remaining: u32,
    last_score: f32,
    speech_active: bool,
}

impl Default for AcousticVad {
    fn default() -> Self {
        Self::new()
    }
}

impl AcousticVad {
    pub fn new() -> Self {
        Self {
            detector: Detector::default_boxed(),
            pending: Vec::with_capacity(FRAME_LEN * 2),
            threshold: DEFAULT_SPEECH_THRESHOLD,
            hangover_frames: DEFAULT_HANGOVER_FRAMES,
            hangover_remaining: 0,
            last_score: 0.0,
            speech_active: false,
        }
    }

    /// Clears buffered samples and resets the neural/acoustic detector state.
    pub fn reset(&mut self) {
        self.detector.reset();
        self.pending.clear();
        self.hangover_remaining = 0;
        self.last_score = 0.0;
        self.speech_active = false;
    }

    /// Feeds 16 kHz mono `f32` samples and evaluates every complete 256-sample frame.
    pub fn process_samples(&mut self, samples: &[f32]) -> VadSignal {
        for &sample in samples {
            self.pending.push(sample.clamp(-1.0, 1.0));
        }

        let mut saw_speech_this_batch = false;
        let mut processed_any = false;
        let mut offset = 0;
        while offset + FRAME_LEN <= self.pending.len() {
            let frame = &self.pending[offset..offset + FRAME_LEN];
            let score = self.detector.predict_f32(frame);
            if score >= 0.0 {
                self.last_score = score;
                processed_any = true;
                if score >= self.threshold {
                    saw_speech_this_batch = true;
                    self.hangover_remaining = self.hangover_frames;
                } else if self.hangover_remaining > 0 {
                    self.hangover_remaining -= 1;
                }
            }
            offset += FRAME_LEN;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }

        if saw_speech_this_batch || self.hangover_remaining > 0 {
            self.speech_active = true;
        } else if processed_any {
            self.speech_active = false;
        }

        if self.speech_active {
            VadSignal::Speech
        } else {
            VadSignal::Silence
        }
    }
}

/// Platform `VadPort` implementation combining `AcousticVad` with an atomic mute gate.
///
/// While `mute_flag` is `true` (for example during nudge playback), `poll()` clears
/// stale audio and returns [`VadSignal::Muted`] so Rushknow never triggers on its own voice.
pub struct VadEngine {
    vad: AcousticVad,
    mute_flag: Arc<AtomicBool>,
    source_buffer: Option<Arc<Mutex<VecDeque<f32>>>>,
    scratch: Vec<f32>,
    was_muted: bool,
}

impl VadEngine {
    /// Creates a standalone `VadEngine` fed manually via [`Self::push_samples`].
    pub fn new(mute_flag: Arc<AtomicBool>) -> Self {
        Self {
            vad: AcousticVad::new(),
            mute_flag,
            source_buffer: None,
            scratch: Vec::with_capacity(FRAME_LEN * 4),
            was_muted: false,
        }
    }

    /// Creates a `VadEngine` that drains 16 kHz mono samples from a live capture buffer.
    pub fn from_buffer(
        source_buffer: Arc<Mutex<VecDeque<f32>>>,
        mute_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            vad: AcousticVad::new(),
            mute_flag,
            source_buffer: Some(source_buffer),
            scratch: Vec::with_capacity(FRAME_LEN * 4),
            was_muted: false,
        }
    }

    pub fn is_muted(&self) -> bool {
        self.mute_flag.load(Ordering::Acquire)
    }

    /// Pushes 16 kHz mono samples directly (useful for tests or offline evaluation).
    #[cfg(test)]
    pub fn push_samples(&mut self, samples: &[f32]) {
        self.scratch.extend(samples.iter().copied());
    }

    fn discard_pending_audio(&mut self) {
        self.scratch.clear();
        if let Some(buf) = &self.source_buffer {
            if let Ok(mut queue) = buf.lock() {
                queue.clear();
            }
        }
        self.vad.reset();
    }
}

impl VadPort for VadEngine {
    fn poll(&mut self) -> VadSignal {
        if self.is_muted() {
            if !self.was_muted {
                self.was_muted = true;
            }
            self.discard_pending_audio();
            return VadSignal::Muted;
        }

        if self.was_muted {
            self.was_muted = false;
            self.vad.reset();
        }

        if let Some(buf) = &self.source_buffer {
            if let Ok(mut queue) = buf.lock() {
                self.scratch.extend(queue.drain(..));
            }
        }

        let signal = self.vad.process_samples(&self.scratch);
        self.scratch.clear();
        signal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_samples_produce_silence() {
        let mute = Arc::new(AtomicBool::new(false));
        let mut engine = VadEngine::new(mute);
        engine.push_samples(&vec![0.0f32; FRAME_LEN * 4]);
        assert_eq!(engine.poll(), VadSignal::Silence);
    }

    #[test]
    fn mute_gate_returns_muted_and_clears_buffer() {
        let mute = Arc::new(AtomicBool::new(true));
        let buffer = Arc::new(Mutex::new(VecDeque::from(vec![0.5f32; FRAME_LEN * 2])));
        let mut engine = VadEngine::from_buffer(Arc::clone(&buffer), Arc::clone(&mute));

        assert_eq!(engine.poll(), VadSignal::Muted);
        assert!(buffer.lock().unwrap().is_empty());

        mute.store(false, Ordering::Release);
        assert_eq!(engine.poll(), VadSignal::Silence);
    }
}
