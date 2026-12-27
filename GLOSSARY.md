# Rushknow

Rushknow is a spoken revision focus companion that monitors continuous speech and prompts the learner back to focus when silence lasts too long.

## Language

**Session**:
An active period of spoken revision from start to stop, spanning one or more **Focus Blocks** and **Rest Breaks**, during which the learner's speech is monitored and **Nudges** may be triggered.
_Avoid_: Run, study block, timer

**Pause Budget**:
The remaining allowance of silence available to the learner during a **Session** before a **Nudge** is triggered, earned through **Speech Bursts** and depleted by silence.
_Avoid_: Momentum, tank, gauge, timeout, credit

**Thinking Reserve**:
Bonus silence ceiling above the base **Pause Budget** earned through sustained speech past the full burst duration, spent first during silence and reset when a **Nudge** triggers.
_Avoid_: Bonus tank, overtime, extra grace

**Thinking Window**:
An explicit, time-boxed silent period requested by the learner during a **Session**, always ending with a spoken **Check-In** if speech has not resumed.
_Avoid_: Break, snooze, mute timer

**Pre-Alert**:
A subtle visual and chime cue emitted shortly before the **Pause Budget** reaches zero to nudge peripheral awareness without interrupting silent thought.
_Avoid_: Early alarm, warning ping

**Check-In**:
A varied metacognitive spoken prompt asking the learner to summarize, connect ideas, or name a blocker when silence triggers the first vocal **Nudge**.
_Avoid_: Generic prompt, nagging message

**Grace Period**:
The initial **Pause Budget** granted at the start of a **Session** so the learner can read their first material before speaking.
_Avoid_: Warmup, head start, initial delay

**Speech Burst**:
A continuous stretch of spoken explanation long enough to cross the **Warmup Threshold** and replenish the **Pause Budget**.
_Avoid_: Utterance, monologue, talk, speech segment

**Warmup Threshold**:
The minimum duration of continuous speech required for speaking to count as a **Speech Burst** and refill the **Pause Budget**, preventing isolated words from buying silence time.
_Avoid_: Minimum speech, debounce, grace

**Nudge**:
A spoken prompt played to bring the learner's attention back when the **Pause Budget** reaches zero, repeating at regular intervals until speech resumes or the **Session** is paused or stopped.
_Avoid_: Alert, alarm, reminder, ping, warning

**Preset**:
A named difficulty profile (Strict, Normal, Souple) that determines how quickly the **Pause Budget** fills, its ceiling, and its recovery floor.
_Avoid_: Mode, profile, level, config

**Overlay**:
The always visible floating indicator shown above study materials during a **Session**, displaying the current state, **Pause Budget**, and manual pause or stop controls.
_Avoid_: Widget, HUD, pill, bar, popup

**Focus Block**:
A continuous stretch of active revision within a **Session** bounded by an adaptive time window, after which a **Rest Break** may be offered.
_Avoid_: Pomodoro, work timer, sprint, study block

**Rest Break**:
A timed recovery period within a **Session** during which speech monitoring and **Nudges** are suspended, distinct from a manual pause or a **Thinking Window**.
_Avoid_: Pause, break timer, cooldown, timeout

**Break Suggestion**:
A non-interruptive offer presented on the **Overlay** and at a natural spoken boundary inviting the learner to start a **Rest Break**, which can be accepted, postponed, or dismissed by continuing to speak.
_Avoid_: Break alarm, forced break, rest nudge

**Focus Drift**:
A decline in spoken engagement during a **Focus Block** relative to the learner's baseline rhythm and recent **Nudge** activity, used to time a **Break Suggestion** without cutting off active thought.
_Avoid_: Fatigue score, distraction alert, tiredness
