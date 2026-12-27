use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::DriftSensitivity;

/// Default rolling evaluation window for local VAD Focus Drift signals.
pub const DEFAULT_ROLLING_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Maximum warmup phase duration used to learn a Focus Block's personal baseline.
pub const MAX_WARMUP_DURATION: Duration = Duration::from_secs(5 * 60);

/// Minimum warmup duration when a Focus Block is configured shorter than default.
const MIN_WARMUP_DURATION: Duration = Duration::from_secs(60);

/// Bucket size for compact O(1) memory speech/silence rolling window tracking.
const BUCKET_DURATION: Duration = Duration::from_secs(10);

/// Learned baseline metrics recorded during the warmup phase of a Focus Block.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FocusDriftBaseline {
    pub avg_burst_duration: Option<Duration>,
    pub speech_ratio: Option<f64>,
    pub sample_burst_count: u32,
    pub speech_time: Duration,
    pub silence_time: Duration,
}

/// Read-only snapshot of local VAD Focus Drift tracking for the current Focus Block.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FocusDriftSnapshot {
    pub in_warmup: bool,
    pub baseline: FocusDriftBaseline,
    pub rolling_avg_burst_duration: Option<Duration>,
    pub rolling_speech_ratio: Option<f64>,
    pub recent_nudges: u32,
    pub recent_pre_alerts: u32,
    pub auto_pause_evidence: bool,
    pub drift_score: f64,
    pub triggered: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RatioBucket {
    end_elapsed: Duration,
    speech_time: Duration,
    silence_time: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BurstSample {
    end_elapsed: Duration,
    duration: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SensitivityThresholds {
    score: f64,
    nudges: u32,
    pre_alerts: u32,
}

/// Pure deterministic local behavioral VAD Focus Drift tracker for a single Focus Block.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusDriftTracker {
    warmup_duration: Duration,
    rolling_window: Duration,
    active_burst_elapsed: Option<Duration>,
    baseline_burst_count: u32,
    baseline_burst_total: Duration,
    baseline_speech_time: Duration,
    baseline_silence_time: Duration,
    rolling_bursts: VecDeque<BurstSample>,
    rolling_buckets: VecDeque<RatioBucket>,
    nudge_times: VecDeque<Duration>,
    pre_alert_times: VecDeque<Duration>,
    auto_pause_evidence_at: Option<Duration>,
}

impl FocusDriftTracker {
    pub fn new(min_block_duration: Duration) -> Self {
        Self {
            warmup_duration: compute_warmup_duration(min_block_duration),
            rolling_window: DEFAULT_ROLLING_WINDOW,
            active_burst_elapsed: None,
            baseline_burst_count: 0,
            baseline_burst_total: Duration::ZERO,
            baseline_speech_time: Duration::ZERO,
            baseline_silence_time: Duration::ZERO,
            rolling_bursts: VecDeque::new(),
            rolling_buckets: VecDeque::new(),
            nudge_times: VecDeque::new(),
            pre_alert_times: VecDeque::new(),
            auto_pause_evidence_at: None,
        }
    }

    pub fn warmup_duration(&self) -> Duration {
        self.warmup_duration
    }

    pub fn in_warmup(&self, elapsed: Duration) -> bool {
        elapsed < self.warmup_duration
    }

    pub fn set_min_block_duration(&mut self, min_block_duration: Duration) {
        self.warmup_duration = compute_warmup_duration(min_block_duration);
    }

    pub fn reset(&mut self, min_block_duration: Duration) {
        *self = Self::new(min_block_duration);
    }

    pub fn baseline(&self) -> FocusDriftBaseline {
        let avg_burst_duration = if self.baseline_burst_count > 0 {
            Some(Duration::from_secs_f64(
                self.baseline_burst_total.as_secs_f64() / f64::from(self.baseline_burst_count),
            ))
        } else {
            None
        };
        let speech_ratio = compute_speech_ratio(self.baseline_speech_time, self.baseline_silence_time);
        FocusDriftBaseline {
            avg_burst_duration,
            speech_ratio,
            sample_burst_count: self.baseline_burst_count,
            speech_time: self.baseline_speech_time,
            silence_time: self.baseline_silence_time,
        }
    }

    pub fn record_speech(
        &mut self,
        elapsed: Duration,
        dt: Duration,
        in_speech_burst: bool,
        speech_streak: Duration,
    ) {
        if dt.is_zero() {
            return;
        }
        if self.in_warmup(elapsed) {
            self.baseline_speech_time = self.baseline_speech_time.saturating_add(dt);
        } else {
            self.push_ratio_sample(elapsed, dt, Duration::ZERO);
        }
        if in_speech_burst {
            self.active_burst_elapsed = Some(match self.active_burst_elapsed {
                Some(prev) => prev.saturating_add(dt),
                None => speech_streak.max(dt),
            });
        }
        self.prune_old(elapsed);
    }

    pub fn record_silence(&mut self, elapsed: Duration, dt: Duration, burst_ended: bool) {
        if !dt.is_zero() {
            if self.in_warmup(elapsed) {
                self.baseline_silence_time = self.baseline_silence_time.saturating_add(dt);
            } else {
                self.push_ratio_sample(elapsed, Duration::ZERO, dt);
            }
        }
        if burst_ended {
            self.finalize_active_burst(elapsed);
        }
        self.prune_old(elapsed);
    }

    pub fn record_pre_alert(&mut self, elapsed: Duration) {
        self.pre_alert_times.push_back(elapsed);
        self.prune_old(elapsed);
    }

    pub fn record_nudge(&mut self, elapsed: Duration) {
        self.nudge_times.push_back(elapsed);
        self.prune_old(elapsed);
    }

    pub fn record_auto_pause(&mut self, elapsed: Duration) {
        self.auto_pause_evidence_at = Some(elapsed);
        self.cancel_active_burst();
        self.prune_old(elapsed);
    }

    pub fn cancel_active_burst(&mut self) {
        self.active_burst_elapsed = None;
    }

    pub fn should_suggest_break(
        &self,
        elapsed: Duration,
        reserve_ratio: f64,
        sensitivity: DriftSensitivity,
    ) -> bool {
        if self.in_warmup(elapsed) {
            return false;
        }
        self.evaluate(elapsed, reserve_ratio, sensitivity).1
    }

    pub fn snapshot(
        &self,
        elapsed: Duration,
        reserve_ratio: f64,
        sensitivity: DriftSensitivity,
    ) -> FocusDriftSnapshot {
        let baseline = self.baseline();
        let rolling_avg_burst_duration = self.rolling_avg_burst(elapsed);
        let rolling_speech_ratio = self.rolling_speech_ratio(elapsed);
        let recent_nudges = self.count_in_window(&self.nudge_times, elapsed);
        let recent_pre_alerts = self.count_in_window(&self.pre_alert_times, elapsed);
        let (drift_score, triggered) = self.evaluate(elapsed, reserve_ratio, sensitivity);
        FocusDriftSnapshot {
            in_warmup: self.in_warmup(elapsed),
            baseline,
            rolling_avg_burst_duration,
            rolling_speech_ratio,
            recent_nudges,
            recent_pre_alerts,
            auto_pause_evidence: self.has_recent_auto_pause(elapsed),
            drift_score,
            triggered,
        }
    }

    fn evaluate(
        &self,
        elapsed: Duration,
        reserve_ratio: f64,
        sensitivity: DriftSensitivity,
    ) -> (f64, bool) {
        let baseline = self.baseline();
        let rolling_burst = self.rolling_avg_burst(elapsed);
        let rolling_burst_count = self.rolling_burst_count(elapsed);
        let rolling_speech_ratio = self.rolling_speech_ratio(elapsed);
        let (rolling_speech, rolling_silence) = self.rolling_totals(elapsed);
        let rolling_total = rolling_speech.saturating_add(rolling_silence);
        let baseline_total = self
            .baseline_speech_time
            .saturating_add(self.baseline_silence_time);

        let mut score = 0.0;

        if baseline.sample_burst_count >= 2 && rolling_burst_count >= 2 {
            if let (Some(base), Some(roll)) = (baseline.avg_burst_duration, rolling_burst) {
                let base_secs = base.as_secs_f64();
                if base_secs > 0.0 {
                    let drop = ((base_secs - roll.as_secs_f64()) / base_secs).clamp(0.0, 1.0);
                    score += 0.45 * drop;
                }
            }
        }

        if baseline_total >= Duration::from_secs(10) && rolling_total >= Duration::from_secs(10) {
            if let (Some(base_ratio), Some(roll_ratio)) =
                (baseline.speech_ratio, rolling_speech_ratio)
            {
                let silence_rise = (base_ratio - roll_ratio).clamp(0.0, 1.0);
                let silence_rise_norm = (silence_rise * 2.0).clamp(0.0, 1.0);
                score += 0.40 * silence_rise_norm;
            }
        }

        let clamped_reserve = reserve_ratio.clamp(0.0, 1.0);
        let reserve_penalty = if clamped_reserve <= 0.05 {
            1.0
        } else {
            (1.0 - clamped_reserve) * 0.5
        };
        score += 0.15 * reserve_penalty;

        let recent_nudges = self.count_in_window(&self.nudge_times, elapsed);
        let recent_pre_alerts = self.count_in_window(&self.pre_alert_times, elapsed);
        let thresholds = sensitivity_thresholds(sensitivity);

        let guardrail_triggered = self.has_recent_auto_pause(elapsed)
            || recent_nudges >= thresholds.nudges
            || recent_pre_alerts >= thresholds.pre_alerts;

        let triggered =
            !self.in_warmup(elapsed) && (guardrail_triggered || score >= thresholds.score);

        (score, triggered)
    }

    fn finalize_active_burst(&mut self, elapsed: Duration) {
        let Some(duration) = self.active_burst_elapsed.take() else {
            return;
        };
        if duration.is_zero() {
            return;
        }
        if self.in_warmup(elapsed) {
            self.baseline_burst_count = self.baseline_burst_count.saturating_add(1);
            self.baseline_burst_total = self.baseline_burst_total.saturating_add(duration);
        } else {
            self.rolling_bursts.push_back(BurstSample {
                end_elapsed: elapsed,
                duration,
            });
        }
    }

    fn push_ratio_sample(&mut self, elapsed: Duration, speech: Duration, silence: Duration) {
        let bucket_end = align_bucket_end(elapsed);
        if let Some(last) = self.rolling_buckets.back_mut() {
            if last.end_elapsed == bucket_end {
                last.speech_time = last.speech_time.saturating_add(speech);
                last.silence_time = last.silence_time.saturating_add(silence);
                return;
            }
        }
        self.rolling_buckets.push_back(RatioBucket {
            end_elapsed: bucket_end,
            speech_time: speech,
            silence_time: silence,
        });
    }

    fn rolling_avg_burst(&self, elapsed: Duration) -> Option<Duration> {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        let mut count = 0u32;
        let mut total = Duration::ZERO;
        for sample in &self.rolling_bursts {
            if sample.end_elapsed >= cutoff {
                count = count.saturating_add(1);
                total = total.saturating_add(sample.duration);
            }
        }
        if count > 0 {
            Some(Duration::from_secs_f64(
                total.as_secs_f64() / f64::from(count),
            ))
        } else {
            None
        }
    }

    fn rolling_burst_count(&self, elapsed: Duration) -> u32 {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        self.rolling_bursts
            .iter()
            .filter(|sample| sample.end_elapsed >= cutoff)
            .count() as u32
    }

    fn rolling_totals(&self, elapsed: Duration) -> (Duration, Duration) {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        let mut speech = Duration::ZERO;
        let mut silence = Duration::ZERO;
        for bucket in &self.rolling_buckets {
            if bucket.end_elapsed >= cutoff {
                speech = speech.saturating_add(bucket.speech_time);
                silence = silence.saturating_add(bucket.silence_time);
            }
        }
        (speech, silence)
    }

    fn rolling_speech_ratio(&self, elapsed: Duration) -> Option<f64> {
        let (speech, silence) = self.rolling_totals(elapsed);
        compute_speech_ratio(speech, silence)
    }

    fn count_in_window(&self, queue: &VecDeque<Duration>, elapsed: Duration) -> u32 {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        queue.iter().filter(|&&ts| ts >= cutoff).count() as u32
    }

    fn has_recent_auto_pause(&self, elapsed: Duration) -> bool {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        self.auto_pause_evidence_at.is_some_and(|ts| ts >= cutoff)
    }

    fn prune_old(&mut self, elapsed: Duration) {
        let cutoff = elapsed.saturating_sub(self.rolling_window);
        while self
            .rolling_bursts
            .front()
            .is_some_and(|sample| sample.end_elapsed < cutoff)
        {
            self.rolling_bursts.pop_front();
        }
        while self
            .rolling_buckets
            .front()
            .is_some_and(|b| b.end_elapsed < cutoff)
        {
            self.rolling_buckets.pop_front();
        }
        while self.nudge_times.front().is_some_and(|&ts| ts < cutoff) {
            self.nudge_times.pop_front();
        }
        while self.pre_alert_times.front().is_some_and(|&ts| ts < cutoff) {
            self.pre_alert_times.pop_front();
        }
        if self.auto_pause_evidence_at.is_some_and(|ts| ts < cutoff) {
            self.auto_pause_evidence_at = None;
        }
    }
}

fn compute_warmup_duration(min_block_duration: Duration) -> Duration {
    let quarter = min_block_duration / 4;
    if quarter.is_zero() {
        MIN_WARMUP_DURATION
    } else {
        quarter.clamp(MIN_WARMUP_DURATION.min(min_block_duration), MAX_WARMUP_DURATION)
    }
}

fn align_bucket_end(elapsed: Duration) -> Duration {
    let bucket_secs = BUCKET_DURATION.as_secs().max(1);
    let secs = elapsed.as_secs();
    let end = (secs / bucket_secs + 1) * bucket_secs;
    Duration::from_secs(end)
}

fn compute_speech_ratio(speech: Duration, silence: Duration) -> Option<f64> {
    let total = speech.as_secs_f64() + silence.as_secs_f64();
    if total <= 0.0 {
        None
    } else {
        Some((speech.as_secs_f64() / total).clamp(0.0, 1.0))
    }
}

fn sensitivity_thresholds(sensitivity: DriftSensitivity) -> SensitivityThresholds {
    match sensitivity {
        DriftSensitivity::Sensitive => SensitivityThresholds {
            score: 0.30,
            nudges: 2,
            pre_alerts: 3,
        },
        DriftSensitivity::Normal => SensitivityThresholds {
            score: 0.45,
            nudges: 3,
            pre_alerts: 4,
        },
        DriftSensitivity::Gentle => SensitivityThresholds {
            score: 0.62,
            nudges: 4,
            pre_alerts: 5,
        },
    }
}
