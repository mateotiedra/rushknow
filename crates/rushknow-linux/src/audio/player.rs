use std::io::{Cursor, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rodio::{Decoder, OutputStream, Sink, Source};
use rushknow_core::nudge::NudgeTone;
use rushknow_core::{SplitMix64, DEFAULT_SEED};

/// Short post-playback tail guard so room echo finishes before VAD unmutes.
const POST_PLAYBACK_MUTE_TAIL: Duration = Duration::from_millis(250);
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(15);
const STDIN_CHUNK_BYTES: usize = 2048;

const CHIME_CLIPS: &[&[u8]] = &[include_bytes!("../../assets/nudges/chime_soft.ogg")];

const CHECKIN_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/checkin_01.ogg"),
    include_bytes!("../../assets/nudges/checkin_02.ogg"),
    include_bytes!("../../assets/nudges/checkin_03.ogg"),
    include_bytes!("../../assets/nudges/checkin_04.ogg"),
    include_bytes!("../../assets/nudges/checkin_05.ogg"),
    include_bytes!("../../assets/nudges/checkin_06.ogg"),
];

const THINKING_END_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/thinking_end_01.ogg"),
    include_bytes!("../../assets/nudges/thinking_end_02.ogg"),
];

const INSISTENT_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/insistent_01.ogg"),
    include_bytes!("../../assets/nudges/insistent_02.ogg"),
    include_bytes!("../../assets/nudges/insistent_03.ogg"),
    include_bytes!("../../assets/nudges/insistent_04.ogg"),
];

const BREAK_SUGGEST_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/break_suggest_01.ogg"),
    include_bytes!("../../assets/nudges/break_suggest_02.ogg"),
    include_bytes!("../../assets/nudges/break_suggest_03.ogg"),
];

const BREAK_END_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/break_end_01.ogg"),
    include_bytes!("../../assets/nudges/break_end_02.ogg"),
];

/// Draws every index once per shuffled cycle without immediate back-to-back repeats.
struct ShuffleBag {
    len: usize,
    order: Vec<usize>,
    cursor: usize,
    last: Option<usize>,
    rng: SplitMix64,
}

impl ShuffleBag {
    fn new(len: usize, seed: u64) -> Self {
        let mut bag = Self {
            len,
            order: (0..len).collect(),
            cursor: len,
            last: None,
            rng: SplitMix64::new(seed),
        };
        bag.reshuffle();
        bag
    }

    fn reshuffle(&mut self) {
        if self.len <= 1 {
            self.cursor = 0;
            return;
        }
        for i in (1..self.len).rev() {
            let j = (self.rng.next_u64() as usize) % (i + 1);
            self.order.swap(i, j);
        }
        if let Some(prev) = self.last {
            if self.order[0] == prev {
                let swap_idx = 1 + ((self.rng.next_u64() as usize) % (self.len - 1));
                self.order.swap(0, swap_idx);
            }
        }
        self.cursor = 0;
    }

    fn next(&mut self) -> usize {
        if self.len == 0 {
            return 0;
        }
        if self.cursor >= self.len {
            self.reshuffle();
        }
        let idx = self.order[self.cursor];
        self.cursor += 1;
        self.last = Some(idx);
        idx
    }
}

fn default_seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(DEFAULT_SEED)
}

/// Cancellation handle for a single active nudge playback.
struct PlaybackHandle {
    cancel: Arc<AtomicBool>,
}

/// RAII guard releasing the shared playback state only if this handle is still current.
struct PlaybackSessionGuard {
    playing_flag: Arc<AtomicBool>,
    current: Arc<Mutex<Option<PlaybackHandle>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for PlaybackSessionGuard {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.current.lock() {
            if let Some(active) = slot.as_ref() {
                if Arc::ptr_eq(&active.cancel, &self.cancel) {
                    *slot = None;
                    self.playing_flag.store(false, Ordering::Release);
                }
            }
        }
    }
}

/// Embedded French voice nudge player that automatically mutes VAD during playback
/// and supports instant interruption.
#[derive(Clone)]
pub struct NudgePlayer {
    mute_flag: Arc<AtomicBool>,
    current: Arc<Mutex<Option<PlaybackHandle>>>,
    checkin_bag: Arc<Mutex<ShuffleBag>>,
    thinking_end_bag: Arc<Mutex<ShuffleBag>>,
    insistent_bag: Arc<Mutex<ShuffleBag>>,
    break_suggest_bag: Arc<Mutex<ShuffleBag>>,
    break_end_bag: Arc<Mutex<ShuffleBag>>,
}

impl NudgePlayer {
    pub fn new(mute_flag: Arc<AtomicBool>) -> Self {
        Self::new_with_seed(mute_flag, default_seed())
    }

    pub fn new_with_seed(mute_flag: Arc<AtomicBool>, seed: u64) -> Self {
        Self {
            mute_flag,
            current: Arc::new(Mutex::new(None)),
            checkin_bag: Arc::new(Mutex::new(ShuffleBag::new(
                CHECKIN_CLIPS.len(),
                seed ^ 0x1111_2222_3333_4444,
            ))),
            thinking_end_bag: Arc::new(Mutex::new(ShuffleBag::new(
                THINKING_END_CLIPS.len(),
                seed ^ 0x5555_6666_7777_8888,
            ))),
            insistent_bag: Arc::new(Mutex::new(ShuffleBag::new(
                INSISTENT_CLIPS.len(),
                seed ^ 0x9999_AAAA_BBBB_CCCC,
            ))),
            break_suggest_bag: Arc::new(Mutex::new(ShuffleBag::new(
                BREAK_SUGGEST_CLIPS.len(),
                seed ^ 0xDDDD_EEEE_1234_5678,
            ))),
            break_end_bag: Arc::new(Mutex::new(ShuffleBag::new(
                BREAK_END_CLIPS.len(),
                seed ^ 0x8765_4321_FEDC_BA98,
            ))),
        }
    }

    /// Returns `true` when a nudge clip is currently playing.
    #[cfg(test)]
    pub fn is_playing(&self) -> bool {
        self.mute_flag.load(Ordering::Acquire)
    }

    /// Immediately cancels any active nudge playback and releases the VAD mute gate.
    pub fn stop(&self) {
        if let Ok(mut slot) = self.current.lock() {
            if let Some(active) = slot.take() {
                active.cancel.store(true, Ordering::Release);
            }
        }
        self.mute_flag.store(false, Ordering::Release);
    }

    /// Selects the next embedded clip for `tone` using a non-repeating shuffle bag.
    pub fn select_clip(&self, tone: NudgeTone) -> &'static [u8] {
        match tone {
            NudgeTone::PreAlert => CHIME_CLIPS[0],
            NudgeTone::CheckIn => {
                let idx = self
                    .checkin_bag
                    .lock()
                    .map(|mut bag| bag.next())
                    .unwrap_or(0);
                CHECKIN_CLIPS[idx % CHECKIN_CLIPS.len()]
            }
            NudgeTone::ThinkingWindowEnded => {
                let idx = self
                    .thinking_end_bag
                    .lock()
                    .map(|mut bag| bag.next())
                    .unwrap_or(0);
                THINKING_END_CLIPS[idx % THINKING_END_CLIPS.len()]
            }
            NudgeTone::Insistent => {
                let idx = self
                    .insistent_bag
                    .lock()
                    .map(|mut bag| bag.next())
                    .unwrap_or(0);
                INSISTENT_CLIPS[idx % INSISTENT_CLIPS.len()]
            }
        }
    }

    /// Selects the next embedded Break Suggestion clip using a non-repeating shuffle bag.
    pub fn select_break_suggestion_clip(&self) -> &'static [u8] {
        let idx = self
            .break_suggest_bag
            .lock()
            .map(|mut bag| bag.next())
            .unwrap_or(0);
        BREAK_SUGGEST_CLIPS[idx % BREAK_SUGGEST_CLIPS.len()]
    }

    /// Selects the next embedded Rest Break completion clip using a non-repeating shuffle bag.
    pub fn select_break_end_clip(&self) -> &'static [u8] {
        let idx = self
            .break_end_bag
            .lock()
            .map(|mut bag| bag.next())
            .unwrap_or(0);
        BREAK_END_CLIPS[idx % BREAK_END_CLIPS.len()]
    }

    /// Builds the chime + voice clip sequence for a vocal Break Suggestion.
    pub fn break_suggestion_sequence(&self) -> [&'static [u8]; 2] {
        [CHIME_CLIPS[0], self.select_break_suggestion_clip()]
    }

    /// Builds the chime + voice clip sequence for Rest Break completion.
    pub fn break_end_sequence(&self) -> [&'static [u8]; 2] {
        [CHIME_CLIPS[0], self.select_break_end_clip()]
    }

    /// Plays a French spoken nudge asynchronously, cancelling any previous playback.
    pub fn play_nudge(&self, tone: NudgeTone) {
        self.play_sequence(vec![self.select_clip(tone)]);
    }

    /// Plays the soft chime followed by a non-repeating Break Suggestion clip asynchronously.
    pub fn play_break_suggestion(&self) {
        self.play_sequence(self.break_suggestion_sequence().into());
    }

    /// Plays the soft chime followed by a non-repeating Rest Break completion clip asynchronously.
    pub fn play_break_end(&self) {
        self.play_sequence(self.break_end_sequence().into());
    }

    fn play_sequence(&self, clips: Vec<&'static [u8]>) {
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.current.lock() {
            if let Some(prev) = slot.replace(PlaybackHandle {
                cancel: Arc::clone(&cancel),
            }) {
                prev.cancel.store(true, Ordering::Release);
            }
        }
        self.mute_flag.store(true, Ordering::Release);

        let guard = PlaybackSessionGuard {
            playing_flag: Arc::clone(&self.mute_flag),
            current: Arc::clone(&self.current),
            cancel: Arc::clone(&cancel),
        };

        let spawned = thread::Builder::new()
            .name("rushknow-nudge-player".to_string())
            .spawn(move || {
                let _guard = guard;
                for clip_bytes in clips {
                    if cancel.load(Ordering::Acquire) {
                        break;
                    }
                    if let Err(err) = play_ogg_blocking(clip_bytes, &cancel) {
                        eprintln!("[rushknow-audio] impossible de jouer le nudge : {err}");
                        break;
                    }
                }
                sleep_echo_tail(&cancel);
            });
        if spawned.is_err() {
            self.stop();
        }
    }
}

fn sleep_echo_tail(cancel: &AtomicBool) {
    let deadline = Instant::now() + POST_PLAYBACK_MUTE_TAIL;
    while !cancel.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let step = (deadline - now).min(CANCEL_POLL_INTERVAL);
        thread::sleep(step);
    }
}

struct DecodedPcm {
    sample_rate: u32,
    channels: u16,
    s16le_bytes: Vec<u8>,
}

fn decode_ogg_to_s16le(bytes: &'static [u8]) -> Result<DecodedPcm, String> {
    let source = Decoder::new(Cursor::new(bytes))
        .map_err(|err| format!("décodage Ogg Vorbis échoué : {err}"))?;
    let sample_rate = source.sample_rate();
    let channels = source.channels();
    let mut s16le_bytes = Vec::new();
    for sample in source {
        s16le_bytes.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(DecodedPcm {
        sample_rate,
        channels,
        s16le_bytes,
    })
}

fn play_pcm_with_command(
    program: &str,
    args: &[String],
    pcm: &DecodedPcm,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("impossible de lancer {program} : {err}"))?;

    let mut write_err = None;
    if let Some(mut stdin) = child.stdin.take() {
        for chunk in pcm.s16le_bytes.chunks(STDIN_CHUNK_BYTES) {
            if cancel.load(Ordering::Acquire) {
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            if let Err(err) = stdin.write_all(chunk) {
                write_err = Some(err);
                break;
            }
        }
    }

    let status = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(());
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => thread::sleep(CANCEL_POLL_INTERVAL),
            Err(err) => return Err(format!("attente de {program} échouée : {err}")),
        }
    };

    if status.success() && write_err.is_none() {
        return Ok(());
    }

    let mut stderr = String::new();
    if let Some(mut err_pipe) = child.stderr.take() {
        let _ = err_pipe.read_to_string(&mut stderr);
    }
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        Err(format!("{program} a échoué ({status}) : {stderr}"))
    } else if let Some(err) = write_err {
        Err(format!("{program} a échoué ({status}) : écriture stdin : {err}"))
    } else {
        Err(format!("{program} a échoué ({status})"))
    }
}

fn play_pcm_via_pw_play(pcm: &DecodedPcm, cancel: &AtomicBool) -> Result<(), String> {
    let args = vec![
        "--raw".to_string(),
        format!("--rate={}", pcm.sample_rate),
        format!("--channels={}", pcm.channels),
        "--format=s16".to_string(),
        "--media-role=Notification".to_string(),
        "-P".to_string(),
        "{ application.name = \"rushknow\" node.name = \"rushknow-nudge\" media.name = \"Rushknow Nudge\" }".to_string(),
        "-".to_string(),
    ];
    play_pcm_with_command("pw-play", &args, pcm, cancel)
}

fn play_pcm_via_paplay(pcm: &DecodedPcm, cancel: &AtomicBool) -> Result<(), String> {
    let args = vec![
        "--raw".to_string(),
        format!("--rate={}", pcm.sample_rate),
        format!("--channels={}", pcm.channels),
        "--format=s16le".to_string(),
        "--client-name=rushknow".to_string(),
        "--stream-name=Rushknow Nudge".to_string(),
    ];
    play_pcm_with_command("paplay", &args, pcm, cancel)
}

fn play_ogg_via_rodio(bytes: &'static [u8], cancel: &AtomicBool) -> Result<(), String> {
    let (_stream, stream_handle) =
        OutputStream::try_default().map_err(|err| format!("sortie audio indisponible : {err}"))?;
    let sink = Sink::try_new(&stream_handle)
        .map_err(|err| format!("impossible de créer le canal de lecture : {err}"))?;
    let source = Decoder::new(Cursor::new(bytes))
        .map_err(|err| format!("décodage Ogg Vorbis échoué : {err}"))?;
    sink.append(source);
    while !sink.empty() {
        if cancel.load(Ordering::Acquire) {
            sink.stop();
            return Ok(());
        }
        thread::sleep(CANCEL_POLL_INTERVAL);
    }
    Ok(())
}

fn play_ogg_blocking(bytes: &'static [u8], cancel: &AtomicBool) -> Result<(), String> {
    let pcm = decode_ogg_to_s16le(bytes)?;

    let pw_err = match play_pcm_via_pw_play(&pcm, cancel) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    let pa_err = match play_pcm_via_paplay(&pcm, cancel) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    let rodio_err = match play_ogg_via_rodio(bytes, cancel) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    Err(format!(
        "aucun backend audio n'a pu jouer le nudge ({pw_err} ; {pa_err} ; {rodio_err})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_embedded_clips() -> impl Iterator<Item = &'static &'static [u8]> {
        CHIME_CLIPS
            .iter()
            .chain(CHECKIN_CLIPS.iter())
            .chain(THINKING_END_CLIPS.iter())
            .chain(INSISTENT_CLIPS.iter())
            .chain(BREAK_SUGGEST_CLIPS.iter())
            .chain(BREAK_END_CLIPS.iter())
    }

    #[test]
    fn embedded_clips_are_valid_ogg_streams() {
        for clip in all_embedded_clips() {
            assert!(clip.len() > 1024, "clip unexpectedly small");
            assert_eq!(&clip[..4], b"OggS", "clip does not start with OggS magic");
        }
    }

    #[test]
    fn shuffle_bag_visits_all_clips_without_immediate_repeats() {
        let player = NudgePlayer::new_with_seed(Arc::new(AtomicBool::new(false)), 42);
        let mut seen = Vec::new();
        let mut prev: Option<*const u8> = None;
        for _ in 0..CHECKIN_CLIPS.len() * 3 {
            let clip = player.select_clip(NudgeTone::CheckIn);
            let ptr = clip.as_ptr();
            if let Some(p) = prev {
                assert_ne!(ptr, p, "shuffle bag repeated the same clip back-to-back");
            }
            prev = Some(ptr);
            seen.push(ptr);
        }
        // First cycle must visit every check-in clip exactly once.
        let mut first_cycle: Vec<*const u8> = seen[..CHECKIN_CLIPS.len()].to_vec();
        first_cycle.sort();
        first_cycle.dedup();
        assert_eq!(first_cycle.len(), CHECKIN_CLIPS.len());

        assert_eq!(player.select_clip(NudgeTone::PreAlert), CHIME_CLIPS[0]);
        let t1 = player.select_clip(NudgeTone::ThinkingWindowEnded);
        let t2 = player.select_clip(NudgeTone::ThinkingWindowEnded);
        assert_ne!(t1.as_ptr(), t2.as_ptr());
    }

    #[test]
    fn break_suggestion_and_break_end_shuffle_bags_do_not_repeat() {
        let player = NudgePlayer::new_with_seed(Arc::new(AtomicBool::new(false)), 99);

        let mut suggest_seen = Vec::new();
        let mut prev_suggest: Option<&'static [u8]> = None;
        for _ in 0..BREAK_SUGGEST_CLIPS.len() * 3 {
            let seq = player.break_suggestion_sequence();
            assert_eq!(seq.len(), 2, "break suggestion should prepend soft chime");
            assert_eq!(seq[0], CHIME_CLIPS[0]);
            if let Some(p) = prev_suggest {
                assert_ne!(seq[1], p, "break suggestion bag repeated back-to-back");
            }
            prev_suggest = Some(seq[1]);
            suggest_seen.push(seq[1]);
        }
        let mut first_suggest_cycle: Vec<&'static [u8]> =
            suggest_seen[..BREAK_SUGGEST_CLIPS.len()].to_vec();
        first_suggest_cycle.sort();
        first_suggest_cycle.dedup();
        assert_eq!(first_suggest_cycle.len(), BREAK_SUGGEST_CLIPS.len());

        let mut prev_end: Option<&'static [u8]> = None;
        for _ in 0..BREAK_END_CLIPS.len() * 3 {
            let seq = player.break_end_sequence();
            assert_eq!(seq.len(), 2, "break end should prepend soft chime");
            assert_eq!(seq[0], CHIME_CLIPS[0]);
            if let Some(p) = prev_end {
                assert_ne!(seq[1], p, "break end bag repeated back-to-back");
            }
            prev_end = Some(seq[1]);
        }
    }

    #[test]
    fn stop_and_superseded_guards_preserve_newer_playback_state() {
        let mute = Arc::new(AtomicBool::new(false));
        let player = NudgePlayer::new_with_seed(Arc::clone(&mute), 7);
        assert!(!player.is_playing());

        let c1 = Arc::new(AtomicBool::new(false));
        let c2 = Arc::new(AtomicBool::new(false));
        {
            let mut slot = player.current.lock().unwrap();
            *slot = Some(PlaybackHandle {
                cancel: Arc::clone(&c1),
            });
            player.mute_flag.store(true, Ordering::Release);
        }
        let g1 = PlaybackSessionGuard {
            playing_flag: Arc::clone(&player.mute_flag),
            current: Arc::clone(&player.current),
            cancel: Arc::clone(&c1),
        };

        // Simulate a newer playback superseding g1.
        {
            let mut slot = player.current.lock().unwrap();
            if let Some(prev) = slot.replace(PlaybackHandle {
                cancel: Arc::clone(&c2),
            }) {
                prev.cancel.store(true, Ordering::Release);
            }
        }
        assert!(c1.load(Ordering::Acquire));
        assert!(!c2.load(Ordering::Acquire));

        // Dropping the superseded guard must NOT clear the active playing flag.
        drop(g1);
        assert!(player.is_playing());

        // Calling stop() cancels c2 and immediately clears is_playing().
        player.stop();
        assert!(c2.load(Ordering::Acquire));
        assert!(!player.is_playing());
    }

    #[test]
    fn play_pcm_with_command_stops_early_when_cancelled() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let killer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(30));
            cancel_bg.store(true, Ordering::Release);
        });

        let pcm = DecodedPcm {
            sample_rate: 24_000,
            channels: 1,
            s16le_bytes: Vec::new(),
        };
        let started = Instant::now();
        let res = play_pcm_with_command("sleep", &["5".to_string()], &pcm, &cancel);
        let elapsed = started.elapsed();
        killer.join().unwrap();

        assert!(res.is_ok(), "cancelled command should exit cleanly: {res:?}");
        assert!(
            elapsed < Duration::from_millis(500),
            "command took too long to cancel: {elapsed:?}"
        );
    }

    #[test]
    fn embedded_clips_decode_to_non_empty_pcm() {
        for clip in all_embedded_clips() {
            let pcm = decode_ogg_to_s16le(clip).expect("clip should decode");
            assert_eq!(pcm.sample_rate, 24_000, "unexpected sample rate");
            assert_eq!(pcm.channels, 1, "expected mono audio");
            assert!(!pcm.s16le_bytes.is_empty(), "decoded PCM is empty");
            assert_eq!(
                pcm.s16le_bytes.len() % 2,
                0,
                "s16le byte length must be even"
            );
        }
    }

    #[test]
    #[ignore = "live PipeWire playback smoke test; run with --ignored"]
    fn live_nudge_playback_succeeds() {
        let cancel = AtomicBool::new(false);
        play_ogg_blocking(CHECKIN_CLIPS[0], &cancel).expect("live nudge playback failed");
    }
}
