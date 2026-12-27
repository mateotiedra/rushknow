# Local Acoustic VAD with Native PipeWire Echo Cancellation

Rushknow must detect continuous speech offline with low latency while ignoring keyboard noise, ambient sounds, its own spoken nudges, and background music played on the same laptop. We use local acoustic Voice Activity Detection (Silero VAD or WebRTC VAD) without transcription, paired on Linux with PipeWire's native echo cancellation module (`libpipewire-module-echo-cancel`) and automatic VAD muting during nudge playback. This cancels all system audio before speech detection without duplicating echo cancellation inside the application.

## Considered Options

- **Local Speech-to-Text (e.g., Whisper)**: Could verify spoken words rather than voice activity, but adds latency, compute overhead, and language constraints unnecessary for detecting continuous explanation.
- **In-app AEC3 with system loopback capture**: Self-contained and independent of PipeWire, but significantly more complex to implement and maintain when PipeWire already ships WebRTC echo cancellation on the target system.
- **Simple volume threshold**: Lighter than neural/WebRTC VAD, but falsely triggers on keyboard clicks, chair movement, and ambient room noise.

## Consequences

- On Linux, system audio cancellation relies on PipeWire's echo-cancel module being active; the app should detect and guide or configure the PipeWire AEC node when absent.
- As an exception to playback muting, when PipeWire AEC is active, VAD stays active during nudge playback using a stricter speech threshold and a sustained confirmation streak so the learner can barge in and interrupt spoken prompts by speaking over them. When AEC is inactive, VAD remains hard-muted during playback.
- Future Android and iOS clients will use platform-native echo cancellation (such as Android `AcousticEchoCanceler` and iOS VoiceProcessingIO) feeding the same Rust VAD core.
- Acoustic VAD remains the sole speech-activity detector driving the session pause budget and nudges; optional OpenAI-compatible speech-to-text runs asynchronously outside the VAD path so transcription latency or unavailability never affects speech detection.
