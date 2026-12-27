# Rushknow

Rushknow is a spoken revision focus companion that monitors continuous speech and prompts the learner back to focus when silence lasts too long.

## Language

**Session**:
An active period of spoken revision from start to stop, during which the learner's speech is monitored and **Nudges** may be triggered.
_Avoid_: Run, study block, timer

**Pause Budget**:
The remaining allowance of silence available to the learner during a **Session** before a **Nudge** is triggered, earned through **Speech Bursts** and depleted by silence.
_Avoid_: Momentum, tank, gauge, timeout, credit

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
