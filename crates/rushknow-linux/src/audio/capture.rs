use std::collections::VecDeque;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, Sample, SampleFormat, Stream, StreamConfig};

use crate::audio::vad_engine::SAMPLE_RATE_HZ;

/// Maximum buffered 16 kHz mono samples (~2 seconds) to bound memory if polling stalls.
const MAX_BUFFERED_SAMPLES: usize = SAMPLE_RATE_HZ as usize * 2;

const ECHO_CANCEL_MODULE_PATHS: &[&str] = &[
    "/usr/lib/x86_64-linux-gnu/pipewire-0.3/libpipewire-module-echo-cancel.so",
    "/usr/lib/aarch64-linux-gnu/pipewire-0.3/libpipewire-module-echo-cancel.so",
    "/usr/lib/pipewire-0.3/libpipewire-module-echo-cancel.so",
];

const AEC_SOURCE_NODE_NAME: &str = "rushknow-aec-source";
const AEC_POLL_TIMEOUT: Duration = Duration::from_millis(1500);
const AEC_POLL_INTERVAL: Duration = Duration::from_millis(50);

const AEC_SETUP_HINT: &str = "Pour activer l'annulation d'écho PipeWire, créez \
~/.config/pipewire/pipewire.conf.d/echo-cancel.conf avec libpipewire-module-echo-cancel \
puis lancez : systemctl --user restart pipewire";

const PIPEWIRE_AEC_CONFIG: &str = r#"context.properties = {
    log.level = 0
}

context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.*       = support/libspa-support
    aec.*           = aec/libspa-aec-webrtc
}

context.modules = [
    { name = libpipewire-module-rt
        flags = [ ifexists nofail ]
    }
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-echo-cancel
        args = {
            library.name = aec/libspa-aec-webrtc
            monitor.mode = true
            capture.props = {
                application.name     = "rushknow"
                node.name            = "rushknow-aec-capture"
                node.passive         = true
                stream.restore-props = false
            }
            source.props = {
                node.name        = "rushknow-aec-source"
                node.description = "Rushknow Echo-Cancelled Mic"
                media.class      = Audio/Source
            }
            playback.props = {
                node.name            = "rushknow-aec-monitor"
                node.passive         = true
                stream.restore-props = false
            }
        }
    }
]
"#;

/// Status of PipeWire's native echo cancellation module on this system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AecStatus {
    /// A PipeWire echo-cancel source node is active.
    Active { source_name: String },
    /// The echo-cancel module is installed but not currently loaded.
    AvailableNotLoaded { setup_hint: String },
    /// PipeWire or its echo-cancel module could not be detected.
    Unavailable { setup_hint: String },
}

impl AecStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    pub fn label_fr(&self) -> &'static str {
        match self {
            Self::Active { .. } => "AEC PipeWire actif",
            Self::AvailableNotLoaded { .. } => "AEC PipeWire disponible (inactif)",
            Self::Unavailable { .. } => "AEC PipeWire indisponible",
        }
    }

    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::Active { .. } => None,
            Self::AvailableNotLoaded { setup_hint } | Self::Unavailable { setup_hint } => {
                Some(setup_hint.as_str())
            }
        }
    }
}

/// Basic metadata about the selected microphone input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MicInfo {
    pub name: String,
    pub is_aec: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Guard owning a temporary PipeWire echo-cancel client process and its config file.
struct ManagedAecProcess {
    child: Child,
    config_path: PathBuf,
}

impl ManagedAecProcess {
    fn spawn() -> Result<Self, String> {
        let config_path = aec_runtime_config_path();
        fs::write(&config_path, PIPEWIRE_AEC_CONFIG).map_err(|err| {
            format!(
                "Impossible d'écrire la configuration PipeWire AEC ({}) : {err}",
                config_path.display()
            )
        })?;

        let child = Command::new("pipewire")
            .arg("-c")
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| {
                let _ = fs::remove_file(&config_path);
                format!("Impossible de démarrer pipewire echo-cancel : {err}")
            })?;

        Ok(Self { child, config_path })
    }
}

impl Drop for ManagedAecProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.config_path);
    }
}

fn aec_runtime_config_path() -> PathBuf {
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(runtime_dir);
        if dir.is_dir() {
            return dir.join("rushknow-aec.conf");
        }
    }
    std::env::temp_dir().join(format!("rushknow-aec-{}.conf", std::process::id()))
}

fn is_echo_cancel_module_present() -> bool {
    ECHO_CANCEL_MODULE_PATHS
        .iter()
        .any(|path| Path::new(path).exists())
}

fn command_exists(program: &str) -> bool {
    Command::new("which")
        .arg(program)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Returns true if a device/source name looks like a PipeWire/Pulse echo-cancelled mic,
/// excluding monitor and helper sink/capture/playback nodes.
pub fn is_aec_source_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".monitor") {
        return false;
    }

    let is_helper_node = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "sink" | "capture" | "playback" | "monitor"));
    if is_helper_node {
        return false;
    }

    lower.contains("echo-cancel")
        || lower.contains("echo_cancel")
        || lower.contains("echocancel")
        || lower.contains("aec")
}

/// Inspects PipeWire/PulseAudio sources to report whether native AEC is active.
pub fn detect_pipewire_aec_status() -> AecStatus {
    if let Some(source_name) = find_active_aec_source() {
        return AecStatus::Active { source_name };
    }

    if is_echo_cancel_module_present() {
        AecStatus::AvailableNotLoaded {
            setup_hint: AEC_SETUP_HINT.to_string(),
        }
    } else {
        AecStatus::Unavailable {
            setup_hint: "Module libpipewire-module-echo-cancel introuvable. \
Installez pipewire-audio ou activez l'annulation d'écho système."
                .to_string(),
        }
    }
}

fn find_active_aec_source() -> Option<String> {
    find_aec_source_via_pactl().or_else(find_aec_source_via_pw_cli)
}

fn wait_for_aec_source(timeout: Duration) -> Option<String> {
    let start = Instant::now();
    loop {
        if let Some(source) = find_active_aec_source() {
            return Some(source);
        }
        if start.elapsed() >= timeout {
            return None;
        }
        thread::sleep(AEC_POLL_INTERVAL);
    }
}

fn find_aec_source_via_pactl() -> Option<String> {
    let output = Command::new("pactl")
        .args(["list", "sources", "short"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pactl_sources_for_aec(&stdout)
}

fn parse_pactl_sources_for_aec(stdout: &str) -> Option<String> {
    let mut first_match = None;
    for line in stdout.lines() {
        // Format: <index>\t<name>\t<driver>\t<spec>\t<state>
        if let Some(name) = line.split_whitespace().nth(1) {
            if is_aec_source_name(name) {
                if name == AEC_SOURCE_NODE_NAME {
                    return Some(name.to_string());
                }
                if first_match.is_none() {
                    first_match = Some(name.to_string());
                }
            }
        }
    }
    first_match
}

fn find_aec_source_via_pw_cli() -> Option<String> {
    let output = Command::new("pw-cli").args(["ls", "Node"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pw_cli_nodes_for_aec(&stdout)
}

fn parse_pw_cli_nodes_for_aec(stdout: &str) -> Option<String> {
    let mut first_match = None;
    let mut current_name: Option<&str> = None;
    let mut current_class: Option<&str> = None;

    let flush = |name: &mut Option<&str>,
                 class: &mut Option<&str>,
                 first: &mut Option<String>|
     -> Option<String> {
        let candidate = name.take();
        let media_class = class.take();
        if media_class == Some("Audio/Source") {
            if let Some(node_name) = candidate {
                if is_aec_source_name(node_name) {
                    if node_name == AEC_SOURCE_NODE_NAME {
                        return Some(node_name.to_string());
                    }
                    if first.is_none() {
                        *first = Some(node_name.to_string());
                    }
                }
            }
        }
        None
    };

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("id ") {
            if let Some(preferred) = flush(&mut current_name, &mut current_class, &mut first_match)
            {
                return Some(preferred);
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("node.name = ") {
            current_name = Some(rest.trim_matches('"'));
        } else if let Some(rest) = trimmed.strip_prefix("media.class = ") {
            current_class = Some(rest.trim_matches('"'));
        }
    }

    if let Some(preferred) = flush(&mut current_name, &mut current_class, &mut first_match) {
        return Some(preferred);
    }

    first_match
}

/// Simple streaming linear resampler from arbitrary mic rate to 16 kHz mono.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    in_rate: u32,
    out_rate: u32,
    phase: f64,
    prev_sample: f32,
    has_prev: bool,
}

impl LinearResampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            phase: 0.0,
            prev_sample: 0.0,
            has_prev: false,
        }
    }

    pub fn push(&mut self, sample: f32, out: &mut Vec<f32>) {
        if self.in_rate == self.out_rate {
            out.push(sample.clamp(-1.0, 1.0));
            return;
        }
        if !self.has_prev {
            self.prev_sample = sample;
            self.has_prev = true;
            return;
        }

        let step = self.in_rate as f64 / self.out_rate as f64;
        while self.phase < 1.0 {
            let t = self.phase as f32;
            let interpolated = self.prev_sample + (sample - self.prev_sample) * t;
            out.push(interpolated.clamp(-1.0, 1.0));
            self.phase += step;
        }
        self.phase -= 1.0;
        self.prev_sample = sample;
    }
}

enum CaptureBackend {
    PwRecord {
        child: Child,
        reader: Option<JoinHandle<()>>,
    },
    Cpal {
        _stream: Stream,
    },
}

impl Drop for CaptureBackend {
    fn drop(&mut self) {
        if let Self::PwRecord { child, reader } = self {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(handle) = reader.take() {
                let _ = handle.join();
            }
        }
    }
}

/// Live microphone capture stream feeding 16 kHz mono `f32` samples into a shared buffer.
pub struct MicCapture {
    // Declared before `_aec_process` so `pw-record` stops before the managed AEC node exits.
    _backend: CaptureBackend,
    _aec_process: Option<ManagedAecProcess>,
    mic_info: MicInfo,
    aec_status: AecStatus,
    sample_buffer: Arc<Mutex<VecDeque<f32>>>,
}

impl MicCapture {
    /// Opens the preferred microphone (PipeWire AEC source if available or auto-launched,
    /// else default `cpal` input) and starts capturing 16 kHz mono PCM samples.
    pub fn start() -> Result<Self, String> {
        let mut aec_status = detect_pipewire_aec_status();
        let mut managed_aec = None;

        if !aec_status.is_active()
            && is_echo_cancel_module_present()
            && command_exists("pipewire")
        {
            match ManagedAecProcess::spawn() {
                Ok(proc_guard) => {
                    if let Some(source_name) = wait_for_aec_source(AEC_POLL_TIMEOUT) {
                        aec_status = AecStatus::Active { source_name };
                        managed_aec = Some(proc_guard);
                    } else if find_active_aec_source().is_some() {
                        aec_status = AecStatus::Active {
                            source_name: AEC_SOURCE_NODE_NAME.to_string(),
                        };
                        managed_aec = Some(proc_guard);
                    } else {
                        eprintln!(
                            "[rushknow-audio] noeud PipeWire AEC non détecté après démarrage, repli sur le micro standard"
                        );
                    }
                }
                Err(err) => {
                    eprintln!("[rushknow-audio] {err}");
                }
            }
        }

        let sample_buffer = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_BUFFERED_SAMPLES)));

        if let AecStatus::Active { ref source_name } = aec_status {
            if command_exists("pw-record") {
                match start_pw_record(source_name, Arc::clone(&sample_buffer)) {
                    Ok(backend) => {
                        return Ok(Self {
                            _backend: backend,
                            _aec_process: managed_aec,
                            mic_info: MicInfo {
                                name: source_name.clone(),
                                is_aec: true,
                                sample_rate: SAMPLE_RATE_HZ,
                                channels: 1,
                            },
                            aec_status,
                            sample_buffer,
                        });
                    }
                    Err(err) => {
                        eprintln!("[rushknow-audio] pw-record indisponible ({err}), repli sur cpal");
                    }
                }
            }
        }

        let (stream, mic_info) = start_cpal_capture(Arc::clone(&sample_buffer))?;
        Ok(Self {
            _backend: CaptureBackend::Cpal { _stream: stream },
            _aec_process: managed_aec,
            mic_info,
            aec_status,
            sample_buffer,
        })
    }

    pub fn mic_info(&self) -> &MicInfo {
        &self.mic_info
    }

    pub fn aec_status(&self) -> &AecStatus {
        &self.aec_status
    }

    pub fn sample_buffer(&self) -> Arc<Mutex<VecDeque<f32>>> {
        Arc::clone(&self.sample_buffer)
    }
}

fn push_samples_bounded(buffer: &Arc<Mutex<VecDeque<f32>>>, samples: &[f32]) {
    if samples.is_empty() {
        return;
    }
    if let Ok(mut buf) = buffer.lock() {
        let overflow = (buf.len() + samples.len()).saturating_sub(MAX_BUFFERED_SAMPLES);
        let to_drop = overflow.min(buf.len());
        if to_drop > 0 {
            buf.drain(..to_drop);
        }
        buf.extend(samples.iter().copied());
    }
}

fn start_pw_record(
    source_name: &str,
    sample_buffer: Arc<Mutex<VecDeque<f32>>>,
) -> Result<CaptureBackend, String> {
    let mut child = Command::new("pw-record")
        .arg("--raw")
        .arg(format!("--target={source_name}"))
        .arg(format!("--rate={SAMPLE_RATE_HZ}"))
        .arg("--channels=1")
        .arg("--format=f32")
        .arg("--latency=20ms")
        .arg("--media-role=Communication")
        .arg("-P")
        .arg(
            "{ application.name = \"rushknow\" node.name = \"rushknow-capture\" \
media.name = \"Rushknow Mic\" stream.restore-props = false }",
        )
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("Impossible de lancer pw-record : {err}"))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Sortie stdout de pw-record indisponible".to_string())?;

    let reader = thread::Builder::new()
        .name("rushknow-pw-record".to_string())
        .spawn(move || {
            let mut raw = [0u8; 4 * 256];
            let mut carry = Vec::with_capacity(4);
            let mut samples = Vec::with_capacity(256);

            loop {
                let read = match stdout.read(&mut raw) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };

                let mut combined = Vec::with_capacity(carry.len() + read);
                combined.extend_from_slice(&carry);
                combined.extend_from_slice(&raw[..read]);
                carry.clear();

                let usable = (combined.len() / 4) * 4;
                samples.clear();
                for chunk in combined[..usable].chunks_exact(4) {
                    let sample = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    samples.push(sample.clamp(-1.0, 1.0));
                }
                if usable < combined.len() {
                    carry.extend_from_slice(&combined[usable..]);
                }

                push_samples_bounded(&sample_buffer, &samples);
            }
        })
        .map_err(|err| format!("Impossible de créer le thread de lecture pw-record : {err}"))?;

    Ok(CaptureBackend::PwRecord {
        child,
        reader: Some(reader),
    })
}

fn start_cpal_capture(sample_buffer: Arc<Mutex<VecDeque<f32>>>) -> Result<(Stream, MicInfo), String> {
    let host = cpal::default_host();

    let (device, name, is_aec) = select_input_device(&host)?;
    let default_config = device
        .default_input_config()
        .map_err(|err| format!("Impossible de lire la configuration du micro : {err}"))?;

    let sample_rate = default_config.sample_rate().0;
    let channels = default_config.channels();
    let sample_format = default_config.sample_format();
    let config: StreamConfig = default_config.into();

    let err_fn = |err| {
        eprintln!("[rushknow-audio] erreur de capture micro : {err}");
    };

    let stream = match sample_format {
        SampleFormat::F32 => build_input_stream::<f32>(&device, &config, sample_buffer, err_fn),
        SampleFormat::I16 => build_input_stream::<i16>(&device, &config, sample_buffer, err_fn),
        SampleFormat::U16 => build_input_stream::<u16>(&device, &config, sample_buffer, err_fn),
        other => {
            return Err(format!("Format audio micro non pris en charge : {other:?}"));
        }
    }
    .map_err(|err| format!("Impossible de démarrer le flux micro : {err}"))?;

    stream
        .play()
        .map_err(|err| format!("Impossible d'activer la capture micro : {err}"))?;

    Ok((
        stream,
        MicInfo {
            name,
            is_aec,
            sample_rate,
            channels,
        },
    ))
}

fn select_input_device(host: &cpal::Host) -> Result<(Device, String, bool), String> {
    if let Ok(devices) = host.input_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                if is_aec_source_name(&name) {
                    return Ok((device, name, true));
                }
            }
        }
    }

    let device = host
        .default_input_device()
        .ok_or_else(|| "Aucun microphone par défaut détecté.".to_string())?;
    let name = device
        .name()
        .unwrap_or_else(|_| "Microphone par défaut".to_string());
    let is_aec = is_aec_source_name(&name);
    Ok((device, name, is_aec))
}

fn build_input_stream<T>(
    device: &Device,
    config: &StreamConfig,
    sample_buffer: Arc<Mutex<VecDeque<f32>>>,
    err_fn: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream, cpal::BuildStreamError>
where
    T: Sample + cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let channels = config.channels as usize;
    let in_rate = config.sample_rate.0;
    let mut resampler = LinearResampler::new(in_rate, SAMPLE_RATE_HZ);
    let mut scratch = Vec::with_capacity(512);

    device.build_input_stream(
        config,
        move |data: &[T], _| {
            scratch.clear();
            let ch = channels.max(1);
            for frame in data.chunks(ch) {
                let mut sum = 0.0f32;
                for &sample in frame {
                    sum += f32::from_sample(sample);
                }
                let mono = (sum / frame.len().max(1) as f32).clamp(-1.0, 1.0);
                resampler.push(mono, &mut scratch);
            }
            push_samples_bounded(&sample_buffer, &scratch);
        },
        err_fn,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_aec_source_names_and_ignores_monitors() {
        assert!(is_aec_source_name("echo-cancel-source"));
        assert!(is_aec_source_name("rushknow-aec-source"));
        assert!(is_aec_source_name("alsa_input.pipewire_echo_cancel"));
        assert!(is_aec_source_name("Rushknow_AEC_Mic"));
        assert!(!is_aec_source_name("echo-cancel-sink"));
        assert!(!is_aec_source_name("rushknow-aec-capture"));
        assert!(!is_aec_source_name("rushknow-aec-monitor"));
        assert!(!is_aec_source_name("echo-cancel-sink.monitor"));
        assert!(!is_aec_source_name(
            "alsa_input.pci-0000_00_1f.3.HiFi__Mic1__source"
        ));
    }

    #[test]
    fn parses_pw_cli_nodes_only_audio_source() {
        let sample = "\
\tid 73, type PipeWire:Interface:Node/3
 \t\tnode.name = \"echo-cancel-sink\"
 \t\tmedia.class = \"Stream/Input/Audio\"
\tid 96, type PipeWire:Interface:Node/3
 \t\tnode.name = \"rushknow-aec-capture\"
 \t\tmedia.class = \"Stream/Input/Audio\"
\tid 122, type PipeWire:Interface:Node/3
 \t\tnode.name = \"rushknow-aec-source\"
 \t\tmedia.class = \"Audio/Source\"
";
        assert_eq!(
            parse_pw_cli_nodes_for_aec(sample).as_deref(),
            Some("rushknow-aec-source")
        );

        let only_helpers = "\
\tid 73, type PipeWire:Interface:Node/3
 \t\tnode.name = \"echo-cancel-sink\"
 \t\tmedia.class = \"Stream/Input/Audio\"
";
        assert_eq!(parse_pw_cli_nodes_for_aec(only_helpers), None);
    }

    #[test]
    fn parses_pactl_short_sources_for_aec() {
        let sample = "\
24646\talsa_output.Speaker.monitor\tPipeWire\ts32le 2ch 48000Hz\tRUNNING
24647\talsa_input.Mic1\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED
24650\techo-cancel-source\tPipeWire\tfloat32le 1ch 48000Hz\tIDLE
";
        assert_eq!(
            parse_pactl_sources_for_aec(sample).as_deref(),
            Some("echo-cancel-source")
        );

        let no_aec = "24647\talsa_input.Mic1\tPipeWire\ts32le 2ch 48000Hz\tSUSPENDED\n";
        assert_eq!(parse_pactl_sources_for_aec(no_aec), None);
    }

    #[test]
    fn resampler_downsamples_48khz_to_16khz() {
        let mut resampler = LinearResampler::new(48_000, 16_000);
        let mut out = Vec::new();
        for _ in 0..480 {
            resampler.push(0.25, &mut out);
        }
        // ~160 samples expected (+/- 1 for boundary interpolation).
        assert!((158..=161).contains(&out.len()), "got {} samples", out.len());
        assert!(out.iter().all(|&s| (s - 0.25).abs() < 1e-4));
    }

    #[test]
    #[ignore = "live PipeWire AEC smoke test; run with --ignored"]
    fn live_pipewire_aec_capture_starts_reads_and_cleans_up() {
        let capture = MicCapture::start().expect("MicCapture::start failed");
        assert!(
            capture.aec_status().is_active(),
            "expected active AEC, got {:?}",
            capture.aec_status()
        );
        assert!(
            capture.mic_info().is_aec,
            "expected AEC mic, got {:?}",
            capture.mic_info()
        );
        assert_eq!(capture.mic_info().sample_rate, SAMPLE_RATE_HZ);
        assert_eq!(capture.mic_info().channels, 1);

        let buf = capture.sample_buffer();
        let start = Instant::now();
        let mut sample_count = 0usize;
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok(q) = buf.lock() {
                sample_count = q.len();
                if sample_count > 0 {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(sample_count > 0, "expected samples from pw-record");
        drop(capture);

        // Give PipeWire a brief moment to unregister the node.
        thread::sleep(Duration::from_millis(150));
        assert!(!aec_runtime_config_path().exists(), "temp config was not removed");
    }
}
