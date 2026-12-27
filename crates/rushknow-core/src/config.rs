use serde::{Deserialize, Serialize};

use crate::preset::Preset;

/// Screen edge where the overlay is anchored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverlayEdge {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

/// Overlay anchor position along a screen edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OverlayPosition {
    pub edge: OverlayEdge,
    /// Normalized position along the edge (`0.0` start, `0.5` center, `1.0` end).
    pub offset: f64,
}

impl Default for OverlayPosition {
    fn default() -> Self {
        Self {
            edge: OverlayEdge::Left,
            offset: 0.5,
        }
    }
}

impl OverlayPosition {
    /// Returns the offset clamped to the valid range `0.0..=1.0`.
    pub fn clamped_offset(self) -> f64 {
        self.offset.clamp(0.0, 1.0)
    }
}

/// Persistent application configuration shared across platforms.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub preset: Preset,
    #[serde(default)]
    pub overlay_position: OverlayPosition,
    #[serde(default)]
    pub preferred_mic: Option<String>,
}
