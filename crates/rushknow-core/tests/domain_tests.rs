use std::time::Duration;

use rushknow_core::config::{
    DEFAULT_TRANSCRIPTION_API_URL, DEFAULT_TRANSCRIPTION_LANGUAGE, DEFAULT_TRANSCRIPTION_MODEL,
};
use rushknow_core::transcript::{
    encode_wav_pcm16, format_elapsed_timestamp, format_segment_line, format_session_footer,
    format_session_header, prompt_tail,
};
use rushknow_core::{
    AppConfig, NudgeEvent, NudgePolicy, NudgeTone, OverlayEdge, OverlayPosition, PauseBudget,
    Preset, SegmenterConfig, Session, SessionEvent, SessionState, SpeechSegmenter,
    TranscriptionConfig, VadPort, VadSignal,
};

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn ms(m: u64) -> Duration {
    Duration::from_millis(m)
}

struct MockVad {
    signal: VadSignal,
}

impl VadPort for MockVad {
    fn poll(&mut self) -> VadSignal {
        self.signal
    }
}

#[test]
fn preset_ordering_and_normal_defaults() {
    let strict = Preset::Strict.config();
    let normal = Preset::Normal.config();
    let souple = Preset::Souple.config();

    assert!(strict.grace_period < normal.grace_period);
    assert!(normal.grace_period < souple.grace_period);

    assert!(strict.warmup_threshold > normal.warmup_threshold);
    assert!(normal.warmup_threshold > souple.warmup_threshold);

    assert!(strict.full_burst_duration > normal.full_burst_duration);
    assert!(normal.full_burst_duration > souple.full_burst_duration);

    assert!(strict.pause_tolerance < normal.pause_tolerance);
    assert!(normal.pause_tolerance < souple.pause_tolerance);

    assert!(strict.streak_decay_rate > normal.streak_decay_rate);
    assert!(normal.streak_decay_rate > souple.streak_decay_rate);

    assert!(strict.max_budget < normal.max_budget);
    assert!(normal.max_budget < souple.max_budget);

    assert!(strict.recovery_floor < normal.recovery_floor);
    assert!(normal.recovery_floor < souple.recovery_floor);

    assert!(strict.nudge_interval < normal.nudge_interval);
    assert!(normal.nudge_interval < souple.nudge_interval);

    assert_eq!(strict.grace_period, strict.max_budget);
    assert_eq!(normal.grace_period, normal.max_budget);
    assert_eq!(souple.grace_period, souple.max_budget);

    assert_eq!(normal.grace_period, secs(20));
    assert_eq!(normal.warmup_threshold, ms(1200));
    assert_eq!(normal.full_burst_duration, secs(4));
    assert!((normal.curve_steepness - 4.0).abs() < f64::EPSILON);
    assert_eq!(normal.pause_tolerance, ms(600));
    assert!((normal.streak_decay_rate - 1.5).abs() < f64::EPSILON);
    assert_eq!(normal.max_budget, secs(20));
    assert_eq!(normal.recovery_floor, secs(3));
    assert_eq!(normal.nudge_interval, secs(12));
}

#[test]
fn start_grants_grace_period() {
    let mut session = Session::new(Preset::Normal);
    assert_eq!(session.state(), SessionState::Idle);
    assert!(!session.is_active());

    let events = session.start();
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged {
            from: SessionState::Idle,
            to: SessionState::Listening,
        }]
    );
    assert_eq!(session.state(), SessionState::Listening);
    assert!(session.is_active());
    assert_eq!(session.remaining_budget(), Preset::Normal.config().grace_period);
    assert!((session.fill_ratio() - 1.0).abs() < 1e-6);

    // Calling start again while active is a no-op.
    assert!(session.start().is_empty());
}

#[test]
fn isolated_words_below_warmup_do_not_refill_budget() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Drain 4s of grace period (20s -> 16s) so there is headroom to detect any accidental refill.
    session.tick(secs(4), VadSignal::Silence);
    let before = session.remaining_budget();
    assert_eq!(before, secs(16));

    // Speak for 500ms (below 1200ms warmup threshold), then go silent for 1.1s
    // (0.6s pause tolerance + 0.5s excess drain).
    let speech_events = session.tick(ms(500), VadSignal::Speech);
    assert!(!speech_events.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.remaining_budget(), before);
    assert!(!session.budget().is_in_speech_burst());

    session.tick(ms(1100), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), ms(15500));
    assert_eq!(session.budget().speech_streak(), Duration::ZERO);

    // Another short word (700ms) still must not refill.
    let speech_events = session.tick(ms(700), VadSignal::Speech);
    assert!(!speech_events.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.remaining_budget(), ms(15500));
}

#[test]
fn exponential_speech_burst_refills_convexly_and_reaches_max_at_full_burst_duration() {
    let cfg = Preset::Normal.config();

    // Single 4s call from depleted budget reaches 100% (max_budget = 20s).
    let mut single = PauseBudget::new(cfg);
    single.record_silence(cfg.max_budget);
    assert!(single.is_depleted());
    assert!(single.record_speech(cfg.full_burst_duration));
    assert!(single.is_in_speech_burst());
    assert_eq!(single.remaining(), cfg.max_budget);
    assert!((single.fill_ratio() - 1.0).abs() < 1e-6);
    assert!((single.burst_momentum() - 1.0).abs() < 1e-6);

    // 40 ticks of 100ms reach the same ceiling (tick-rate independence).
    let mut stepped = PauseBudget::new(cfg);
    stepped.record_silence(cfg.max_budget);
    let mut at_warmup = Duration::ZERO;
    let mut at_early = Duration::ZERO;
    let mut at_three_secs = Duration::ZERO;
    for i in 1..=40 {
        stepped.record_speech(ms(100));
        match i {
            12 => at_warmup = stepped.remaining(),
            22 => at_early = stepped.remaining(),
            30 => at_three_secs = stepped.remaining(),
            _ => {}
        }
    }
    assert!((stepped.remaining().as_secs_f64() - cfg.max_budget.as_secs_f64()).abs() < 1e-3);

    // Convexity: gain in the last 1s (3s..4s) is much greater than gain in 1.2s..2.2s.
    let early_gain = at_early.saturating_sub(at_warmup).as_secs_f64();
    let late_gain = stepped
        .remaining()
        .saturating_sub(at_three_secs)
        .as_secs_f64();
    assert!(late_gain > early_gain * 3.0);
}

#[test]
fn session_emits_speech_burst_started_once_per_burst() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    let e1 = session.tick(ms(600), VadSignal::Speech);
    assert_eq!(
        e1,
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Speaking,
        }]
    );

    let e2 = session.tick(ms(700), VadSignal::Speech);
    assert_eq!(e2, vec![SessionEvent::SpeechBurstStarted]);

    // Staying in the same burst does not re-emit SpeechBurstStarted.
    let e3 = session.tick(ms(500), VadSignal::Speech);
    assert!(e3.is_empty());

    // After silence exceeding pause_tolerance (600ms) resets the burst, a new burst emits again.
    session.tick(ms(800), VadSignal::Silence);
    let e4 = session.tick(ms(1200), VadSignal::Speech);
    assert!(e4.contains(&SessionEvent::SpeechBurstStarted));
}

#[test]
fn silence_drain_triggers_gentle_then_infinite_insistent_nudges() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let cfg = Preset::Normal.config();

    // Exhaust grace period (10s).
    let events = session.tick(cfg.grace_period, VadSignal::Silence);
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Listening,
                to: SessionState::Nudging,
            },
            SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::Gentle,
                count: 1,
            }),
        ]
    );
    assert_eq!(session.state(), SessionState::Nudging);
    assert_eq!(session.remaining_budget(), Duration::ZERO);
    assert_eq!(session.nudge_count(), 1);

    // Silence shorter than nudge_interval does not emit another nudge.
    assert!(session.tick(secs(11), VadSignal::Silence).is_empty());

    // Crossing nudge_interval emits insistent nudge #2.
    assert_eq!(
        session.tick(secs(1), VadSignal::Silence),
        vec![SessionEvent::Nudge(NudgeEvent {
            tone: NudgeTone::Insistent,
            count: 2,
        })]
    );

    // Subsequent intervals keep repeating indefinitely as Insistent.
    for expected in 3..=6 {
        assert_eq!(
            session.tick(cfg.nudge_interval, VadSignal::Silence),
            vec![SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::Insistent,
                count: expected,
            })]
        );
    }
    assert_eq!(session.nudge_count(), 6);
}

#[test]
fn recovery_floor_restored_when_speech_resumes_after_nudge() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let cfg = Preset::Normal.config();

    // Trigger nudge.
    session.tick(cfg.grace_period, VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Nudging);
    assert_eq!(session.remaining_budget(), Duration::ZERO);

    // Brief utterance (300ms < 1200ms warmup) silences the nudge temporarily
    // but must NOT grant recovery_floor.
    let events = session.tick(ms(300), VadSignal::Speech);
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged {
            from: SessionState::Nudging,
            to: SessionState::Speaking,
        }]
    );
    assert_eq!(session.remaining_budget(), Duration::ZERO);
    assert_eq!(session.nudge_count(), 0);

    // Going silent for 200ms decays the 300ms streak to 0 (200ms * 1.5 = 300ms)
    // and immediately returns to Nudging.
    let relapsed = session.tick(ms(200), VadSignal::Silence);
    assert_eq!(
        relapsed,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Speaking,
                to: SessionState::Listening,
            },
            SessionEvent::StateChanged {
                from: SessionState::Listening,
                to: SessionState::Nudging,
            },
            SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::Gentle,
                count: 1,
            }),
        ]
    );
    assert_eq!(session.remaining_budget(), Duration::ZERO);

    // Crossing warmup_threshold (1200ms) restores recovery_floor (3s).
    let burst_events = session.tick(ms(1200), VadSignal::Speech);
    assert!(burst_events.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.remaining_budget(), cfg.recovery_floor);

    // Silence exceeding pause_tolerance (600ms) drains 2s of the recovery floor (3s).
    let e = session.tick(ms(2600), VadSignal::Silence);
    assert_eq!(
        e,
        vec![SessionEvent::StateChanged {
            from: SessionState::Speaking,
            to: SessionState::Listening,
        }]
    );
    assert_eq!(session.remaining_budget(), secs(1));

    let e = session.tick(secs(1), VadSignal::Silence);
    assert_eq!(
        e,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Listening,
                to: SessionState::Nudging,
            },
            SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::Gentle,
                count: 1,
            }),
        ]
    );
}

#[test]
fn pause_resume_and_stop_lifecycle() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    session.tick(secs(4), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), secs(16));

    // Pause preserves budget and ignores ticks.
    assert_eq!(
        session.pause(),
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Paused,
        }]
    );
    assert!(session.tick(secs(30), VadSignal::Silence).is_empty());
    assert_eq!(session.remaining_budget(), secs(16));

    // Resume returns to Listening with preserved budget.
    assert_eq!(
        session.resume(),
        vec![SessionEvent::StateChanged {
            from: SessionState::Paused,
            to: SessionState::Listening,
        }]
    );
    assert_eq!(session.remaining_budget(), secs(16));

    // Stop resets to Idle and restores grace period.
    assert_eq!(
        session.stop(),
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Idle,
        }]
    );
    assert_eq!(session.state(), SessionState::Idle);
    assert_eq!(session.remaining_budget(), Preset::Normal.config().grace_period);
    assert!(session.stop().is_empty());
    assert!(session.resume().is_empty());
    assert!(session.pause().is_empty());
}

#[test]
fn pause_during_nudging_stops_nudge_repetition() {
    let mut session = Session::new(Preset::Strict);
    session.start();
    session.tick(Preset::Strict.config().grace_period, VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Nudging);

    let ev = session.pause();
    assert_eq!(
        ev,
        vec![SessionEvent::StateChanged {
            from: SessionState::Nudging,
            to: SessionState::Paused,
        }]
    );
    assert_eq!(session.nudge_count(), 0);
    assert!(session.tick(secs(60), VadSignal::Silence).is_empty());
}

#[test]
fn muted_vad_freezes_session_during_playback() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    session.tick(secs(5), VadSignal::Silence);
    let remaining_before = session.remaining_budget();

    // While muted (nudge playback or manual mute), budget does not drain or refill.
    assert!(session.tick(secs(10), VadSignal::Muted).is_empty());
    assert_eq!(session.remaining_budget(), remaining_before);
    assert_eq!(session.state(), SessionState::Listening);

    // Exhaust budget to enter Nudging, then verify muted ticks do not emit extra nudges.
    session.tick(remaining_before, VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Nudging);
    assert_eq!(session.nudge_count(), 1);
    assert!(session.tick(secs(30), VadSignal::Muted).is_empty());
    assert_eq!(session.nudge_count(), 1);
}

#[test]
fn set_preset_updates_limits_and_clamps_budget() {
    let mut session = Session::new(Preset::Souple);
    session.start();
    // Fill to Souple max (35s).
    session.tick(secs(100), VadSignal::Speech);
    assert_eq!(session.remaining_budget(), Preset::Souple.config().max_budget);

    // Switching to Strict clamps remaining budget to Strict max (18s).
    session.set_preset(Preset::Strict);
    assert_eq!(session.preset(), Preset::Strict);
    assert_eq!(session.remaining_budget(), Preset::Strict.config().max_budget);
}

#[test]
fn nudge_policy_handles_zero_interval_safely() {
    let mut policy = NudgePolicy::new(Duration::ZERO);
    let first = policy.trigger();
    assert_eq!(first.tone, NudgeTone::Gentle);
    assert_eq!(first.count, 1);
    assert!(policy.tick(secs(10)).is_none());
}

#[test]
fn vad_port_trait_works_with_mock() {
    let mut vad = MockVad {
        signal: VadSignal::Speech,
    };
    let mut session = Session::new(Preset::Normal);
    session.start();
    let events = session.tick(ms(200), vad.poll());
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Speaking,
        }]
    );
}

#[test]
fn brief_pause_within_tolerance_decays_streak_and_blocks_filler_chaining() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Drain 10s so there is headroom to observe refills (20s -> 10s).
    session.tick(secs(10), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), secs(10));

    // Filler-word chaining (400ms speech + 400ms silence repeated) never reaches warmup
    // because silence decays the streak by 1.5x (400ms * 1.5 = 600ms > 400ms).
    for _ in 0..8 {
        let s = session.tick(ms(400), VadSignal::Speech);
        assert!(!s.contains(&SessionEvent::SpeechBurstStarted));
        session.tick(ms(400), VadSignal::Silence);
        assert_eq!(session.budget().speech_streak(), Duration::ZERO);
    }
    assert_eq!(session.remaining_budget(), secs(10));

    // A sustained explanation with a brief breath (200ms <= 600ms pause_tolerance)
    // keeps the streak alive (decayed by 300ms) without draining budget.
    session.tick(secs(2), VadSignal::Speech);
    assert!(session.budget().is_in_speech_burst());
    let before_breath = session.remaining_budget();
    let pause_events = session.tick(ms(200), VadSignal::Silence);
    assert!(pause_events.is_empty());
    assert_eq!(session.state(), SessionState::Speaking);
    assert_eq!(session.remaining_budget(), before_breath);
    assert_eq!(session.budget().speech_streak(), ms(1700));
}

#[test]
fn pause_exceeding_tolerance_resets_streak_and_drains_only_excess() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Drain 5s so there is headroom, then speak 2s to enter a burst.
    session.tick(secs(5), VadSignal::Silence);
    session.tick(secs(2), VadSignal::Speech);
    assert_eq!(session.state(), SessionState::Speaking);
    assert!(session.budget().is_in_speech_burst());
    let before = session.remaining_budget();

    // Silence of 1.0s exceeds the 600ms tolerance by 400ms.
    let events = session.tick(ms(1000), VadSignal::Silence);
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged {
            from: SessionState::Speaking,
            to: SessionState::Listening,
        }]
    );
    assert_eq!(session.budget().speech_streak(), Duration::ZERO);
    assert!(!session.budget().is_in_speech_burst());
    assert_eq!(session.remaining_budget(), before.saturating_sub(ms(400)));
}

#[test]
fn app_config_defaults_and_clamping() {
    let cfg = AppConfig::default();
    assert_eq!(cfg.preset, Preset::Normal);
    assert_eq!(cfg.overlay_position.edge, OverlayEdge::Left);
    assert!((cfg.overlay_position.offset - 0.5).abs() < f64::EPSILON);
    assert_eq!(cfg.preferred_mic, None);

    let low = OverlayPosition {
        edge: OverlayEdge::Top,
        offset: -0.2,
    };
    let high = OverlayPosition {
        edge: OverlayEdge::Bottom,
        offset: 1.8,
    };
    assert_eq!(low.clamped_offset(), 0.0);
    assert_eq!(high.clamped_offset(), 1.0);
    assert!(cfg.transcription.is_ready());
}

#[test]
fn transcription_config_helpers_and_normalization() {
    let default_cfg = TranscriptionConfig::default();
    assert_eq!(default_cfg.api_base_url, DEFAULT_TRANSCRIPTION_API_URL);
    assert_eq!(default_cfg.model, DEFAULT_TRANSCRIPTION_MODEL);
    assert_eq!(default_cfg.language, DEFAULT_TRANSCRIPTION_LANGUAGE);
    assert_eq!(default_cfg.normalized_language(), Some("fr"));

    let mut cfg = TranscriptionConfig {
        api_base_url: " http://127.0.0.1:8090/v1/// ".to_string(),
        language: " AUTO ".to_string(),
        keyterms: " Rushknow, PipeWire;\nWhisper \n\n  ".to_string(),
        api_key: Some("   ".to_string()),
        output_dir: Some("  ~/notes/rushknow  ".to_string()),
        ..TranscriptionConfig::default()
    };

    assert_eq!(cfg.normalized_base_url(), "http://127.0.0.1:8090/v1");
    assert_eq!(
        cfg.transcriptions_endpoint(),
        "http://127.0.0.1:8090/v1/audio/transcriptions"
    );
    assert_eq!(cfg.models_endpoint(), "http://127.0.0.1:8090/v1/models");
    assert!(cfg.is_local_endpoint());
    assert_eq!(cfg.normalized_language(), None);
    cfg.language = "   ".to_string();
    assert_eq!(cfg.normalized_language(), None);
    cfg.language = " en ".to_string();
    assert_eq!(cfg.normalized_language(), Some("en"));
    assert_eq!(cfg.keyterms_list(), vec!["Rushknow", "PipeWire", "Whisper"]);
    assert_eq!(
        cfg.keyterms_joined().as_deref(),
        Some("Rushknow, PipeWire, Whisper")
    );
    assert_eq!(cfg.normalized_api_key(), None);
    assert_eq!(cfg.normalized_output_dir(), Some("~/notes/rushknow"));
    assert!(cfg.is_ready());

    cfg.api_base_url = "https://localhost:8443/v1".to_string();
    assert!(cfg.is_local_endpoint());
    cfg.api_base_url = "http://[::1]:8090/v1".to_string();
    assert!(cfg.is_local_endpoint());
    cfg.api_base_url = "https://api.openai.com/v1".to_string();
    assert!(!cfg.is_local_endpoint());

    cfg.enabled = false;
    assert!(!cfg.is_ready());
}

#[test]
fn speech_segmenter_prepends_preroll_and_flushes_on_end_silence() {
    let mut seg = SpeechSegmenter::new(SegmenterConfig {
        sample_rate: 1_000,
        pre_roll_ms: 200,
        end_silence_ms: 300,
        min_speech_ms: 150,
        max_segment_ms: 2_000,
    });

    // Push 300ms of silence; only the last 200ms should stay in pre-roll.
    assert!(seg.push(&vec![0.1; 100], VadSignal::Silence, 100).is_none());
    assert!(seg.push(&vec![0.2; 100], VadSignal::Silence, 200).is_none());
    assert!(seg.push(&vec![0.3; 100], VadSignal::Silence, 300).is_none());

    // Start speech at elapsed=400ms; pre-roll (200ms) shifts start offset back to 200ms.
    assert!(seg.push(&vec![0.5; 100], VadSignal::Speech, 400).is_none());
    assert!(seg.push(&vec![0.6; 100], VadSignal::Speech, 500).is_none());

    // Trailing silence below threshold keeps segment open.
    assert!(seg.push(&vec![0.0; 200], VadSignal::Silence, 700).is_none());

    // Crossing end_silence_ms emits the full segment including pre-roll and silence tail.
    let completed = seg
        .push(&vec![0.0; 100], VadSignal::Silence, 800)
        .expect("segment should finish on end silence");
    assert_eq!(completed.offset_ms, 200);
    assert_eq!(completed.samples.len(), 700);
    assert_eq!(completed.duration_ms, 700);
    assert!((completed.samples[0] - 0.2).abs() < 1e-6);
    assert!((completed.samples[100] - 0.3).abs() < 1e-6);
}

#[test]
fn speech_segmenter_drops_short_noise_and_splits_long_speech() {
    let mut seg = SpeechSegmenter::new(SegmenterConfig {
        sample_rate: 1_000,
        pre_roll_ms: 0,
        end_silence_ms: 100,
        min_speech_ms: 200,
        max_segment_ms: 500,
    });

    // Short burst (100ms < 200ms) is discarded.
    assert!(seg.push(&vec![0.5; 100], VadSignal::Speech, 100).is_none());
    assert!(seg.push(&vec![0.0; 100], VadSignal::Silence, 200).is_none());

    // Long continuous speech splits cleanly at max_segment_ms (500ms).
    assert!(seg.push(&vec![0.5; 300], VadSignal::Speech, 500).is_none());
    let first = seg
        .push(&vec![0.5; 250], VadSignal::Speech, 750)
        .expect("segment should split at max length");
    assert_eq!(first.samples.len(), 550);
    assert_eq!(first.offset_ms, 500);

    // Next chunk starts a new segment and can be flushed explicitly on pause/stop.
    assert!(seg.push(&vec![0.4; 250], VadSignal::Speech, 1_000).is_none());
    let flushed = seg.flush().expect("explicit flush should emit segment");
    assert_eq!(flushed.samples.len(), 250);
    assert_eq!(flushed.offset_ms, 1_000);
}

#[test]
fn speech_segmenter_muted_flushes_without_appending_muted_samples() {
    let mut seg = SpeechSegmenter::new(SegmenterConfig {
        sample_rate: 1_000,
        pre_roll_ms: 100,
        end_silence_ms: 300,
        min_speech_ms: 150,
        max_segment_ms: 2_000,
    });

    assert!(seg.push(&vec![0.5; 200], VadSignal::Speech, 200).is_none());
    let completed = seg
        .push(&vec![0.99; 300], VadSignal::Muted, 500)
        .expect("muted should emit pending valid segment");
    assert_eq!(completed.samples.len(), 200);
    assert!(completed.samples.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    assert!(seg.push(&vec![0.99; 200], VadSignal::Muted, 700).is_none());
}

#[test]
fn markdown_formatting_and_utf8_prompt_tail() {
    assert_eq!(format_elapsed_timestamp(65_400), "01:05");
    assert_eq!(format_elapsed_timestamp(3_661_000), "01:01:01");

    let header = format_session_header("2026-12-27 13:00", "Normal", "whisper", Some("fr"));
    assert!(header.contains("# Session Rushknow (2026-12-27 13:00)"));
    assert!(header.contains("* Preset : Normal"));
    assert!(!header.contains("* Profil :"));
    assert!(header.contains("* Langue : fr"));

    assert_eq!(format_segment_line(5_000, "   "), None);
    assert_eq!(
        format_segment_line(5_000, " Bonjour le monde. ").as_deref(),
        Some("[00:05] Bonjour le monde.\n\n")
    );

    let footer = format_session_footer(125_000, 4, 2);
    assert!(footer.contains("* Durée : 02:05"));
    assert!(footer.contains("* Segments : 4"));
    assert!(footer.contains("* Relances : 2"));

    let french = "Première révision sur l'électricité, les condensateurs et les équations différentielles.";
    let tail = prompt_tail(french, 35).expect("tail should exist");
    assert!(tail.len() <= french.len());
    assert!(tail.ends_with("différentielles."));
    assert!(!tail.starts_with(' '));
}

#[test]
fn encodes_valid_mono_pcm16_wav() {
    let samples = [-2.0f32, -1.0, 0.0, 0.5, 1.0, 2.0];
    let wav = encode_wav_pcm16(&samples, 16_000);

    assert_eq!(wav.len(), 44 + samples.len() * 2);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]),
        36 + (samples.len() as u32) * 2
    );
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 1);
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
    assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), 16_000);
    assert_eq!(u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]), 32_000);
    assert_eq!(u16::from_le_bytes([wav[32], wav[33]]), 2);
    assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) as usize,
        samples.len() * 2
    );

    let first = i16::from_le_bytes([wav[44], wav[45]]);
    let mid = i16::from_le_bytes([wav[48], wav[49]]);
    let half = i16::from_le_bytes([wav[50], wav[51]]);
    let last = i16::from_le_bytes([wav[54], wav[55]]);
    assert_eq!(first, -i16::MAX);
    assert_eq!(mid, 0);
    assert_eq!(half, (0.5 * i16::MAX as f32).round() as i16);
    assert_eq!(last, i16::MAX);

    let empty = encode_wav_pcm16(&[], 16_000);
    assert_eq!(empty.len(), 44);
    assert_eq!(u32::from_le_bytes([empty[4], empty[5], empty[6], empty[7]]), 36);
    assert_eq!(u32::from_le_bytes([empty[40], empty[41], empty[42], empty[43]]), 0);
}
