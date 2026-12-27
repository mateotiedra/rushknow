use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rodio::{Decoder, OutputStream, Sink};
use rushknow_core::nudge::NudgeTone;

/// Short post-playback tail guard so room echo finishes before VAD unmutes.
const POST_PLAYBACK_MUTE_TAIL: Duration = Duration::from_millis(250);

const GENTLE_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/gentle_01.ogg"),
    include_bytes!("../../assets/nudges/gentle_02.ogg"),
];

const INSISTENT_CLIPS: &[&[u8]] = &[
    include_bytes!("../../assets/nudges/insistent_01.ogg"),
    include_bytes!("../../assets/nudges/insistent_02.ogg"),
    include_bytes!("../../assets/nudges/insistent_03.ogg"),
    include_bytes!("../../assets/nudges/insistent_04.ogg"),
];

/// RAII guard keeping the shared VAD mute gate active across overlapping playbacks.
struct PlaybackMuteGuard {
    mute_flag: Arc<AtomicBool>,
    active_count: Arc<AtomicUsize>,
}

impl PlaybackMuteGuard {
    fn acquire(mute_flag: Arc<AtomicBool>, active_count: Arc<AtomicUsize>) -> Self {
        active_count.fetch_add(1, Ordering::AcqRel);
        mute_flag.store(true, Ordering::Release);
        Self {
            mute_flag,
            active_count,
        }
    }
}

impl Drop for PlaybackMuteGuard {
    fn drop(&mut self) {
        if self.active_count.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.mute_flag.store(false, Ordering::Release);
        }
    }
}

/// Embedded French voice nudge player that automatically mutes VAD during playback.
#[derive(Clone)]
pub struct NudgePlayer {
    mute_flag: Arc<AtomicBool>,
    active_count: Arc<AtomicUsize>,
    gentle_index: Arc<AtomicUsize>,
    insistent_index: Arc<AtomicUsize>,
}

impl NudgePlayer {
    pub fn new(mute_flag: Arc<AtomicBool>) -> Self {
        Self {
            mute_flag,
            active_count: Arc::new(AtomicUsize::new(0)),
            gentle_index: Arc::new(AtomicUsize::new(0)),
            insistent_index: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Selects the next embedded French clip for `tone` using round-robin rotation.
    pub fn select_clip(&self, tone: NudgeTone) -> &'static [u8] {
        match tone {
            NudgeTone::Gentle => {
                let idx = self.gentle_index.fetch_add(1, Ordering::Relaxed);
                GENTLE_CLIPS[idx % GENTLE_CLIPS.len()]
            }
            NudgeTone::Insistent => {
                let idx = self.insistent_index.fetch_add(1, Ordering::Relaxed);
                INSISTENT_CLIPS[idx % INSISTENT_CLIPS.len()]
            }
        }
    }

    /// Plays a French spoken nudge asynchronously while holding the VAD mute gate.
    pub fn play_nudge(&self, tone: NudgeTone) {
        let clip_bytes = self.select_clip(tone);
        let guard = PlaybackMuteGuard::acquire(
            Arc::clone(&self.mute_flag),
            Arc::clone(&self.active_count),
        );

        thread::Builder::new()
            .name("rushknow-nudge-player".to_string())
            .spawn(move || {
                let _guard = guard;
                if let Err(err) = play_ogg_blocking(clip_bytes) {
                    eprintln!("[rushknow-audio] impossible de jouer le nudge : {err}");
                }
                thread::sleep(POST_PLAYBACK_MUTE_TAIL);
            })
            .ok();
    }
}

fn play_ogg_blocking(bytes: &'static [u8]) -> Result<(), String> {
    let (_stream, stream_handle) =
        OutputStream::try_default().map_err(|err| format!("sortie audio indisponible : {err}"))?;
    let sink = Sink::try_new(&stream_handle)
        .map_err(|err| format!("impossible de créer le canal de lecture : {err}"))?;
    let source = Decoder::new(Cursor::new(bytes))
        .map_err(|err| format!("décodage Ogg Vorbis échoué : {err}"))?;
    sink.append(source);
    sink.sleep_until_end();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_clips_are_valid_ogg_streams() {
        for clip in GENTLE_CLIPS.iter().chain(INSISTENT_CLIPS.iter()) {
            assert!(clip.len() > 1024, "clip unexpectedly small");
            assert_eq!(&clip[..4], b"OggS", "clip does not start with OggS magic");
        }
    }

    #[test]
    fn clip_selection_rotates_round_robin() {
        let player = NudgePlayer::new(Arc::new(AtomicBool::new(false)));
        let g1 = player.select_clip(NudgeTone::Gentle);
        let g2 = player.select_clip(NudgeTone::Gentle);
        let g3 = player.select_clip(NudgeTone::Gentle);
        assert_eq!(g1, GENTLE_CLIPS[0]);
        assert_eq!(g2, GENTLE_CLIPS[1]);
        assert_eq!(g3, GENTLE_CLIPS[0]);

        let i1 = player.select_clip(NudgeTone::Insistent);
        let i2 = player.select_clip(NudgeTone::Insistent);
        assert_eq!(i1, INSISTENT_CLIPS[0]);
        assert_eq!(i2, INSISTENT_CLIPS[1]);
    }

    #[test]
    fn overlapping_mute_guards_keep_gate_closed_until_last_drops() {
        let mute = Arc::new(AtomicBool::new(false));
        let count = Arc::new(AtomicUsize::new(0));

        let g1 = PlaybackMuteGuard::acquire(Arc::clone(&mute), Arc::clone(&count));
        assert!(mute.load(Ordering::Acquire));

        let g2 = PlaybackMuteGuard::acquire(Arc::clone(&mute), Arc::clone(&count));
        drop(g1);
        assert!(mute.load(Ordering::Acquire));

        drop(g2);
        assert!(!mute.load(Ordering::Acquire));
    }
}
