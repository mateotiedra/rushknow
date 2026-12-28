# Unify User-Initiated Pause as a Timed Rest Break

Having two separate controls labeled "Pause" on the **Overlay** (an untimed manual pause and a timed **Rest Break**) created friction because pausing speech is taking a break. We unify user-initiated pause into a single action that starts a timed **Rest Break** whenever **Focus Blocks** are enabled, keeping the **Focus Block**, **Pause Budget**, and transcript intact if the learner resumes before the short break minimum (`short_break_floor`). Only blocks that reached `min_block` or an active **Break Suggestion** advance the long-break cycle, and silent untimed **Standby** is reserved for `AutoPaused`, post-break idle timeout, or when **Focus Blocks** are disabled.

## Considered Options

- **Separate manual pause and Rest Break controls**: Preserves both concepts explicitly, but forces the user to pick between two "Pause" buttons for the same intent and shows duplicate resume icons during breaks.
- **Untimed manual pause with timer only on Break Suggestion**: Keeps manual pauses quiet without a recall cue, but loses the timed recovery reminder when the learner intentionally steps away before a suggestion.
- **Hide the break button except during a Break Suggestion**: Reduces resting clutter, but still exposes two distinct pause semantics and makes it harder to take an intentional timed break on demand.

## Consequences

- `OverlayWindow` and `SettingsWindow` expose one unified Pause/Resume control (`⏸` normally, shifting to `☕` with a static highlight when a **Break Suggestion** is pending or active, and `▶` while on a **Rest Break**, awaiting resume, or in **Standby**).
- The **Thinking Window** (`💭`) remains distinct as active silent work time within the **Focus Block** and is hidden during **Rest Breaks** and **Standby**.
- Transcript break markers are written only when a **Rest Break** is confirmed (reached the short break minimum or finished its countdown), while pending audio is still flushed on entry and microphone input stays ignored during the countdown.
- CLI commands `pause` and `break` both trigger the same unified pause action (`break` kept as a compatible alias).
