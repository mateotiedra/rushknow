use std::io::{Cursor, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use rodio::{Decoder, OutputStream, Sink, Source};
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
) -> Result<(), String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("impossible de lancer {program} : {err}"))?;

    let write_err = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&pcm.s16le_bytes).err()
    } else {
        None
    };

    let output = child
        .wait_with_output()
        .map_err(|err| format!("attente de {program} échouée : {err}"))?;

    if output.status.success() && write_err.is_none() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        Err(format!("{program} a échoué ({}) : {stderr}", output.status))
    } else if let Some(err) = write_err {
        Err(format!(
            "{program} a échoué ({}) : écriture stdin : {err}",
            output.status
        ))
    } else {
        Err(format!("{program} a échoué ({})", output.status))
    }
}

fn play_pcm_via_pw_play(pcm: &DecodedPcm) -> Result<(), String> {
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
    play_pcm_with_command("pw-play", &args, pcm)
}

fn play_pcm_via_paplay(pcm: &DecodedPcm) -> Result<(), String> {
    let args = vec![
        "--raw".to_string(),
        format!("--rate={}", pcm.sample_rate),
        format!("--channels={}", pcm.channels),
        "--format=s16le".to_string(),
        "--client-name=rushknow".to_string(),
        "--stream-name=Rushknow Nudge".to_string(),
    ];
    play_pcm_with_command("paplay", &args, pcm)
}

fn play_ogg_via_rodio(bytes: &'static [u8]) -> Result<(), String> {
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

fn play_ogg_blocking(bytes: &'static [u8]) -> Result<(), String> {
    let pcm = decode_ogg_to_s16le(bytes)?;

    let pw_err = match play_pcm_via_pw_play(&pcm) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    let pa_err = match play_pcm_via_paplay(&pcm) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };

    let rodio_err = match play_ogg_via_rodio(bytes) {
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

    #[test]
    fn embedded_clips_decode_to_non_empty_pcm() {
        for clip in GENTLE_CLIPS.iter().chain(INSISTENT_CLIPS.iter()) {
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
        play_ogg_blocking(GENTLE_CLIPS[0]).expect("live nudge playback failed");
    }
}
