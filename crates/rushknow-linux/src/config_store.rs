use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use directories::BaseDirs;
use rushknow_core::config::AppConfig;

#[derive(Debug)]
pub enum ConfigError {
    NoConfigDir,
    Io(io::Error),
    Parse(toml::de::Error),
    Serialize(toml::ser::Error),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConfigError::NoConfigDir => {
                write!(f, "Impossible de déterminer le répertoire de configuration")
            }
            ConfigError::Io(err) => write!(f, "Erreur d'entrée/sortie : {err}"),
            ConfigError::Parse(err) => write!(f, "Erreur de lecture TOML : {err}"),
            ConfigError::Serialize(err) => write!(f, "Erreur d'écriture TOML : {err}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<io::Error> for ConfigError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<toml::de::Error> for ConfigError {
    fn from(value: toml::de::Error) -> Self {
        Self::Parse(value)
    }
}

impl From<toml::ser::Error> for ConfigError {
    fn from(value: toml::ser::Error) -> Self {
        Self::Serialize(value)
    }
}

pub fn default_config_path() -> Result<PathBuf, ConfigError> {
    let base_dirs = BaseDirs::new().ok_or(ConfigError::NoConfigDir)?;
    Ok(base_dirs.config_dir().join("rushknow").join("config.toml"))
}

pub fn load_config() -> AppConfig {
    let path = match default_config_path() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("rushknow: {err}, utilisation de la configuration par défaut");
            return AppConfig::default();
        }
    };

    match load_from_path(&path) {
        Ok(cfg) => cfg,
        Err(ConfigError::Io(err)) if err.kind() == io::ErrorKind::NotFound => AppConfig::default(),
        Err(err) => {
            eprintln!(
                "rushknow: impossible de charger {} ({err}), utilisation de la configuration par défaut",
                path.display()
            );
            AppConfig::default()
        }
    }
}

pub fn load_from_path(path: &Path) -> Result<AppConfig, ConfigError> {
    let raw = fs::read_to_string(path)?;
    let mut cfg: AppConfig = toml::from_str(&raw)?;
    cfg.focus = cfg.focus.normalized();
    Ok(cfg)
}

pub fn save_config(cfg: &AppConfig) -> Result<(), ConfigError> {
    let path = default_config_path()?;
    save_to_path(&path, cfg)
}

pub fn save_to_path(path: &Path, cfg: &AppConfig) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut normalized = cfg.clone();
    normalized.focus = normalized.focus.normalized();
    let raw = toml::to_string_pretty(&normalized)?;
    let tmp_path = path.with_extension("toml.tmp");
    fs::write(&tmp_path, raw)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rushknow_core::config::{
        DriftSensitivity, FocusConfig, FocusMode, OverlayEdge, OverlayPosition, TranscriptionConfig,
    };
    use rushknow_core::preset::Preset;

    #[test]
    fn roundtrip_config_toml() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-config-test-{}",
            std::process::id()
        ));
        let path = dir.join("config.toml");

        let cfg = AppConfig {
            preset: Preset::Strict,
            overlay_position: OverlayPosition {
                edge: OverlayEdge::Right,
                offset: 0.25,
            },
            preferred_mic: None,
            transcription: TranscriptionConfig {
                enabled: false,
                api_base_url: "http://127.0.0.1:9999/v1".to_string(),
                model: "custom/model".to_string(),
                api_key: Some("secret".to_string()),
                language: "en".to_string(),
                keyterms: "PipeWire, Rust".to_string(),
                output_dir: Some("~/notes".to_string()),
            },
            focus: FocusConfig {
                enabled: false,
                mode: FocusMode::Fixed,
                min_block_mins: 15,
                target_block_mins: 25,
                max_block_mins: 45,
                short_break_ratio: 0.25,
                short_break_min_mins: 4,
                short_break_max_mins: 12,
                fixed_short_break_mins: 6,
                long_break_mins: 20,
                blocks_before_long_break: 4,
                snooze_mins: 7,
                post_break_idle_mins: 8,
                drift_sensitivity: DriftSensitivity::Sensitive,
            },
        };

        save_to_path(&path, &cfg).expect("save should succeed");
        let loaded = load_from_path(&path).expect("load should succeed");

        assert_eq!(loaded.preset, Preset::Strict);
        assert_eq!(loaded.overlay_position.edge, OverlayEdge::Right);
        assert!((loaded.overlay_position.offset - 0.25).abs() < f64::EPSILON);
        assert_eq!(loaded.transcription, cfg.transcription);
        assert_eq!(loaded.focus, cfg.focus);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_config_without_transcription_uses_defaults() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-legacy-config-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("mkdir should succeed");
        let path = dir.join("config.toml");
        fs::write(
            &path,
            "preset = \"Souple\"\n\n[overlay_position]\nedge = \"Right\"\noffset = 0.5\n",
        )
        .expect("write should succeed");

        let loaded = load_from_path(&path).expect("load should succeed");
        assert_eq!(loaded.preset, Preset::Souple);
        assert_eq!(loaded.transcription, TranscriptionConfig::default());
        assert_eq!(loaded.transcription.language, "fr");
        assert_eq!(loaded.transcription.normalized_language(), Some("fr"));
        assert_eq!(loaded.focus, FocusConfig::default());
        assert!(loaded.focus.enabled);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_detect_language_roundtrips_through_toml() {
        let dir = std::env::temp_dir().join(format!(
            "rushknow-autolang-config-test-{}",
            std::process::id()
        ));
        let path = dir.join("config.toml");

        let cfg = AppConfig {
            transcription: TranscriptionConfig {
                language: String::new(),
                ..TranscriptionConfig::default()
            },
            ..AppConfig::default()
        };

        save_to_path(&path, &cfg).expect("save should succeed");
        let raw = fs::read_to_string(&path).expect("read should succeed");
        assert!(raw.contains("language = \"\""));

        let loaded = load_from_path(&path).expect("load should succeed");
        assert_eq!(loaded.transcription.language, "");
        assert_eq!(loaded.transcription.normalized_language(), None);

        let _ = fs::remove_dir_all(&dir);
    }
}
