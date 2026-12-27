use std::time::Duration;

use rushknow_core::{
    AppConfig, NudgeEvent, NudgePolicy, NudgeTone, OverlayEdge, OverlayPosition, PauseBudget,
    Preset, Session, SessionEvent, SessionState, VadPort, VadSignal,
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

    assert!(strict.pause_tolerance < normal.pause_tolerance);
    assert!(normal.pause_tolerance < souple.pause_tolerance);

    assert!(strict.fill_rate < normal.fill_rate);
    assert!(normal.fill_rate < souple.fill_rate);

    assert!(strict.max_budget < normal.max_budget);
    assert!(normal.max_budget < souple.max_budget);

    assert!(strict.recovery_floor < normal.recovery_floor);
    assert!(normal.recovery_floor < souple.recovery_floor);

    assert!(strict.nudge_interval < normal.nudge_interval);
    assert!(normal.nudge_interval < souple.nudge_interval);

    assert_eq!(strict.grace_period, strict.max_budget);
    assert_eq!(normal.grace_period, normal.max_budget);
    assert_eq!(souple.grace_period, souple.max_budget);

    assert_eq!(normal.grace_period, secs(12));
    assert_eq!(normal.warmup_threshold, ms(1500));
    assert_eq!(normal.pause_tolerance, ms(800));
    assert_eq!(normal.max_budget, secs(12));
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

    // Drain 2s of grace period so there is headroom to detect any accidental refill.
    session.tick(secs(2), VadSignal::Silence);
    let before = session.remaining_budget();
    assert_eq!(before, secs(10));

    // Speak for 1.0s (below 1.5s warmup threshold), then go silent for 1.3s
    // (0.8s pause tolerance + 0.5s excess drain).
    let speech_events = session.tick(secs(1), VadSignal::Speech);
    assert!(!speech_events.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.remaining_budget(), before);
    assert!(!session.budget().is_in_speech_burst());

    session.tick(ms(1300), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), ms(9500));
    assert_eq!(session.budget().speech_streak(), Duration::ZERO);

    // Another short word (1.4s) still must not refill.
    let speech_events = session.tick(ms(1400), VadSignal::Speech);
    assert!(!speech_events.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.remaining_budget(), ms(9500));
}

#[test]
fn sustained_speech_burst_refills_proportionally_and_caps() {
    let cfg = Preset::Normal.config();
    let mut budget = PauseBudget::new(cfg);

    // Drain 7s from full budget (12s) so remaining = 5s.
    budget.record_silence(secs(7));
    assert_eq!(budget.remaining(), secs(5));

    // Cross the 1.5s warmup with a 4.5s continuous speech burst:
    // excess beyond warmup = 3.0s, gain = 3.0 * (1/3) = 1.0s -> remaining = 6.0s.
    assert!(budget.record_speech(ms(4500)));
    assert!(budget.is_in_speech_burst());
    assert!((budget.remaining().as_secs_f64() - 6.0).abs() < 1e-3);

    // Continued speech fills further and caps at max_budget (12s).
    assert!(budget.record_speech(secs(90)));
    assert_eq!(budget.remaining(), cfg.max_budget);
    assert!((budget.fill_ratio() - 1.0).abs() < 1e-6);
}

#[test]
fn session_emits_speech_burst_started_once_per_burst() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    let e1 = session.tick(ms(1000), VadSignal::Speech);
    assert_eq!(
        e1,
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Speaking,
        }]
    );

    let e2 = session.tick(ms(600), VadSignal::Speech);
    assert_eq!(e2, vec![SessionEvent::SpeechBurstStarted]);

    // Staying in the same burst does not re-emit SpeechBurstStarted.
    let e3 = session.tick(ms(500), VadSignal::Speech);
    assert!(e3.is_empty());

    // After silence exceeding pause_tolerance (800ms) resets the burst, a new burst emits again.
    session.tick(ms(1000), VadSignal::Silence);
    let e4 = session.tick(ms(1500), VadSignal::Speech);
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

    // Learner resumes speaking (even briefly).
    let events = session.tick(ms(200), VadSignal::Speech);
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged {
            from: SessionState::Nudging,
            to: SessionState::Speaking,
        }]
    );
    assert_eq!(session.remaining_budget(), cfg.recovery_floor);
    assert_eq!(session.nudge_count(), 0);

    // Silence exceeding pause_tolerance (800ms) drains 2s of the recovery floor (3s).
    let e = session.tick(ms(2800), VadSignal::Silence);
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
    assert_eq!(session.remaining_budget(), secs(8));

    // Pause preserves budget and ignores ticks.
    assert_eq!(
        session.pause(),
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Paused,
        }]
    );
    assert!(session.tick(secs(30), VadSignal::Silence).is_empty());
    assert_eq!(session.remaining_budget(), secs(8));

    // Resume returns to Listening with preserved budget.
    assert_eq!(
        session.resume(),
        vec![SessionEvent::StateChanged {
            from: SessionState::Paused,
            to: SessionState::Listening,
        }]
    );
    assert_eq!(session.remaining_budget(), secs(8));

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
fn brief_pause_within_tolerance_preserves_speech_streak_and_refills() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Drain 2s so there is headroom to observe refills (12s -> 10s).
    session.tick(secs(2), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), secs(10));

    // Speak 1.0s, then pause 500ms (within 800ms pause_tolerance).
    session.tick(secs(1), VadSignal::Speech);
    assert_eq!(session.state(), SessionState::Speaking);
    let pause_events = session.tick(ms(500), VadSignal::Silence);
    assert!(pause_events.is_empty());
    assert_eq!(session.state(), SessionState::Speaking);
    assert_eq!(session.remaining_budget(), secs(10));
    assert_eq!(session.budget().speech_streak(), secs(1));

    // Resume speaking for 1.0s: total streak = 2.0s (0.5s beyond 1.5s warmup).
    let resume_events = session.tick(secs(1), VadSignal::Speech);
    assert_eq!(resume_events, vec![SessionEvent::SpeechBurstStarted]);
    assert!(session.budget().is_in_speech_burst());
    assert!((session.remaining_budget().as_secs_f64() - (10.0 + 0.5 / 3.0)).abs() < 1e-3);

    // Another short pause (600ms <= 800ms), then 1.5s of speech keeps refilling
    // immediately without re-emitting SpeechBurstStarted.
    let before = session.remaining_budget().as_secs_f64();
    let short_pause_events = session.tick(ms(600), VadSignal::Silence);
    assert!(short_pause_events.is_empty());
    assert_eq!(session.state(), SessionState::Speaking);
    assert!(session.budget().is_in_speech_burst());

    let continued_events = session.tick(ms(1500), VadSignal::Speech);
    assert!(continued_events.is_empty());
    assert!((session.remaining_budget().as_secs_f64() - (before + 0.5)).abs() < 1e-3);
}

#[test]
fn pause_exceeding_tolerance_resets_streak_and_drains_only_excess() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Enter a speech burst by speaking 2.0s (grace_period is 7s, so 0.5s excess fills ~166ms).
    session.tick(secs(2), VadSignal::Speech);
    assert_eq!(session.state(), SessionState::Speaking);
    assert!(session.budget().is_in_speech_burst());
    let before = session.remaining_budget();

    // Silence of 1.2s exceeds the 800ms tolerance by 400ms.
    let events = session.tick(ms(1200), VadSignal::Silence);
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
}
