use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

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

const AEC_SETUP_HINT: &str = "Pour activer l'annulation d'écho PipeWire, créez \
~/.config/pipewire/pipewire.conf.d/echo-cancel.conf avec libpipewire-module-echo-cancel \
puis lancez : systemctl --user restart pipewire";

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

/// Returns true if a device/source name looks like a PipeWire/Pulse echo-cancelled mic.
pub fn is_aec_source_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.ends_with(".monitor")
        && (lower.contains("echo-cancel")
            || lower.contains("echo_cancel")
            || lower.contains("echocancel")
            || lower.contains("aec"))
}

/// Inspects PipeWire/PulseAudio sources to report whether native AEC is active.
pub fn detect_pipewire_aec_status() -> AecStatus {
    if let Some(source_name) = find_aec_source_via_pactl() {
        return AecStatus::Active { source_name };
    }
    if let Some(source_name) = find_aec_source_via_pw_cli() {
        return AecStatus::Active { source_name };
    }

    let module_present = ECHO_CANCEL_MODULE_PATHS
        .iter()
        .any(|path| Path::new(path).exists());

    if module_present {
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
    for line in stdout.lines() {
        // Format: <index>\t<name>\t<driver>\t<spec>\t<state>
        if let Some(name) = line.split_whitespace().nth(1) {
            if is_aec_source_name(name) {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn find_aec_source_via_pw_cli() -> Option<String> {
    let output = Command::new("pw-cli").args(["ls", "Node"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("node.name = ") {
            let name = rest.trim_matches('"');
            if is_aec_source_name(name) {
                return Some(name.to_string());
            }
        }
    }
    None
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

/// Live microphone capture stream feeding 16 kHz mono `f32` samples into a shared buffer.
pub struct MicCapture {
    _stream: Stream,
    mic_info: MicInfo,
    aec_status: AecStatus,
    sample_buffer: Arc<Mutex<VecDeque<f32>>>,
}

impl MicCapture {
    /// Opens the preferred microphone (PipeWire AEC source if available, else default input)
    /// and starts capturing 16 kHz mono PCM samples into a shared queue.
    pub fn start() -> Result<Self, String> {
        let aec_status = detect_pipewire_aec_status();
        let host = cpal::default_host();

        let (device, name, is_aec) = select_input_device(&host)?;
        let default_config = device
            .default_input_config()
            .map_err(|err| format!("Impossible de lire la configuration du micro : {err}"))?;

        let sample_rate = default_config.sample_rate().0;
        let channels = default_config.channels();
        let sample_format = default_config.sample_format();
        let config: StreamConfig = default_config.into();

        let sample_buffer = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_BUFFERED_SAMPLES)));
        let buffer_clone = Arc::clone(&sample_buffer);

        let err_fn = |err| {
            eprintln!("[rushknow-audio] erreur de capture micro : {err}");
        };

        let stream = match sample_format {
            SampleFormat::F32 => build_input_stream::<f32>(&device, &config, buffer_clone, err_fn),
            SampleFormat::I16 => build_input_stream::<i16>(&device, &config, buffer_clone, err_fn),
            SampleFormat::U16 => build_input_stream::<u16>(&device, &config, buffer_clone, err_fn),
            other => {
                return Err(format!("Format audio micro non pris en charge : {other:?}"));
            }
        }
        .map_err(|err| format!("Impossible de démarrer le flux micro : {err}"))?;

        stream
            .play()
            .map_err(|err| format!("Impossible d'activer la capture micro : {err}"))?;

        Ok(Self {
            _stream: stream,
            mic_info: MicInfo {
                name,
                is_aec,
                sample_rate,
                channels,
            },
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

            if scratch.is_empty() {
                return;
            }
            if let Ok(mut buf) = sample_buffer.lock() {
                let overflow = (buf.len() + scratch.len()).saturating_sub(MAX_BUFFERED_SAMPLES);
                let to_drop = overflow.min(buf.len());
                if to_drop > 0 {
                    buf.drain(..to_drop);
                }
                buf.extend(scratch.iter().copied());
            }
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
        assert!(is_aec_source_name("alsa_input.pipewire_echo_cancel"));
        assert!(is_aec_source_name("Rushknow_AEC_Mic"));
        assert!(!is_aec_source_name("echo-cancel-sink.monitor"));
        assert!(!is_aec_source_name(
            "alsa_input.pci-0000_00_1f.3.HiFi__Mic1__source"
        ));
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
}
