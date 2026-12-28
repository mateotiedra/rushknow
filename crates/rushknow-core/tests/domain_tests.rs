use std::time::Duration;

use rushknow_core::config::{
    DEFAULT_TRANSCRIPTION_API_URL, DEFAULT_TRANSCRIPTION_LANGUAGE, DEFAULT_TRANSCRIPTION_MODEL,
};
use rushknow_core::transcript::{
    encode_wav_pcm16, format_elapsed_timestamp, format_segment_line, format_session_footer,
    format_session_header, prompt_tail,
};
use rushknow_core::{
    AppConfig, NudgeEvent, NudgePolicy, NudgeTickOutcome, NudgeTone, OverlayEdge, OverlayPosition,
    PauseBudget, Preset, SegmenterConfig, Session, SessionEvent, SessionState, SpeechSegmenter,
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

    assert!(strict.max_thinking_reserve < normal.max_thinking_reserve);
    assert!(normal.max_thinking_reserve < souple.max_thinking_reserve);

    assert!(strict.reserve_earn_rate < normal.reserve_earn_rate);
    assert!(normal.reserve_earn_rate < souple.reserve_earn_rate);

    assert!(strict.pre_alert_lead < normal.pre_alert_lead);
    assert!(normal.pre_alert_lead < souple.pre_alert_lead);

    assert!(strict.default_thinking_window < normal.default_thinking_window);
    assert!(normal.default_thinking_window < souple.default_thinking_window);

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
    assert_eq!(normal.max_thinking_reserve, secs(25));
    assert!((normal.reserve_earn_rate - 1.0).abs() < f64::EPSILON);
    assert_eq!(normal.pre_alert_lead, secs(4));
    assert_eq!(normal.default_thinking_window, secs(60));
    assert_eq!(normal.max_nudges_before_auto_pause, 4);
    assert!((normal.nudge_jitter_ratio - 0.20).abs() < f64::EPSILON);
}

#[test]
fn start_grants_grace_period() {
    let mut session = Session::new(Preset::Normal);
    assert_eq!(session.state(), SessionState::Idle);
    assert!(!session.is_active());

    let events = session.start();
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Idle,
                to: SessionState::Listening,
            },
            SessionEvent::FocusBlockStarted { block_number: 1 },
        ]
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
fn silence_drain_triggers_checkin_then_backoff_insistent_then_auto_pause() {
    let mut session = Session::new_with_seed(Preset::Normal, 42);
    session.start();
    let cfg = Preset::Normal.config();

    // Exhaust grace period in one tick: no PreAlert, direct CheckIn nudge #1.
    let events = session.tick(cfg.grace_period, VadSignal::Silence);
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Listening,
                to: SessionState::Nudging,
            },
            SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::CheckIn,
                count: 1,
            }),
        ]
    );
    assert_eq!(session.state(), SessionState::Nudging);
    assert_eq!(session.remaining_budget(), Duration::ZERO);
    assert_eq!(session.nudge_count(), 1);

    let first_interval = session.next_nudge_interval();
    let base = cfg.nudge_interval.as_secs_f64();
    assert!(
        first_interval.as_secs_f64() >= base * 0.8 && first_interval.as_secs_f64() <= base * 1.2,
        "jittered first interval out of bounds: {first_interval:?}"
    );

    // Waiting slightly less than the scheduled interval emits nothing.
    assert!(session
        .tick(first_interval.saturating_sub(ms(100)), VadSignal::Silence)
        .is_empty());

    // Crossing the interval emits insistent nudge #2.
    assert_eq!(
        session.tick(ms(100), VadSignal::Silence),
        vec![SessionEvent::Nudge(NudgeEvent {
            tone: NudgeTone::Insistent,
            count: 2,
        })]
    );

    // Wait through remaining insistent nudges up to max_nudges_before_auto_pause.
    for expected in 3..=cfg.max_nudges_before_auto_pause {
        let interval = session.next_nudge_interval();
        assert_eq!(
            session.tick(interval, VadSignal::Silence),
            vec![SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::Insistent,
                count: expected,
            })]
        );
    }

    // One more interval after the final nudge emits AutoPaused and transitions to Paused.
    let final_interval = session.next_nudge_interval();
    assert_eq!(
        session.tick(final_interval, VadSignal::Silence),
        vec![
            SessionEvent::AutoPaused,
            SessionEvent::StateChanged {
                from: SessionState::Nudging,
                to: SessionState::Paused,
            },
        ]
    );
    assert_eq!(session.state(), SessionState::Paused);
    assert_eq!(session.nudge_count(), 0);
}

#[test]
fn recovery_floor_restored_when_speech_resumes_after_nudge() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let cfg = Preset::Normal.config();

    // Trigger check-in nudge.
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
                tone: NudgeTone::CheckIn,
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
    // Since 1s <= pre_alert_lead (4s), PreAlert is emitted here.
    let e = session.tick(ms(2600), VadSignal::Silence);
    assert_eq!(
        e,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Speaking,
                to: SessionState::Listening,
            },
            SessionEvent::PreAlert,
        ]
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
                tone: NudgeTone::CheckIn,
                count: 1,
            }),
        ]
    );
}

#[test]
fn pause_resume_and_stop_lifecycle() {
    use rushknow_core::BreakKind;

    let mut session = Session::new(Preset::Normal);
    session.start();
    session.tick(secs(4), VadSignal::Silence);
    assert_eq!(session.remaining_budget(), secs(16));

    // Unified pause with Focus Blocks enabled enters a timed Rest Break and preserves budget.
    assert_eq!(
        session.pause(),
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Listening,
                to: SessionState::OnBreak,
            },
            SessionEvent::BreakStarted {
                kind: BreakKind::Short,
                duration: secs(5 * 60),
            },
        ]
    );
    assert!(session.tick(secs(30), VadSignal::Silence).is_empty());
    assert_eq!(session.remaining_budget(), secs(16));

    // Resume before short_break_floor returns to Listening with preserved budget and no marker.
    assert_eq!(
        session.resume(),
        vec![SessionEvent::StateChanged {
            from: SessionState::OnBreak,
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
    use rushknow_core::BreakKind;

    let mut session = Session::new(Preset::Strict);
    session.start();
    session.tick(Preset::Strict.config().grace_period, VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Nudging);

    let ev = session.pause();
    assert_eq!(
        ev,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Nudging,
                to: SessionState::OnBreak,
            },
            SessionEvent::BreakStarted {
                kind: BreakKind::Short,
                duration: secs(5 * 60),
            },
        ]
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
    let souple = Preset::Souple.config();
    // Fill to Souple max effective ceiling (base 25s + reserve 35s = 60s).
    session.tick(secs(100), VadSignal::Speech);
    assert_eq!(session.thinking_reserve(), souple.max_thinking_reserve);
    assert_eq!(
        session.remaining_budget(),
        souple.max_budget + souple.max_thinking_reserve
    );

    // Switching to Strict clamps reserve to Strict max (15s) and remaining to Strict ceiling (30s).
    let strict = Preset::Strict.config();
    session.set_preset(Preset::Strict);
    assert_eq!(session.preset(), Preset::Strict);
    assert_eq!(session.thinking_reserve(), strict.max_thinking_reserve);
    assert_eq!(
        session.remaining_budget(),
        strict.max_budget + strict.max_thinking_reserve
    );
}

#[test]
fn nudge_policy_handles_zero_interval_safely() {
    let mut policy = NudgePolicy::new(Duration::ZERO);
    let first = policy.trigger();
    assert_eq!(first.tone, NudgeTone::CheckIn);
    assert_eq!(first.count, 1);
    assert_eq!(policy.tick(secs(10)), NudgeTickOutcome::None);
}

#[test]
fn thinking_reserve_accumulates_spends_first_and_resets_on_nudge() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let cfg = Preset::Normal.config();

    // Speak for 14s (10s past full_burst_duration of 4s) -> earns 10s of thinking reserve.
    session.tick(secs(14), VadSignal::Speech);
    assert_eq!(session.thinking_reserve(), secs(10));
    assert_eq!(session.remaining_budget(), cfg.max_budget + secs(10));
    assert!((session.fill_ratio() - 1.0).abs() < 1e-6);
    assert!((session.reserve_ratio() - 10.0 / 25.0).abs() < 1e-6);

    // Speak for a long time -> reserve caps at max_thinking_reserve (25s).
    session.tick(secs(60), VadSignal::Speech);
    assert_eq!(session.thinking_reserve(), cfg.max_thinking_reserve);
    assert_eq!(
        session.remaining_budget(),
        cfg.max_budget + cfg.max_thinking_reserve
    );

    // Silence exceeding pause_tolerance spends reserve first.
    session.tick(cfg.pause_tolerance + secs(10), VadSignal::Silence);
    assert_eq!(session.thinking_reserve(), secs(15));
    assert_eq!(session.remaining_budget(), cfg.max_budget + secs(15));

    // Exhausting everything triggers a nudge and clears reserve.
    session.tick(secs(100), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Nudging);
    assert_eq!(session.thinking_reserve(), Duration::ZERO);
    assert_eq!(session.remaining_budget(), Duration::ZERO);
}

#[test]
fn pre_alert_fires_once_and_resets_after_refill() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let cfg = Preset::Normal.config();

    // Drain down to just above pre_alert_lead (4s).
    session.tick(cfg.grace_period - cfg.pre_alert_lead - secs(1), VadSignal::Silence);
    assert!(!session.is_pre_alert());

    // Entering pre-alert window emits PreAlert once.
    let e1 = session.tick(secs(1), VadSignal::Silence);
    assert_eq!(e1, vec![SessionEvent::PreAlert]);
    assert!(session.is_pre_alert());

    // Continuing inside pre-alert window does not re-emit PreAlert.
    assert!(session.tick(secs(1), VadSignal::Silence).is_empty());

    // Sustained speech refilling above pre_alert_lead resets the flag.
    session.tick(cfg.full_burst_duration, VadSignal::Speech);
    assert!(!session.is_pre_alert());
    assert!(session.remaining_budget() > cfg.pre_alert_lead);

    // Draining back into pre-alert window emits PreAlert again.
    session.tick(
        session.remaining_budget() - cfg.pre_alert_lead + cfg.pause_tolerance,
        VadSignal::Silence,
    );
    assert!(session.is_pre_alert());
}

#[test]
fn nudge_policy_jitter_is_deterministic_and_bounded() {
    let cfg = Preset::Normal.config();
    let mut a = NudgePolicy::from_config(cfg, 12345);
    let mut b = NudgePolicy::from_config(cfg, 12345);
    let mut c = NudgePolicy::from_config(cfg, 99999);

    a.trigger();
    b.trigger();
    c.trigger();

    assert_eq!(a.next_interval(), b.next_interval());
    assert_ne!(a.next_interval(), c.next_interval());

    let min_first = cfg.nudge_interval.as_secs_f64() * (1.0 - cfg.nudge_jitter_ratio);
    let max_first = cfg.nudge_interval.as_secs_f64() * (1.0 + cfg.nudge_jitter_ratio);
    assert!(a.next_interval().as_secs_f64() >= min_first);
    assert!(a.next_interval().as_secs_f64() <= max_first);
}

#[test]
fn thinking_window_countdown_speech_exit_and_expiry_checkin() {
    let mut session = Session::new(Preset::Normal);
    session.start();
    let before = session.remaining_budget();

    // Start explicit 30s thinking window.
    let start_ev = session.start_thinking(Some(secs(30)));
    assert_eq!(
        start_ev,
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Thinking,
        }]
    );
    assert_eq!(session.thinking_remaining(), secs(30));
    assert!((session.thinking_progress() - 1.0).abs() < 1e-6);

    // Silence counts down thinking window without draining PauseBudget.
    assert!(session.tick(secs(10), VadSignal::Silence).is_empty());
    assert_eq!(session.thinking_remaining(), secs(20));
    assert_eq!(session.remaining_budget(), before);

    // Brief noise below warmup threshold does not exit Thinking.
    assert!(session.tick(ms(400), VadSignal::Speech).is_empty());
    assert_eq!(session.state(), SessionState::Thinking);

    // Crossing warmup threshold exits Thinking smoothly into Speaking.
    let exit_ev = session.tick(ms(900), VadSignal::Speech);
    assert_eq!(
        exit_ev,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Thinking,
                to: SessionState::Speaking,
            },
            SessionEvent::SpeechBurstStarted,
        ]
    );
    assert_eq!(session.state(), SessionState::Speaking);
    assert_eq!(session.thinking_remaining(), Duration::ZERO);

    // Re-enter default thinking window and let it expire -> ThinkingWindowEnded nudge.
    session.start_thinking(None);
    assert_eq!(
        session.thinking_remaining(),
        Preset::Normal.config().default_thinking_window
    );
    let expiry_ev = session.tick(
        Preset::Normal.config().default_thinking_window,
        VadSignal::Silence,
    );
    assert_eq!(
        expiry_ev,
        vec![
            SessionEvent::StateChanged {
                from: SessionState::Thinking,
                to: SessionState::Nudging,
            },
            SessionEvent::Nudge(NudgeEvent {
                tone: NudgeTone::ThinkingWindowEnded,
                count: 1,
            }),
        ]
    );
    assert_eq!(session.remaining_budget(), Duration::ZERO);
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

#[test]
fn focus_config_defaults_and_break_duration_rules() {
    use rushknow_core::{AppConfig, BreakKind, DriftSensitivity, FocusConfig, FocusMode};

    let cfg = FocusConfig::default();
    assert!(cfg.enabled);
    assert_eq!(cfg.mode, FocusMode::Adaptive);
    assert_eq!(cfg.min_block_mins, 20);
    assert_eq!(cfg.target_block_mins, 30);
    assert_eq!(cfg.max_block_mins, 50);
    assert!((cfg.short_break_ratio - 0.20).abs() < f64::EPSILON);
    assert_eq!(cfg.short_break_min_mins, 5);
    assert_eq!(cfg.short_break_max_mins, 10);
    assert_eq!(cfg.fixed_short_break_mins, 5);
    assert_eq!(cfg.long_break_mins, 15);
    assert_eq!(cfg.blocks_before_long_break, 3);
    assert_eq!(cfg.snooze_mins, 5);
    assert_eq!(cfg.post_break_idle_mins, 5);
    assert_eq!(cfg.drift_sensitivity, DriftSensitivity::Normal);
    assert_eq!(AppConfig::default().focus, cfg);

    // Adaptive short break is 20% of elapsed work, clamped to 5..=10 min.
    assert_eq!(cfg.compute_short_break_duration(secs(10 * 60)), secs(5 * 60));
    assert_eq!(cfg.compute_short_break_duration(secs(30 * 60)), secs(6 * 60));
    assert_eq!(cfg.compute_short_break_duration(secs(60 * 60)), secs(10 * 60));

    // Fixed mode ignores elapsed work duration.
    let fixed = FocusConfig {
        mode: FocusMode::Fixed,
        fixed_short_break_mins: 7,
        ..cfg.clone()
    };
    assert_eq!(fixed.compute_short_break_duration(secs(40 * 60)), secs(7 * 60));
    assert_eq!(fixed.short_break_floor(), secs(7 * 60));

    // Every N completed blocks schedules a long break.
    assert_eq!(
        cfg.next_break_duration(1, secs(30 * 60)),
        (BreakKind::Short, secs(6 * 60))
    );
    assert_eq!(
        cfg.next_break_duration(2, secs(30 * 60)),
        (BreakKind::Short, secs(6 * 60))
    );
    assert_eq!(
        cfg.next_break_duration(3, secs(30 * 60)),
        (BreakKind::Long, secs(15 * 60))
    );
}

#[test]
fn focus_block_advances_during_active_states_freezes_on_pause_and_resets_after_long_pause() {
    let mut session = Session::new(Preset::Normal);
    assert_eq!(session.focus_block_number(), 0);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);

    let start_events = session.start();
    assert!(start_events.contains(&SessionEvent::FocusBlockStarted { block_number: 1 }));
    assert_eq!(session.focus_block_number(), 1);

    // Listening advances the block clock.
    session.tick(secs(10), VadSignal::Silence);
    assert_eq!(session.focus_block_elapsed(), secs(10));

    // Speaking advances the block clock.
    session.tick(secs(15), VadSignal::Speech);
    assert_eq!(session.state(), SessionState::Speaking);
    assert_eq!(session.focus_block_elapsed(), secs(25));

    // Thinking window advances the block clock.
    session.start_thinking(Some(secs(30)));
    assert_eq!(session.state(), SessionState::Thinking);
    session.tick(secs(20), VadSignal::Silence);
    assert_eq!(session.focus_block_elapsed(), secs(45));

    // Unified pause enters OnBreak and freezes the block clock.
    session.pause();
    assert_eq!(session.state(), SessionState::OnBreak);
    session.tick(secs(60), VadSignal::Silence);
    assert_eq!(session.focus_block_elapsed(), secs(45));

    // Resuming after a short interruption (< 5 min default floor) preserves block progress.
    let short_res = session.resume();
    assert!(short_res.iter().all(|e| !matches!(e, SessionEvent::BreakConfirmed { .. } | SessionEvent::BreakEnded)));
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(session.focus_block_elapsed(), secs(45));
    assert_eq!(session.focus_block_number(), 1);

    // Letting a pause reach the full short break floor (5 min) confirms it and resets the block.
    session.pause();
    let end_ev = session.tick(secs(5 * 60), VadSignal::Silence);
    assert!(end_ev.iter().any(|e| matches!(e, SessionEvent::BreakConfirmed { .. })));
    assert!(end_ev.contains(&SessionEvent::BreakEnded));
    assert_eq!(session.state(), SessionState::AwaitingResume);
    session.resume();
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    // Block 1 was only 45s (< min_block 20m), so block number stays 1 and cycle stays 0.
    assert_eq!(session.focus_block_number(), 1);
    assert_eq!(session.completed_blocks_in_cycle(), 0);
    assert_eq!(
        session.remaining_budget(),
        session.preset_config().grace_period
    );
}

#[test]
fn manual_break_scales_duration_ignores_vad_and_schedules_long_break_every_n_blocks() {
    use rushknow_core::BreakKind;

    let mut session = Session::new(Preset::Normal);
    // Starting a break while idle is a no-op.
    assert!(session.start_break().is_empty());
    assert_eq!(session.state(), SessionState::Idle);

    session.start();
    // Advance 30 minutes of active work in block 1 -> 20% = 6 min short break.
    session.tick(secs(30 * 60), VadSignal::Speech);
    let ev = session.start_break();
    assert!(ev.contains(&SessionEvent::StateChanged {
        from: SessionState::Speaking,
        to: SessionState::OnBreak,
    }));
    assert!(ev.contains(&SessionEvent::BreakStarted {
        kind: BreakKind::Short,
        duration: secs(6 * 60),
    }));
    assert_eq!(session.state(), SessionState::OnBreak);
    assert_eq!(session.break_kind(), Some(BreakKind::Short));
    assert_eq!(session.break_remaining(), secs(6 * 60));
    // Cycle count only increments once the break is confirmed.
    assert_eq!(session.completed_blocks_in_cycle(), 0);
    assert!(!session.is_active());

    // During OnBreak, speech and silence VAD input and nudges are completely ignored.
    let budget_before = session.remaining_budget();
    let nudges_before = session.nudge_count();
    let speech_ev = session.tick(secs(60), VadSignal::Speech);
    assert!(speech_ev.is_empty());
    let silence_ev = session.tick(secs(60), VadSignal::Silence);
    assert!(silence_ev.is_empty());
    assert_eq!(session.state(), SessionState::OnBreak);
    assert_eq!(session.remaining_budget(), budget_before);
    assert_eq!(session.nudge_count(), nudges_before);
    assert_eq!(session.break_remaining(), secs(4 * 60));

    // Pause while already OnBreak is a no-op.
    assert!(session.pause().is_empty());
    assert_eq!(session.state(), SessionState::OnBreak);

    // Resuming at 2 min (< 5 min floor) is a short interruption: block 1 continues.
    let short_ev = session.end_break();
    assert!(short_ev.contains(&SessionEvent::StateChanged {
        from: SessionState::OnBreak,
        to: SessionState::Listening,
    }));
    assert!(short_ev.iter().all(|e| !matches!(e, SessionEvent::BreakConfirmed { .. } | SessionEvent::BreakEnded)));
    assert_eq!(session.focus_block_number(), 1);
    assert_eq!(session.completed_blocks_in_cycle(), 0);
    assert_eq!(session.focus_block_elapsed(), secs(30 * 60));

    // Pause again and wait 5 min (>= floor), then resume early -> confirms break and starts block 2.
    session.start_break();
    session.tick(secs(5 * 60), VadSignal::Silence);
    let early_confirmed = session.end_break();
    assert!(early_confirmed.contains(&SessionEvent::BreakConfirmed {
        kind: BreakKind::Short,
        duration: secs(5 * 60),
    }));
    assert!(early_confirmed.contains(&SessionEvent::BreakEnded));
    assert!(early_confirmed.contains(&SessionEvent::FocusBlockStarted { block_number: 2 }));
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(session.focus_block_number(), 2);
    assert_eq!(session.completed_blocks_in_cycle(), 1);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    assert_eq!(
        session.remaining_budget(),
        session.preset_config().grace_period
    );

    // Block 2: complete 20 min so it counts for the cycle, then let 5 min break expire.
    session.tick(secs(20 * 60), VadSignal::Speech);
    let b2 = session.start_break();
    assert!(b2.contains(&SessionEvent::BreakStarted {
        kind: BreakKind::Short,
        duration: secs(5 * 60),
    }));
    session.tick(secs(5 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::AwaitingResume);
    assert_eq!(session.completed_blocks_in_cycle(), 2);
    session.resume();
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(session.focus_block_number(), 3);

    // Block 3: completing the 3rd eligible block triggers a 15 min Long break.
    session.tick(secs(20 * 60), VadSignal::Speech);
    let b3 = session.start_break();
    assert!(b3.contains(&SessionEvent::BreakStarted {
        kind: BreakKind::Long,
        duration: secs(15 * 60),
    }));
    assert_eq!(session.break_kind(), Some(BreakKind::Long));
    assert_eq!(session.completed_blocks_in_cycle(), 2);
    // Early resume after 5 min (>= floor) confirms Long break, resets cycle, starts block 4.
    session.tick(secs(5 * 60), VadSignal::Silence);
    let b3_end = session.end_break();
    assert!(b3_end.contains(&SessionEvent::BreakConfirmed {
        kind: BreakKind::Long,
        duration: secs(5 * 60),
    }));
    assert!(b3_end.contains(&SessionEvent::FocusBlockStarted { block_number: 4 }));
    assert_eq!(session.completed_blocks_in_cycle(), 0);
    assert_eq!(session.focus_block_number(), 4);
}

#[test]
fn break_expiry_enters_awaiting_resume_without_nudges_and_resumes_or_pauses_on_timeout() {
    let mut session = Session::new(Preset::Normal);
    let warmup = session.preset_config().warmup_threshold;
    session.start();
    // Work 20 min so block 1 is eligible to advance the cycle.
    session.tick(secs(20 * 60), VadSignal::Speech);
    session.start_break();
    assert_eq!(session.state(), SessionState::OnBreak);

    // Exhaust the 5-minute short break countdown.
    let end_ev = session.tick(secs(5 * 60), VadSignal::Silence);
    assert!(end_ev.iter().any(|e| matches!(e, SessionEvent::BreakConfirmed { .. })));
    assert!(end_ev.contains(&SessionEvent::BreakEnded));
    assert!(end_ev.contains(&SessionEvent::StateChanged {
        from: SessionState::OnBreak,
        to: SessionState::AwaitingResume,
    }));
    assert_eq!(session.state(), SessionState::AwaitingResume);

    // Silence before post-break idle timeout (5 min) emits no nudges and stays awaiting resume.
    let wait_ev = session.tick(secs(60), VadSignal::Silence);
    assert!(wait_ev.is_empty());
    assert_eq!(session.state(), SessionState::AwaitingResume);
    assert_eq!(session.nudge_count(), 0);

    // Short isolated speech below warmup does not exit AwaitingResume.
    let short_speech = warmup / 2;
    let short_ev = session.tick(short_speech, VadSignal::Speech);
    assert!(short_ev.is_empty());
    assert_eq!(session.state(), SessionState::AwaitingResume);

    // Sustained speech burst exits AwaitingResume into Speaking and starts Block 2 with fresh grace.
    let burst_ev = session.tick(warmup, VadSignal::Speech);
    assert!(burst_ev.contains(&SessionEvent::StateChanged {
        from: SessionState::AwaitingResume,
        to: SessionState::Speaking,
    }));
    assert!(burst_ev.contains(&SessionEvent::FocusBlockStarted { block_number: 2 }));
    assert!(burst_ev.contains(&SessionEvent::SpeechBurstStarted));
    assert_eq!(session.state(), SessionState::Speaking);
    assert_eq!(session.focus_block_number(), 2);
    assert_eq!(
        session.remaining_budget(),
        session.preset_config().grace_period
    );

    // Second eligible break: exceeding post-break idle timeout transitions cleanly to Paused (Standby).
    session.tick(secs(20 * 60), VadSignal::Speech);
    session.start_break();
    session.tick(secs(5 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::AwaitingResume);
    let timeout_ev = session.tick(secs(5 * 60), VadSignal::Silence);
    assert!(timeout_ev.contains(&SessionEvent::StateChanged {
        from: SessionState::AwaitingResume,
        to: SessionState::Paused,
    }));
    assert_eq!(session.state(), SessionState::Paused);
    assert_eq!(session.nudge_count(), 0);

    // Explicit resume from AwaitingResume also starts next Focus Block with fresh grace period.
    // This 3rd eligible break is a 15-minute long break.
    session.resume();
    session.tick(secs(20 * 60), VadSignal::Speech);
    session.start_break();
    session.tick(secs(15 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::AwaitingResume);
    assert_eq!(session.completed_blocks_in_cycle(), 0);
    let resume_ev = session.resume();
    assert!(resume_ev.contains(&SessionEvent::FocusBlockStarted { block_number: 3 }));
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(
        session.remaining_budget(),
        session.preset_config().grace_period
    );
}

#[test]
fn fixed_mode_respects_min_block_duration_and_suggests_at_interval() {
    use rushknow_core::{
        BreakKind, BreakSuggestionReason, BreakSuggestionState, FocusConfig, FocusMode,
    };

    let cfg = FocusConfig {
        mode: FocusMode::Fixed,
        min_block_mins: 20,
        target_block_mins: 15, // below min_block_mins to prove min gate wins
        max_block_mins: 50,
        fixed_short_break_mins: 5,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 42, cfg);
    session.start();

    // At 15 min (past target, below min), no suggestion may fire even at a safe boundary.
    let early = session.tick(secs(15 * 60), VadSignal::Speech);
    assert!(early
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);

    // Reach 20 min (min_block_mins) while speaking: staged as Pending, not emitted mid-speech.
    let at_min_speaking = session.tick(secs(5 * 60), VadSignal::Speech);
    assert!(at_min_speaking
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Pending
    );
    assert_eq!(
        session.break_suggestion_reason(),
        Some(BreakSuggestionReason::FixedInterval)
    );

    // Returning to listening silence (safe boundary) emits the Break Suggestion.
    let silence_step = session.preset_config().pause_tolerance;
    let at_boundary = session.tick(secs(120).max(silence_step), VadSignal::Silence);
    assert!(at_boundary.contains(&SessionEvent::BreakSuggested {
        kind: BreakKind::Short,
        duration: secs(5 * 60),
        reason: BreakSuggestionReason::FixedInterval,
    }));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );
    assert_eq!(
        session.break_suggestion_reason(),
        Some(BreakSuggestionReason::FixedInterval)
    );
}

#[test]
fn adaptive_ceiling_defers_during_speech_burst_and_thinking_window_until_safe_boundary() {
    use rushknow_core::{BreakKind, BreakSuggestionReason, BreakSuggestionState};

    let mut session = Session::new(Preset::Normal);
    session.start();

    // Reach the 50-minute hard ceiling while actively speaking.
    let mid_speech = session.tick(secs(50 * 60), VadSignal::Speech);
    assert!(mid_speech
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Pending
    );
    assert_eq!(
        session.break_suggestion_reason(),
        Some(BreakSuggestionReason::HardCeiling)
    );

    // Silence that returns to Listening (without depleting Pause Budget) emits at safe boundary.
    let to_listening = session.tick(secs(2), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Listening);
    assert!(to_listening.contains(&SessionEvent::BreakSuggested {
        kind: BreakKind::Short,
        duration: secs(10 * 60), // 20% of 50m = 10m
        reason: BreakSuggestionReason::HardCeiling,
    }));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );

    // Fresh session: crossing hard ceiling inside a Thinking Window stays Pending until it ends.
    let mut s2 = Session::new(Preset::Normal);
    s2.start();
    s2.tick(secs(49 * 60), VadSignal::Speech);
    s2.start_thinking(Some(secs(120)));
    let in_thinking = s2.tick(secs(90), VadSignal::Silence);
    assert_eq!(s2.state(), SessionState::Thinking);
    assert!(in_thinking
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(s2.break_suggestion_state(), BreakSuggestionState::Pending);

    // When the Thinking Window ends and enters Nudging (safe boundary), suggestion emits.
    let think_end = s2.tick(secs(30), VadSignal::Silence);
    assert_eq!(s2.state(), SessionState::Nudging);
    assert!(think_end.contains(&SessionEvent::BreakSuggested {
        kind: BreakKind::Short,
        duration: secs(10 * 60),
        reason: BreakSuggestionReason::HardCeiling,
    }));
    assert_eq!(s2.break_suggestion_state(), BreakSuggestionState::Active);
}

#[test]
fn resuming_speech_burst_auto_dismisses_active_suggestion_and_snooze_cooldown_gates_reoffer() {
    use rushknow_core::{BreakSuggestionReason, BreakSuggestionState, FocusConfig};

    let cfg = FocusConfig {
        snooze_mins: 5,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 7, cfg);
    let warmup = session.preset_config().warmup_threshold;
    session.start();

    // Hit 50-min hard ceiling, then pause to Listening so suggestion becomes Active.
    session.tick(secs(50 * 60), VadSignal::Speech);
    session.tick(secs(2), VadSignal::Silence);
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );

    // Short isolated speech below warmup does not dismiss the active suggestion.
    let short_ev = session.tick(warmup / 2, VadSignal::Speech);
    assert!(!short_ev.contains(&SessionEvent::BreakSuggestionDismissed));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );

    // Crossing warmup starts a Speech Burst -> auto-dismisses and starts 5 min snooze cooldown.
    let burst_ev = session.tick(warmup, VadSignal::Speech);
    assert!(burst_ev.contains(&SessionEvent::SpeechBurstStarted));
    assert!(burst_ev.contains(&SessionEvent::BreakSuggestionDismissed));
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);
    assert_eq!(session.snooze_remaining(), secs(5 * 60));

    // During snooze cooldown, even returning to Listening silence emits nothing.
    session.tick(secs(4 * 60), VadSignal::Speech);
    let during_cooldown = session.tick(secs(2), VadSignal::Silence);
    assert!(during_cooldown
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);
    assert!(session.snooze_remaining() > Duration::ZERO);

    // Exhaust remaining cooldown, then return to safe boundary -> suggestion fires again.
    session.tick(secs(60), VadSignal::Speech);
    let after_cooldown = session.tick(secs(2), VadSignal::Silence);
    assert!(after_cooldown
        .iter()
        .any(|e| matches!(e, SessionEvent::BreakSuggested {
            reason: BreakSuggestionReason::HardCeiling,
            ..
        })));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );

    // Explicit snooze clears Active suggestion and starts cooldown again.
    let snooze_ev = session.snooze();
    assert_eq!(snooze_ev, vec![SessionEvent::BreakSuggestionDismissed]);
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);
    assert_eq!(session.snooze_remaining(), secs(5 * 60));
    // Snoozing again when nothing is pending/active is a no-op.
    assert!(session.snooze().is_empty());
}

#[test]
fn disabled_focus_config_never_suggests_breaks() {
    use rushknow_core::{BreakSuggestionState, FocusConfig};

    let cfg = FocusConfig {
        enabled: false,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 1, cfg);
    session.start();
    let ev = session.tick(secs(60 * 60), VadSignal::Speech);
    assert!(ev
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    let ev2 = session.tick(secs(2), VadSignal::Silence);
    assert!(ev2
        .iter()
        .all(|e| !matches!(e, SessionEvent::BreakSuggested { .. })));
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);
}

#[test]
fn disabling_focus_blocks_mid_session_reverts_to_unbounded_revision() {
    use rushknow_core::FocusConfig;

    let mut session = Session::new(Preset::Normal);
    session.start();
    session.tick(secs(120), VadSignal::Speech);
    assert_eq!(session.focus_block_number(), 1);
    assert_eq!(session.focus_block_elapsed(), secs(120));

    let disabled = FocusConfig {
        enabled: false,
        ..FocusConfig::default()
    };
    session.set_focus_config(disabled);
    assert!(!session.focus_config().enabled);
    assert_eq!(session.focus_block_number(), 0);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    assert_eq!(session.focus_block_progress(), 0.0);

    session.tick(secs(60), VadSignal::Speech);
    assert_eq!(session.focus_block_number(), 0);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    assert_eq!(session.focus_block_progress(), 0.0);
}

#[test]
fn formats_short_and_long_break_markers() {
    use rushknow_core::transcript::format_break_marker;
    use rushknow_core::BreakKind;

    let short_marker = format_break_marker(BreakKind::Short, secs(5 * 60));
    assert!(short_marker.contains("Pause courte"));
    assert!(short_marker.contains("05:00"));
    assert!(short_marker.starts_with("---\n"));
    assert!(short_marker.ends_with("\n\n"));

    let long_marker = format_break_marker(BreakKind::Long, secs(15 * 60));
    assert!(long_marker.contains("Pause longue"));
    assert!(long_marker.contains("15:00"));
    assert!(long_marker.starts_with("---\n"));
    assert!(long_marker.ends_with("\n\n"));
}

#[test]
fn focus_drift_learns_baseline_during_warmup_phase() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    assert!(session.focus_drift().in_warmup);
    assert_eq!(session.focus_drift().baseline.sample_burst_count, 0);
    assert_eq!(session.focus_drift().baseline.avg_burst_duration, None);

    // Run 6 steady cycles during the 5-minute warmup: 10s speech + 5s silence = 15s (90s total).
    for _ in 0..6 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..5 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }

    let snap = session.focus_drift();
    assert!(snap.in_warmup);
    assert_eq!(snap.baseline.sample_burst_count, 6);
    let avg_burst = snap.baseline.avg_burst_duration.unwrap().as_secs_f64();
    assert!(
        (avg_burst - 10.0).abs() <= 1.0,
        "expected baseline avg burst ~10s, got {avg_burst}"
    );
    let ratio = snap.baseline.speech_ratio.unwrap();
    assert!(
        (ratio - (10.0 / 15.0)).abs() <= 0.05,
        "expected baseline speech ratio ~0.667, got {ratio}"
    );

    // Advance past the 5-minute warmup with steady speech + silence.
    for _ in 0..14 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..5 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }

    let baseline_after_warmup = session.focus_drift().baseline;
    assert!(!session.focus_drift().in_warmup);

    // Post-warmup degraded bursts must not overwrite the learned baseline.
    for _ in 0..4 {
        for _ in 0..2 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..6 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }

    let snap_later = session.focus_drift();
    assert_eq!(
        snap_later.baseline.sample_burst_count,
        baseline_after_warmup.sample_burst_count
    );
    assert_eq!(
        snap_later.baseline.avg_burst_duration,
        baseline_after_warmup.avg_burst_duration
    );
    assert_eq!(
        snap_later.baseline.speech_ratio,
        baseline_after_warmup.speech_ratio
    );
}

#[test]
fn adaptive_focus_drift_triggers_break_suggestion_on_relative_decline() {
    use rushknow_core::{BreakKind, BreakSuggestionReason, BreakSuggestionState};

    let mut session = Session::new(Preset::Normal);
    session.start();

    // Strong warmup baseline (5 min+): 14s speech + 3s silence cycles.
    for _ in 0..20 {
        for _ in 0..14 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..3 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert!(!session.focus_drift().in_warmup);

    // Stay steady until ~19m 50s elapsed.
    for _ in 0..50 {
        for _ in 0..14 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..3 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert!(session.focus_block_elapsed() < secs(20 * 60));

    // Moderate relative decline before 20 min must NOT emit a Break Suggestion.
    for _ in 0..5 {
        for _ in 0..5 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..5 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);

    // Continue shorter bursts + higher silence ratio across the 20-minute gate (zero nudges).
    let mut suggested_events = Vec::new();
    for _ in 0..20 {
        for _ in 0..5 {
            suggested_events.extend(session.tick(secs(1), VadSignal::Speech));
        }
        for _ in 0..5 {
            suggested_events.extend(session.tick(secs(1), VadSignal::Silence));
        }
        if session.break_suggestion_state() == BreakSuggestionState::Active {
            break;
        }
    }

    assert!(session.focus_block_elapsed() >= secs(20 * 60));
    assert!(session.focus_block_elapsed() < secs(50 * 60));
    assert_eq!(session.focus_drift().recent_nudges, 0);
    assert!(!session.focus_drift().auto_pause_evidence);
    assert!(suggested_events.iter().any(|e| matches!(
        e,
        SessionEvent::BreakSuggested {
            kind: BreakKind::Short,
            reason: BreakSuggestionReason::FocusDrift,
            ..
        }
    )));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );
    assert_eq!(
        session.break_suggestion_reason(),
        Some(BreakSuggestionReason::FocusDrift)
    );
}

#[test]
fn sensitivity_tiers_adjust_how_eagerly_focus_drift_triggers() {
    use rushknow_core::{BreakSuggestionReason, BreakSuggestionState, DriftSensitivity, FocusConfig};

    fn run_moderate_drift(sensitivity: DriftSensitivity) -> (bool, f64) {
        let cfg = FocusConfig {
            drift_sensitivity: sensitivity,
            ..FocusConfig::default()
        };
        let mut session = Session::new_with_focus(Preset::Normal, 11, cfg);
        session.start();

        // Warmup baseline: 12s speech + 3s silence (ratio = 0.80).
        for _ in 0..20 {
            for _ in 0..12 {
                session.tick(secs(1), VadSignal::Speech);
            }
            for _ in 0..3 {
                session.tick(secs(1), VadSignal::Silence);
            }
        }
        // Steady until 20 minutes.
        for _ in 0..60 {
            for _ in 0..12 {
                session.tick(secs(1), VadSignal::Speech);
            }
            for _ in 0..3 {
                session.tick(secs(1), VadSignal::Silence);
            }
        }
        assert!(session.focus_block_elapsed() >= secs(20 * 60));

        // Moderate drift for ~5 minutes to fill the rolling window:
        // shorter 7s bursts + 4s silence (ratio ~0.64 vs baseline 0.80, burst drop ~0.42).
        // Score lands between Sensitive (0.30) and Gentle (0.62).
        for _ in 0..27 {
            for _ in 0..7 {
                session.tick(secs(1), VadSignal::Speech);
            }
            for _ in 0..4 {
                session.tick(secs(1), VadSignal::Silence);
            }
            if session.break_suggestion_state() == BreakSuggestionState::Active {
                break;
            }
        }

        let snap = session.focus_drift();
        let triggered_drift = session.break_suggestion_state() == BreakSuggestionState::Active
            && session.break_suggestion_reason() == Some(BreakSuggestionReason::FocusDrift);
        (triggered_drift, snap.drift_score)
    }

    let (sensitive_triggered, sensitive_score) = run_moderate_drift(DriftSensitivity::Sensitive);
    let (gentle_triggered, gentle_score) = run_moderate_drift(DriftSensitivity::Gentle);

    assert!(
        sensitive_triggered,
        "expected Sensitive to trigger at drift_score={sensitive_score}"
    );
    assert!(
        !gentle_triggered,
        "expected Gentle not to trigger at drift_score={gentle_score}"
    );
}

#[test]
fn absolute_nudge_cluster_triggers_focus_drift_suggestion() {
    use rushknow_core::{BreakSuggestionReason, BreakSuggestionState, DriftSensitivity, FocusConfig};

    let cfg = FocusConfig {
        drift_sensitivity: DriftSensitivity::Normal, // 3 nudges guardrail
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 3, cfg);
    session.start();

    // Advance past min_block_mins with calm speech so relative drift stays flat.
    session.tick(secs(21 * 60), VadSignal::Speech);
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);

    // Silence until 3 nudges fire inside the rolling window.
    let mut suggested = false;
    for _ in 0..120 {
        let ev = session.tick(secs(1), VadSignal::Silence);
        if ev.iter().any(|e| {
            matches!(
                e,
                SessionEvent::BreakSuggested {
                    reason: BreakSuggestionReason::FocusDrift,
                    ..
                }
            )
        }) {
            suggested = true;
            break;
        }
        if session.state() == SessionState::Paused {
            break;
        }
    }

    assert!(
        session.focus_drift().recent_nudges >= 3,
        "expected >= 3 recent nudges, got {}",
        session.focus_drift().recent_nudges
    );
    assert!(suggested, "expected FocusDrift suggestion from nudge cluster");
}

#[test]
fn auto_pause_freezes_block_timer_records_drift_evidence_and_long_pause_resets_baseline() {
    use rushknow_core::{BreakSuggestionReason, BreakSuggestionState, FocusConfig};

    let cfg = FocusConfig {
        min_block_mins: 20,
        short_break_min_mins: 5,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 9, cfg);
    session.start();

    // Learn a warmup baseline: 10s speech + 4s silence bursts.
    for _ in 0..8 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..4 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert!(session.focus_drift().baseline.sample_burst_count >= 5);

    // Advance to ~17 min (still well below min_block_mins = 20m even with silence drain).
    session.tick(secs(15 * 60), VadSignal::Speech);
    assert!(session.focus_block_elapsed() < secs(18 * 60));
    assert!(!session.focus_drift().auto_pause_evidence);

    // Silence until AutoPaused triggers before min_block_mins (no suggestion yet).
    let mut auto_paused = false;
    for _ in 0..200 {
        let ev = session.tick(secs(1), VadSignal::Silence);
        if ev.contains(&SessionEvent::AutoPaused) {
            auto_paused = true;
            break;
        }
    }
    assert!(auto_paused);
    assert_eq!(session.state(), SessionState::Paused);
    assert!(session.focus_drift().auto_pause_evidence);
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);

    // While paused, Focus Block timer stays frozen.
    let elapsed_at_pause = session.focus_block_elapsed();
    session.tick(secs(60), VadSignal::Silence);
    assert_eq!(session.focus_block_elapsed(), elapsed_at_pause);

    // Resume after a short pause (60s < 5m): drift evidence persists and fires once eligible.
    session.resume();
    assert_eq!(session.state(), SessionState::Listening);
    assert!(session.focus_drift().auto_pause_evidence);
    session.tick(secs(5 * 60), VadSignal::Speech);
    assert!(session.focus_block_elapsed() >= secs(20 * 60));
    let ev_at_boundary = session.tick(secs(2), VadSignal::Silence);
    assert!(ev_at_boundary.iter().any(|e| matches!(
        e,
        SessionEvent::BreakSuggested {
            reason: BreakSuggestionReason::FocusDrift,
            ..
        }
    )));
    assert_eq!(
        session.break_suggestion_state(),
        BreakSuggestionState::Active
    );

    // Confirmed pause (>= 5m) resets Focus Block AND Focus Drift baseline and evidence.
    session.pause();
    session.tick(secs(5 * 60), VadSignal::Silence);
    session.resume();
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    let reset_snap = session.focus_drift();
    assert!(reset_snap.in_warmup);
    assert!(!reset_snap.auto_pause_evidence);
    assert_eq!(reset_snap.baseline.sample_burst_count, 0);
    assert_eq!(reset_snap.baseline.avg_burst_duration, None);
    assert_eq!(reset_snap.baseline.speech_ratio, None);
    assert_eq!(reset_snap.recent_nudges, 0);
}

#[test]
fn thinking_window_counts_as_work_without_penalizing_focus_drift() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    // Record steady speech + silence in warmup.
    for _ in 0..6 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..4 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    let before = session.focus_drift();

    // Enter a 3-minute Thinking Window: silence ticks inside must not add silence samples or drift.
    session.start_thinking(Some(secs(180)));
    session.tick(secs(120), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Thinking);

    let during = session.focus_drift();
    assert_eq!(during.baseline.silence_time, before.baseline.silence_time);
    assert_eq!(during.baseline.speech_time, before.baseline.speech_time);
    assert_eq!(during.baseline.speech_ratio, before.baseline.speech_ratio);
    assert_eq!(during.recent_nudges, 0);
    assert_eq!(during.recent_pre_alerts, 0);
    assert!(!during.auto_pause_evidence);
    assert!(session.focus_block_elapsed() >= secs(6 * 14 + 120));
}

#[test]
fn set_preset_resets_focus_drift_baseline_for_new_preset() {
    let mut session = Session::new(Preset::Normal);
    session.start();

    for _ in 0..4 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..4 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert!(session.focus_drift().baseline.sample_burst_count >= 3);

    session.set_preset(Preset::Strict);
    let snap = session.focus_drift();
    assert_eq!(snap.baseline.sample_burst_count, 0);
    assert_eq!(snap.baseline.avg_burst_duration, None);
    assert_eq!(snap.baseline.speech_ratio, None);
    assert_eq!(snap.recent_nudges, 0);
    assert_eq!(snap.recent_pre_alerts, 0);
    assert!(!snap.auto_pause_evidence);
}

#[test]
fn start_break_is_noop_when_focus_config_disabled() {
    use rushknow_core::FocusConfig;

    let cfg = FocusConfig {
        enabled: false,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 1, cfg);
    session.start();
    assert_eq!(session.state(), SessionState::Listening);

    let events = session.start_break();
    assert!(events.is_empty());
    assert_eq!(session.state(), SessionState::Listening);
    assert_eq!(session.break_kind(), None);
    assert_eq!(session.completed_blocks_in_cycle(), 0);
}

#[test]
fn auto_pause_evidence_expires_after_rolling_window() {
    use rushknow_core::FocusDriftTracker;

    let mut tracker = FocusDriftTracker::new(secs(20 * 60));
    tracker.record_auto_pause(secs(10 * 60));
    assert!(tracker.snapshot(secs(10 * 60), 1.0, rushknow_core::DriftSensitivity::Normal).auto_pause_evidence);
    assert!(tracker.should_suggest_break(secs(12 * 60), 1.0, rushknow_core::DriftSensitivity::Normal));

    // Exactly at the rolling window edge (5 min later), still active.
    assert!(tracker.snapshot(secs(15 * 60), 1.0, rushknow_core::DriftSensitivity::Normal).auto_pause_evidence);

    // After sustained recovery beyond the 5-minute rolling window, evidence expires.
    tracker.record_speech(secs(15 * 60 + 1), secs(1), true, secs(1));
    let recovered = tracker.snapshot(secs(15 * 60 + 1), 1.0, rushknow_core::DriftSensitivity::Normal);
    assert!(!recovered.auto_pause_evidence);
    assert!(!recovered.triggered);
}

#[test]
fn post_break_idle_timeout_resets_focus_drift_and_stale_break_state() {
    use rushknow_core::{BreakSuggestionState, FocusConfig};

    let cfg = FocusConfig {
        min_block_mins: 20,
        post_break_idle_mins: 5,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 5, cfg);
    session.start();

    // Learn baseline during warmup.
    for _ in 0..4 {
        for _ in 0..10 {
            session.tick(secs(1), VadSignal::Speech);
        }
        for _ in 0..4 {
            session.tick(secs(1), VadSignal::Silence);
        }
    }
    assert!(session.focus_drift().baseline.sample_burst_count >= 3);

    // Start a break and let it complete into AwaitingResume.
    session.start_break();
    session.tick(secs(5 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::AwaitingResume);

    // Stay silent until post_break_idle_timeout expires into Paused.
    session.tick(secs(5 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::Paused);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    assert_eq!(session.break_suggestion_state(), BreakSuggestionState::None);
    assert_eq!(session.break_suggestion_reason(), None);
    assert_eq!(session.snooze_remaining(), Duration::ZERO);

    let snap = session.focus_drift();
    assert!(snap.in_warmup);
    assert_eq!(snap.baseline.sample_burst_count, 0);
    assert_eq!(snap.baseline.avg_burst_duration, None);
    assert_eq!(snap.baseline.speech_ratio, None);
    assert!(!snap.auto_pause_evidence);
}

#[test]
fn pause_with_focus_disabled_enters_standby_without_countdown() {
    use rushknow_core::FocusConfig;

    let cfg = FocusConfig {
        enabled: false,
        ..FocusConfig::default()
    };
    let mut session = Session::new_with_focus(Preset::Normal, 1, cfg);
    session.start();
    session.tick(secs(4), VadSignal::Silence);
    let before = session.remaining_budget();

    let ev = session.pause();
    assert_eq!(
        ev,
        vec![SessionEvent::StateChanged {
            from: SessionState::Listening,
            to: SessionState::Paused,
        }]
    );
    assert_eq!(session.state(), SessionState::Paused);
    assert_eq!(session.break_remaining(), Duration::ZERO);
    assert_eq!(session.break_kind(), None);
    assert!(session.tick(secs(120), VadSignal::Silence).is_empty());
    assert_eq!(session.remaining_budget(), before);
}

#[test]
fn early_pause_before_min_block_on_block_three_stays_short_and_restarts_block() {
    use rushknow_core::BreakKind;

    let mut session = Session::new(Preset::Normal);
    session.start();

    // Complete 2 eligible blocks (20 min each + 5 min break).
    for _ in 0..2 {
        session.tick(secs(20 * 60), VadSignal::Speech);
        session.pause();
        session.tick(secs(5 * 60), VadSignal::Silence);
        session.resume();
    }
    assert_eq!(session.completed_blocks_in_cycle(), 2);
    assert_eq!(session.focus_block_number(), 3);

    // Pause only 3 minutes into block 3 (< 20 min minimum): must NOT launch a 15-min long break.
    session.tick(secs(3 * 60), VadSignal::Speech);
    let ev = session.pause();
    assert!(ev.contains(&SessionEvent::BreakStarted {
        kind: BreakKind::Short,
        duration: secs(5 * 60),
    }));
    assert_eq!(session.break_kind(), Some(BreakKind::Short));

    // Completing the 5 min break restarts block 3 at 0 without advancing the cycle.
    session.tick(secs(5 * 60), VadSignal::Silence);
    assert_eq!(session.state(), SessionState::AwaitingResume);
    assert_eq!(session.completed_blocks_in_cycle(), 2);
    session.resume();
    assert_eq!(session.focus_block_number(), 3);
    assert_eq!(session.focus_block_elapsed(), Duration::ZERO);
    assert_eq!(session.completed_blocks_in_cycle(), 2);
}

#[test]
fn disabling_focus_config_while_on_break_transitions_to_standby() {
    use rushknow_core::FocusConfig;

    let mut session = Session::new(Preset::Normal);
    session.start();
    session.pause();
    assert_eq!(session.state(), SessionState::OnBreak);

    session.set_focus_config(FocusConfig {
        enabled: false,
        ..FocusConfig::default()
    });
    assert_eq!(session.state(), SessionState::Paused);
    assert_eq!(session.break_kind(), None);
    assert_eq!(session.break_remaining(), Duration::ZERO);
    assert_eq!(session.break_elapsed(), Duration::ZERO);
}
