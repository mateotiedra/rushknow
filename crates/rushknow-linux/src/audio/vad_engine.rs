use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

/// Stricter speech threshold while nudges play so residual echo cannot trigger barge-in.
const BARGE_IN_SPEECH_THRESHOLD: f32 = 0.65;

/// Sustained speech required to interrupt a playing nudge (12 * 16 ms = 192 ms).
const BARGE_IN_CONFIRM_FRAMES: u32 = 12;

/// Allows tiny inter-syllable dips during barge-in confirmation.
const BARGE_IN_SILENCE_TOLERANCE: u32 = 2;

/// Rolling 500 ms buffer kept during barge-in confirmation so STT receives the start.
const MAX_BARGE_IN_BUFFER_SAMPLES: usize = SAMPLE_RATE_HZ as usize / 2;

/// Result of polling [`VadEngine`] with optional AEC-backed voice barge-in detection.
#[derive(Debug, PartialEq)]
pub enum VadPollOutcome {
    Normal(VadSignal, Vec<f32>),
    Muted,
    BargeIn {
        samples: Vec<f32>,
        confirmed_duration: Duration,
    },
}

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

    /// Evaluates complete 256-sample frames and returns valid speech probability scores
    /// paired with their PCM frames without mutating `speech_active` or hangover state.
    pub fn evaluate_frames(&mut self, samples: &[f32]) -> Vec<(f32, [f32; FRAME_LEN])> {
        for &sample in samples {
            self.pending.push(sample.clamp(-1.0, 1.0));
        }

        let mut frames = Vec::new();
        let mut offset = 0;
        while offset + FRAME_LEN <= self.pending.len() {
            let frame = &self.pending[offset..offset + FRAME_LEN];
            let mut frame_arr = [0.0f32; FRAME_LEN];
            frame_arr.copy_from_slice(frame);
            let score = self.detector.predict_f32(&frame_arr);
            if score >= 0.0 {
                self.last_score = score;
                frames.push((score, frame_arr));
            }
            offset += FRAME_LEN;
        }
        if offset > 0 {
            self.pending.drain(..offset);
        }
        frames
    }
}

/// Platform `VadPort` implementation combining `AcousticVad` with an atomic mute gate.
///
/// While `mute_flag` is `true` (for example during nudge playback), `poll()` clears
/// stale audio and returns [`VadSignal::Muted`] so Rushknow never triggers on its own voice.
/// When PipeWire AEC is active, `poll_with_barge_in()` can detect sustained user speech
/// above a stricter threshold to interrupt nudge playback immediately.
pub struct VadEngine {
    vad: AcousticVad,
    mute_flag: Arc<AtomicBool>,
    source_buffer: Option<Arc<Mutex<VecDeque<f32>>>>,
    scratch: Vec<f32>,
    was_muted: bool,
    barge_in_enabled: bool,
    barge_in_speech_frames: u32,
    barge_in_silence_frames: u32,
    barge_in_samples: VecDeque<f32>,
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
            barge_in_enabled: false,
            barge_in_speech_frames: 0,
            barge_in_silence_frames: 0,
            barge_in_samples: VecDeque::with_capacity(MAX_BARGE_IN_BUFFER_SAMPLES),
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
            barge_in_enabled: false,
            barge_in_speech_frames: 0,
            barge_in_silence_frames: 0,
            barge_in_samples: VecDeque::with_capacity(MAX_BARGE_IN_BUFFER_SAMPLES),
        }
    }

    pub fn set_barge_in_enabled(&mut self, enabled: bool) {
        self.barge_in_enabled = enabled;
        if !enabled {
            self.reset_barge_in();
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

    /// Evaluates newly captured samples and returns both the [`VadSignal`] and the raw
    /// 16 kHz mono PCM samples drained from the capture buffer.
    ///
    /// When muted, pending audio is discarded and `(VadSignal::Muted, Vec::new())` is returned
    /// so nudge playback never leaks into the transcript.
    pub fn poll_with_samples(&mut self) -> (VadSignal, Vec<f32>) {
        if self.is_muted() {
            if !self.was_muted {
                self.was_muted = true;
            }
            self.discard_pending_audio();
            return (VadSignal::Muted, Vec::new());
        }

        if self.was_muted {
            self.was_muted = false;
            self.reset_barge_in();
            self.vad.reset();
        }

        if let Some(buf) = &self.source_buffer {
            if let Ok(mut queue) = buf.lock() {
                self.scratch.extend(queue.drain(..));
            }
        }

        let signal = self.vad.process_samples(&self.scratch);
        let samples = std::mem::take(&mut self.scratch);
        self.scratch.reserve(FRAME_LEN * 4);
        (signal, samples)
    }

    /// Polls audio and, when muted with AEC-backed barge-in enabled, detects sustained
    /// user speech so Rushknow can stop speaking immediately.
    pub fn poll_with_barge_in(&mut self) -> VadPollOutcome {
        if self.is_muted() {
            if !self.barge_in_enabled {
                self.was_muted = true;
                self.discard_pending_audio();
                return VadPollOutcome::Muted;
            }

            if !self.was_muted {
                self.was_muted = true;
                self.reset_barge_in();
                self.vad.reset();
            }

            if let Some(buf) = &self.source_buffer {
                if let Ok(mut queue) = buf.lock() {
                    self.scratch.extend(queue.drain(..));
                }
            }
            let drained = std::mem::take(&mut self.scratch);
            self.scratch.reserve(FRAME_LEN * 4);

            let frames = self.vad.evaluate_frames(&drained);
            if let Some(confirmed_duration) = self.update_barge_in_frames(&frames) {
                let samples: Vec<f32> = self.barge_in_samples.drain(..).collect();
                self.reset_barge_in();
                self.was_muted = false;
                self.vad.speech_active = true;
                self.vad.hangover_remaining = self.vad.hangover_frames;
                return VadPollOutcome::BargeIn {
                    samples,
                    confirmed_duration,
                };
            }
            return VadPollOutcome::Muted;
        }

        let (signal, samples) = self.poll_with_samples();
        VadPollOutcome::Normal(signal, samples)
    }

    fn push_barge_in_samples(&mut self, samples: &[f32]) {
        self.barge_in_samples.extend(samples.iter().copied());
        if self.barge_in_samples.len() > MAX_BARGE_IN_BUFFER_SAMPLES {
            let excess = self.barge_in_samples.len() - MAX_BARGE_IN_BUFFER_SAMPLES;
            self.barge_in_samples.drain(..excess);
        }
    }

    fn update_barge_in_frames(
        &mut self,
        frames: &[(f32, [f32; FRAME_LEN])],
    ) -> Option<Duration> {
        for (score, frame) in frames {
            if *score >= BARGE_IN_SPEECH_THRESHOLD {
                self.push_barge_in_samples(frame);
                self.barge_in_speech_frames = self.barge_in_speech_frames.saturating_add(1);
                self.barge_in_silence_frames = 0;
                if self.barge_in_speech_frames >= BARGE_IN_CONFIRM_FRAMES {
                    let duration_ms = (self.barge_in_speech_frames as u64)
                        * (FRAME_LEN as u64)
                        * 1000
                        / (SAMPLE_RATE_HZ as u64);
                    return Some(Duration::from_millis(duration_ms));
                }
            } else {
                self.barge_in_silence_frames = self.barge_in_silence_frames.saturating_add(1);
                if self.barge_in_silence_frames > BARGE_IN_SILENCE_TOLERANCE {
                    self.barge_in_speech_frames = 0;
                    self.barge_in_samples.clear();
                } else if self.barge_in_speech_frames > 0 {
                    self.push_barge_in_samples(frame);
                }
            }
        }
        None
    }

    fn reset_barge_in(&mut self) {
        self.barge_in_speech_frames = 0;
        self.barge_in_silence_frames = 0;
        self.barge_in_samples.clear();
    }

    fn discard_pending_audio(&mut self) {
        self.scratch.clear();
        self.reset_barge_in();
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
        self.poll_with_samples().0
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

    #[test]
    fn poll_with_samples_returns_drained_audio_when_unmuted_and_empty_when_muted() {
        let mute = Arc::new(AtomicBool::new(false));
        let input = vec![0.05f32; FRAME_LEN];
        let buffer = Arc::new(Mutex::new(VecDeque::from(input.clone())));
        let mut engine = VadEngine::from_buffer(Arc::clone(&buffer), Arc::clone(&mute));

        let (sig, drained) = engine.poll_with_samples();
        assert_eq!(sig, VadSignal::Silence);
        assert_eq!(drained, input);
        assert!(buffer.lock().unwrap().is_empty());

        buffer.lock().unwrap().extend(vec![0.4f32; FRAME_LEN]);
        mute.store(true, Ordering::Release);
        let (sig_muted, drained_muted) = engine.poll_with_samples();
        assert_eq!(sig_muted, VadSignal::Muted);
        assert!(drained_muted.is_empty());
        assert!(buffer.lock().unwrap().is_empty());
    }

    #[test]
    fn poll_with_barge_in_muted_without_aec_discards_audio() {
        let mute = Arc::new(AtomicBool::new(true));
        let buffer = Arc::new(Mutex::new(VecDeque::from(vec![0.25f32; FRAME_LEN * 2])));
        let mut engine = VadEngine::from_buffer(Arc::clone(&buffer), Arc::clone(&mute));
        assert_eq!(engine.poll_with_barge_in(), VadPollOutcome::Muted);
        assert!(buffer.lock().unwrap().is_empty());
    }

    #[test]
    fn poll_with_barge_in_ignores_silence_and_confirms_sustained_scores() {
        let mute = Arc::new(AtomicBool::new(true));
        let buffer = Arc::new(Mutex::new(VecDeque::from(vec![0.0f32; FRAME_LEN * 14])));
        let mut engine = VadEngine::from_buffer(Arc::clone(&buffer), Arc::clone(&mute));
        engine.set_barge_in_enabled(true);

        assert_eq!(engine.poll_with_barge_in(), VadPollOutcome::Muted);
        assert_eq!(engine.barge_in_speech_frames, 0);

        let mut frames = vec![(0.8f32, [0.3f32; FRAME_LEN]); 5];
        frames.extend(vec![(0.1f32, [0.0f32; FRAME_LEN]); 3]); // exceeds tolerance -> resets streak
        assert_eq!(engine.update_barge_in_frames(&frames), None);
        assert_eq!(engine.barge_in_speech_frames, 0);
        assert!(engine.barge_in_samples.is_empty());

        let mut sustained = vec![(0.8f32, [0.4f32; FRAME_LEN]); 6];
        sustained.extend(vec![(0.2f32, [0.1f32; FRAME_LEN]); 2]); // within tolerance
        sustained.extend(vec![(0.9f32, [0.5f32; FRAME_LEN]); 6]); // reaches 12 speech frames
        assert_eq!(
            engine.update_barge_in_frames(&sustained),
            Some(Duration::from_millis(192))
        );
        assert_eq!(engine.barge_in_samples.len(), FRAME_LEN * 14);
    }

    #[test]
    fn barge_in_silence_reset_mid_tick_preserves_following_speech_frames() {
        let mute = Arc::new(AtomicBool::new(true));
        let mut engine = VadEngine::new(mute);
        engine.set_barge_in_enabled(true);

        let mut frames = vec![(0.1f32, [0.0f32; FRAME_LEN]); 4];
        frames.extend(vec![(0.9f32, [0.5f32; FRAME_LEN]); 12]);

        assert_eq!(
            engine.update_barge_in_frames(&frames),
            Some(Duration::from_millis(192))
        );
        assert_eq!(engine.barge_in_samples.len(), 12 * FRAME_LEN);
        assert!(engine.barge_in_samples.iter().all(|&s| s == 0.5f32));
    }
}
