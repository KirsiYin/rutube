pub mod error;
pub mod format;
pub mod models;
pub mod player;
pub mod traits;

pub use error::{CoreError, Result};
pub use format::{format_compact_count, format_duration, format_timecode, format_views};
pub use models::{
    AppSettings, AudioStream, ChannelDetails, ChannelId, ChannelSummary, Chapter, CookieBrowser,
    DeviceLoginChallenge, DownloadMode, DownloadProgress, HomeFeedChip, HomeFeedPage, OAuthTokens,
    Playlist, PlaylistItem, ResolvedMedia, SearchFilter, SearchResultPage, SponsorCategory,
    SponsorSegment, StreamQuality, Subscription, SubtitleTrack, TvOAuthSession, VideoDetails,
    VideoId, VideoRating, VideoStream, VideoSummary, WatchHistoryEntry, YouTubeAccountProfile,
    YouTubePlaylistSummary,
};
pub use player::{PlaybackStatus, PlayerCommand, PlayerSnapshot, VideoFrame, VideoPixelFormat};
pub use traits::{
    DownloadProgressCallback, SponsorBlockProvider, StreamResolver, YouTubeCatalog,
    YouTubeSyncProvider,
};

/// Returns `true` when `val` represents an enabled boolean environment flag
/// (non-empty and not `"0"`, `"false"`, `"no"`, or `"off"`, case-insensitive).
pub fn is_truthy_env_value(val: &str) -> bool {
    let trimmed = val.trim();
    !trimmed.is_empty()
        && !matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
}

/// Returns `true` when environment variable `name` is set to a truthy value.
pub fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| is_truthy_env_value(&v))
}
