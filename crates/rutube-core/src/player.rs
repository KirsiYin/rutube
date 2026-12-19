use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::models::SponsorSegment;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlaybackStatus {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerSnapshot {
    pub status: PlaybackStatus,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub buffered_secs: f64,
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub video_width: u32,
    pub video_height: u32,
    pub subtitle_enabled: bool,
    pub active_subtitle_index: Option<usize>,
    pub last_skipped_segment: Option<SponsorSegment>,
}

impl Default for PlayerSnapshot {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Idle,
            position_secs: 0.0,
            duration_secs: 0.0,
            buffered_secs: 0.0,
            volume: 0.85,
            muted: false,
            speed: 1.0,
            video_width: 0,
            video_height: 0,
            subtitle_enabled: false,
            active_subtitle_index: None,
            last_skipped_segment: None,
        }
    }
}

/// Pixel layout stored inside [`VideoFrame::pixels`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoPixelFormat {
    /// Tightly-packed `BGRA8` pixels (`width * height * 4` bytes).
    #[default]
    Bgra,
    /// Tightly-packed full-range 2-plane `NV12` (`width * height * 3 / 2` bytes:
    /// Y plane `width * height` followed by interleaved UV plane `width * (height / 2)`).
    Nv12,
}

/// A rendered frame buffer produced by `libmpv` for GPUI consumption.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: VideoPixelFormat,
    /// Tightly-packed pixel buffer matching `format`.
    pub pixels: Arc<Vec<u8>>,
    /// Monotonically increasing generation ID so UI only re-uploads on fresh frames.
    pub generation: u64,
}

#[derive(Debug, Clone)]
pub enum PlayerCommand {
    Load {
        video_url: String,
        audio_url: Option<String>,
        subtitle_urls: Vec<String>,
        http_headers: Vec<(String, String)>,
        start_secs: f64,
        sponsor_segments: Vec<SponsorSegment>,
        sponsorblock_enabled: bool,
    },
    Play,
    Pause,
    TogglePause,
    SeekAbsolute(f64),
    SeekRelative(f64),
    SetVolume(f64),
    SetMuted(bool),
    SetSpeed(f64),
    SetSubtitleTrack(Option<usize>),
    SetSponsorBlock {
        enabled: bool,
        segments: Vec<SponsorSegment>,
    },
    Resize(u32, u32),
    Stop,
    Shutdown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_snapshot_and_status_defaults() {
        assert_eq!(PlaybackStatus::default(), PlaybackStatus::Idle);

        let snap = PlayerSnapshot::default();
        assert_eq!(snap.status, PlaybackStatus::Idle);
        assert!((snap.position_secs - 0.0).abs() < f64::EPSILON);
        assert!((snap.duration_secs - 0.0).abs() < f64::EPSILON);
        assert!((snap.buffered_secs - 0.0).abs() < f64::EPSILON);
        assert!((snap.volume - 0.85).abs() < f64::EPSILON);
        assert!(!snap.muted);
        assert!((snap.speed - 1.0).abs() < f64::EPSILON);
        assert_eq!(snap.video_width, 0);
        assert_eq!(snap.video_height, 0);
        assert!(!snap.subtitle_enabled);
        assert!(snap.active_subtitle_index.is_none());
        assert!(snap.last_skipped_segment.is_none());
    }
}
