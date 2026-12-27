use std::time::Duration;

use rushknow_core::config::TranscriptionConfig;

const MULTIPART_BOUNDARY: &str = "----RushknowSttBoundary7f3a9c";

fn build_agent(total_timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(total_timeout)
        .build()
}

fn push_text_field(body: &mut Vec<u8>, name: &str, value: &str) {
    body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
    );
    body.extend_from_slice(value.as_bytes());
    body.extend_from_slice(b"\r\n");
}

fn push_file_field(body: &mut Vec<u8>, name: &str, filename: &str, content_type: &str, data: &[u8]) {
    body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\n\
             Content-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

fn build_multipart_body(
    wav_bytes: &[u8],
    cfg: &TranscriptionConfig,
    previous_tail: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    push_text_field(&mut body, "model", cfg.model.trim());
    push_text_field(&mut body, "response_format", "json");

    if let Some(lang) = cfg.normalized_language() {
        push_text_field(&mut body, "language", lang);
    }

    let keyterms = cfg.keyterms_joined();
    let tail = previous_tail.map(str::trim).filter(|s| !s.is_empty());

    if cfg.is_local_endpoint() {
        if let Some(hw) = keyterms.as_deref() {
            push_text_field(&mut body, "hotwords", hw);
        }
        if let Some(p) = tail {
            push_text_field(&mut body, "prompt", p);
        }
    } else {
        let combined = match (keyterms.as_deref(), tail) {
            (Some(hw), Some(p)) => Some(format!("{hw}. {p}")),
            (Some(hw), None) => Some(hw.to_string()),
            (None, Some(p)) => Some(p.to_string()),
            (None, None) => None,
        };
        if let Some(p) = combined.as_deref() {
            push_text_field(&mut body, "prompt", p);
        }
    }

    push_file_field(&mut body, "file", "segment.wav", "audio/wav", wav_bytes);
    body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
    body
}

fn short_snippet(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 160 {
        trimmed.to_string()
    } else {
        let cut: String = trimmed.chars().take(160).collect();
        format!("{cut}...")
    }
}

fn apply_auth_header(req: ureq::Request, cfg: &TranscriptionConfig) -> ureq::Request {
    match cfg.normalized_api_key() {
        Some(key) => req.set("Authorization", &format!("Bearer {key}")),
        None => req,
    }
}

fn format_ureq_error(err: ureq::Error, context: &str) -> String {
    match err {
        ureq::Error::Status(code, resp) => {
            let detail = short_snippet(&resp.into_string().unwrap_or_default());
            if detail.is_empty() {
                format!("Erreur serveur STT ({context}, HTTP {code})")
            } else {
                format!("Erreur serveur STT ({context}, HTTP {code}) : {detail}")
            }
        }
        ureq::Error::Transport(err) => {
            format!("Serveur STT inaccessible ({context}) : {err}")
        }
    }
}

/// Sends a mono 16-bit PCM WAV buffer to the configured OpenAI-compatible `/audio/transcriptions` endpoint.
pub fn transcribe_wav(
    wav_bytes: &[u8],
    cfg: &TranscriptionConfig,
    previous_tail: Option<&str>,
) -> Result<String, String> {
    if !cfg.is_ready() {
        return Err("Configuration de transcription incomplète (URL ou modèle manquant).".to_string());
    }

    let endpoint = cfg.transcriptions_endpoint();
    let body = build_multipart_body(wav_bytes, cfg, previous_tail);
    let content_type = format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}");

    let agent = build_agent(Duration::from_secs(60));
    let req = apply_auth_header(
        agent.post(&endpoint).set("Content-Type", &content_type),
        cfg,
    );

    match req.send_bytes(&body) {
        Ok(resp) => {
            let raw = resp
                .into_string()
                .map_err(|err| format!("Réponse STT illisible : {err}"))?;
            if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(text) = json.get("text").and_then(|v| v.as_str()) {
                    return Ok(text.trim().to_string());
                }
            }
            Ok(raw.trim().to_string())
        }
        Err(err) => Err(format_ureq_error(err, &endpoint)),
    }
}

/// Checks reachability of the configured OpenAI-compatible server via `GET /models`.
pub fn check_server_connection(cfg: &TranscriptionConfig) -> Result<String, String> {
    let base = cfg.normalized_base_url();
    if base.is_empty() {
        return Err("URL du serveur STT vide.".to_string());
    }
    let endpoint = cfg.models_endpoint();
    let agent = build_agent(Duration::from_secs(3));
    let req = apply_auth_header(agent.get(&endpoint), cfg);

    match req.call() {
        Ok(resp) => {
            let raw = resp.into_string().unwrap_or_default();
            let target_model = cfg.model.trim();
            if !target_model.is_empty() {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
                    if let Some(items) = json.get("data").and_then(|v| v.as_array()) {
                        let found = items.iter().any(|item| {
                            item.get("id").and_then(|v| v.as_str()) == Some(target_model)
                        });
                        if found {
                            return Ok("Serveur accessible (modèle prêt)".to_string());
                        }
                        return Ok("Serveur accessible (modèle non listé)".to_string());
                    }
                }
            }
            Ok("Serveur accessible".to_string())
        }
        Err(err) => Err(format_ureq_error(err, &endpoint)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;
    use std::thread;

    use rushknow_core::transcript::encode_wav_pcm16;

    use crate::audio::capture::LinearResampler;

    fn read_http_request(mut stream: std::net::TcpStream) -> (String, String, Vec<u8>) {
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("timeout");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = stream.read(&mut chunk).expect("read request");
            if n == 0 {
                break None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break Some(pos + 4);
            }
        }
        .expect("header end");

        let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length = headers
            .lines()
            .find_map(|line| {
                let lower = line.to_ascii_lowercase();
                lower
                    .strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);

        while buf.len() < header_end + content_length {
            let n = stream.read(&mut chunk).expect("read body");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }

        let body = buf[header_end..].to_vec();
        let first_line = headers.lines().next().unwrap_or("").to_string();
        (first_line, headers, body)
    }

    #[test]
    fn sends_local_multipart_with_hotwords_prompt_and_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let req = read_http_request(stream.try_clone().expect("clone"));
            let body = r#"{"text":"Bonjour le monde"}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write response");
            req
        });

        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url: format!("http://{addr}/v1"),
            model: "test-model".to_string(),
            api_key: Some("secret-key".to_string()),
            language: "fr".to_string(),
            keyterms: "PipeWire, Rushknow".to_string(),
            output_dir: None,
        };
        let wav = encode_wav_pcm16(&[0.0, 0.2, -0.2], 16_000);
        let text = transcribe_wav(&wav, &cfg, Some("Contexte précédent"))
            .expect("transcription should succeed");
        assert_eq!(text, "Bonjour le monde");

        let (first_line, headers, body) = server.join().expect("server thread");
        assert!(first_line.starts_with("POST /v1/audio/transcriptions "));
        assert!(headers
            .to_ascii_lowercase()
            .contains("authorization: bearer secret-key"));
        let body_str = String::from_utf8_lossy(&body);
        assert!(body_str.contains("name=\"model\"\r\n\r\ntest-model"));
        assert!(body_str.contains("name=\"language\"\r\n\r\nfr"));
        assert!(body_str.contains("name=\"hotwords\"\r\n\r\nPipeWire, Rushknow"));
        assert!(body_str.contains("name=\"prompt\"\r\n\r\nContexte précédent"));
        assert!(body_str.contains("filename=\"segment.wav\""));
    }

    #[test]
    fn formats_http_500_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let _ = read_http_request(stream.try_clone().expect("clone"));
            let body = "model crashed";
            let resp = format!(
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write response");
        });

        let cfg = TranscriptionConfig {
            enabled: true,
            api_base_url: format!("http://{addr}/v1"),
            model: "test-model".to_string(),
            ..Default::default()
        };
        let err = transcribe_wav(b"RIFF", &cfg, None).expect_err("should fail with 500");
        server.join().expect("server thread");
        assert!(err.contains("HTTP 500"));
        assert!(err.contains("model crashed"));
    }

    #[test]
    #[ignore = "requires local Speaches on 127.0.0.1:8090"]
    fn live_speaches_transcription_of_embedded_nudge() {
        use rodio::Source;

        let ogg_bytes: &'static [u8] = include_bytes!("../../assets/nudges/gentle_01.ogg");
        let decoder = rodio::Decoder::new(Cursor::new(ogg_bytes)).expect("decode ogg");
        let sample_rate = decoder.sample_rate();
        let channels = decoder.channels() as usize;

        let mut resampler = LinearResampler::new(sample_rate, 16_000);
        let raw_samples: Vec<f32> = decoder.convert_samples::<f32>().collect();
        let mut mono_16k = Vec::new();
        for frame in raw_samples.chunks(channels.max(1)) {
            let sum: f32 = frame.iter().copied().sum();
            let mono = (sum / frame.len().max(1) as f32).clamp(-1.0, 1.0);
            resampler.push(mono, &mut mono_16k);
        }

        let wav = encode_wav_pcm16(&mono_16k, 16_000);
        let cfg = TranscriptionConfig::default();
        let text = transcribe_wav(&wav, &cfg, None).expect("live Speaches transcription failed");
        println!("Live Speaches transcript: {text}");
        assert!(!text.trim().is_empty(), "expected non-empty French transcript");
    }
}
