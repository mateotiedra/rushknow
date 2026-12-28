# Adaptive Focus Blocks Driven by Local VAD Focus Drift

Rushknow needs a customizable work and rest rhythm that protects active thought instead of interrupting the learner mid explanation or mid reflection. Rather than enforcing a fixed Pomodoro countdown or introducing acoustic or speech-to-text fatigue models, we embed adaptive **Focus Blocks** and **Rest Breaks** inside a **Session**, detect **Focus Drift** purely from local behavioral VAD signals (comparing rolling speech bursts, silence ratio, and **Nudge** activity against the block's warmup baseline plus absolute guardrails), and surface a non-interruptive **Break Suggestion** only at safe spoken boundaries. This keeps the core deterministic, offline, and independent of optional transcription while allowing full customization of timings, proportional or fixed breaks, and detection sensitivity.

## Considered Options

- **Fixed Pomodoro timer with flow deferral**: Simpler to configure, but misses early fatigue within a block and assumes every revision block has the same optimal duration.
- **Pure fatigue detection without a timing envelope**: Removes duration settings, but risks suggesting breaks too early during warmup or letting an exhausted learner continue indefinitely without a ceiling.
- **Acoustic voice analysis or STT-based fatigue detection**: Could inspect vocal energy, speaking rate, or word hesitation, but adds DSP complexity or couples core session timing to optional asynchronous transcription (violating ADR 0002's separation).
- **Automatic break enforcement**: Guarantees rest on schedule, but interrupts active thought and creates friction when the learner wants to finish explaining an idea before resting.

## Consequences

- A **Session** spans multiple **Focus Blocks** and **Rest Breaks** while keeping a single continuous transcript file per session (flushing pending audio and inserting a break marker on break entry) rather than splitting transcripts per block.
- **Break Suggestions** never fire vocally during a **Speech Burst** or a **Thinking Window**; if the hard ceiling is reached mid speech, only a subtle visual cue appears on the **Overlay** until a natural `Listening` boundary or a **Nudge**, and resuming a **Speech Burst** automatically dismisses the suggestion with a cooldown.
- During a **Rest Break**, microphone input is ignored so ambient conversation cannot accidentally end the break (early resume requires UI or CLI action); once the break ends, a gentle spoken and chime cue plays and starting a **Speech Burst** resumes the next **Focus Block** without punitive **Nudges**, falling back to `Paused` after an idle grace timeout.
- **Thinking Windows** count as active work time without penalizing **Focus Drift**; user-initiated pause enters a unified **Rest Break** that preserves the block on short interruptions under the short break floor (see ADR 0004), while `AutoPaused` enters silent **Standby**, freezes the timer, and counts as strong drift evidence.
- Defaults are enabled out of the box and customizable in Settings and `config.toml` (20 min minimum, 30 min target, 50 min ceiling; adaptive 20% short break clamped to 5 to 10 min or fixed mode; 15 min long break every 3 blocks; 5 min snooze cooldown; 5 min post-break idle timeout; Gentle, Normal, or Sensitive drift sensitivity), alongside contextual **Overlay** controls, CLI commands (`pause` and `break` as unified aliases, plus `snooze`), and dedicated French voice clips generated via `scripts/generate_nudges.py`.
