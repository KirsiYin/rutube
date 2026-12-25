use std::fmt;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::{CoreError, Result};

/// A validated 11-character `YouTube` video identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VideoId(String);

impl VideoId {
    /// Parses either a raw 11-character video ID or any standard `YouTube` video URL.
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if Self::is_valid_raw(trimmed) {
            return Ok(Self(trimmed.to_owned()));
        }

        if let Ok(url) = Url::parse(trimmed)
            && let Some(id) = Self::extract_from_url(&url)
            && Self::is_valid_raw(&id)
        {
            return Ok(Self(id));
        }

        Err(CoreError::InvalidVideoId(trimmed.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn watch_url(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.0)
    }

    pub fn default_thumbnail_url(&self) -> String {
        format!("https://i.ytimg.com/vi/{}/hqdefault.jpg", self.0)
    }

    fn is_valid_raw(candidate: &str) -> bool {
        candidate.len() == 11
            && candidate
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    fn extract_from_url(url: &Url) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        if host == "youtu.be" || host.ends_with(".youtu.be") {
            let seg = url.path_segments()?.next()?;
            return (!seg.is_empty()).then(|| seg.to_owned());
        }

        if host.contains("youtube.com") || host.contains("youtube-nocookie.com") {
            if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
                return Some(v.into_owned());
            }
            let segments: Vec<&str> = url.path_segments()?.collect();
            if segments.len() >= 2
                && matches!(segments[0], "shorts" | "embed" | "live" | "v")
            {
                return Some(segments[1].to_owned());
            }
        }
        None
    }
}

impl fmt::Display for VideoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A `YouTube` channel identifier (either `UC...` ID or `@handle`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChannelId(String);

impl ChannelId {
    pub fn new(raw: impl Into<String>) -> Result<Self> {
        let trimmed = raw.into().trim().to_owned();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidChannelId(trimmed));
        }
        Ok(Self(trimmed))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoSummary {
    pub id: VideoId,
    pub title: String,
    pub channel_name: String,
    pub channel_id: Option<ChannelId>,
    pub channel_avatar_url: Option<String>,
    pub thumbnail_url: String,
    pub duration_secs: Option<u64>,
    pub view_count: Option<u64>,
    pub published_text: Option<String>,
    pub is_live: bool,
    pub is_short: bool,
    #[serde(default)]
    pub is_members_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    pub start_secs: f64,
    pub end_secs: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoDetails {
    pub summary: VideoSummary,
    pub description: String,
    pub like_count: Option<u64>,
    pub subscriber_count_text: Option<String>,
    pub chapters: Vec<Chapter>,
    pub related: Vec<VideoSummary>,
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDetails {
    pub id: ChannelId,
    pub name: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub banner_url: Option<String>,
    pub subscriber_count_text: Option<String>,
    pub description: String,
    pub videos: Vec<VideoSummary>,
}

/// Optional `YouTube` search filter chip applied to `/search` requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SearchFilter {
    #[default]
    All,
    Live,
    Today,
    ThisWeek,
    UploadDate,
}

impl SearchFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Live,
        Self::Today,
        Self::ThisWeek,
        Self::UploadDate,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Live => "Live",
            Self::Today => "Today",
            Self::ThisWeek => "This Week",
            Self::UploadDate => "Newest",
        }
    }

    /// `InnerTube` `/search` `params` filter token (`None` for default relevance).
    pub const fn yt_params(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Live => Some("EgJAAQ=="),
            Self::Today => Some("EgIIAg=="),
            Self::ThisWeek => Some("EgIIAw=="),
            Self::UploadDate => Some("CAI="),
        }
    }
}

/// Compact channel card returned in `YouTube` search results (`channelRenderer`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    pub id: ChannelId,
    pub name: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
    pub subscriber_count_text: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultPage {
    pub query: String,
    #[serde(default)]
    pub channels: Vec<ChannelSummary>,
    pub items: Vec<VideoSummary>,
    pub continuation: Option<String>,
}

/// A personalized topic filter chip shown above the `YouTube` Home feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeFeedChip {
    pub label: String,
    pub continuation: Option<String>,
    pub selected: bool,
}

/// A paginated slice of the `YouTube` Home feed with optional continuation token and topic chips.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HomeFeedPage {
    pub items: Vec<VideoSummary>,
    pub continuation: Option<String>,
    pub chips: Vec<HomeFeedChip>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum StreamQuality {
    Auto,
    P2160,
    P1440,
    #[default]
    P1080,
    P720,
    P480,
    P360,
    AudioOnly,
}

impl StreamQuality {
    pub const ALL: [Self; 8] = [
        Self::Auto,
        Self::P2160,
        Self::P1440,
        Self::P1080,
        Self::P720,
        Self::P480,
        Self::P360,
        Self::AudioOnly,
    ];

    const SPECS: [(Self, Option<u32>, &'static str); 8] = [
        (Self::Auto, Some(1080), "Auto (1080p)"),
        (Self::P2160, Some(2160), "2160p (4K)"),
        (Self::P1440, Some(1440), "1440p (2K)"),
        (Self::P1080, Some(1080), "1080p HD"),
        (Self::P720, Some(720), "720p HD"),
        (Self::P480, Some(480), "480p"),
        (Self::P360, Some(360), "360p"),
        (Self::AudioOnly, None, "Audio Only"),
    ];

    pub fn max_height(self) -> Option<u32> {
        Self::SPECS[self as usize].1
    }

    pub fn label(self) -> &'static str {
        Self::SPECS[self as usize].2
    }

    pub fn from_height(height: u32) -> Self {
        match height {
            2160.. => Self::P2160,
            1440..=2159 => Self::P1440,
            1080..=1439 => Self::P1080,
            720..=1079 => Self::P720,
            480..=719 => Self::P480,
            _ => Self::P360,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStream {
    pub url: String,
    pub height: u32,
    pub width: Option<u32>,
    pub fps: Option<u32>,
    pub codec: String,
    pub bitrate_kbps: Option<u32>,
    pub has_audio: bool,
    pub ext: String,
    pub format_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStream {
    pub url: String,
    pub codec: String,
    pub bitrate_kbps: Option<u32>,
    pub language: Option<String>,
    pub ext: String,
    pub format_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub language_code: String,
    pub label: String,
    pub url: String,
    pub is_auto_generated: bool,
    pub ext: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedMedia {
    pub video_id: VideoId,
    pub title: String,
    pub channel_name: String,
    pub duration_secs: Option<f64>,
    pub thumbnail_url: Option<String>,
    pub video_streams: Vec<VideoStream>,
    pub audio_streams: Vec<AudioStream>,
    pub subtitles: Vec<SubtitleTrack>,
    pub chapters: Vec<Chapter>,
    pub http_headers: Vec<(String, String)>,
}

impl ResolvedMedia {
    /// Selects the optimal (video, audio) stream pair for the desired quality.
    ///
    /// - For `AudioOnly`, returns `(None, Some(best_audio))`.
    /// - Otherwise picks the highest video stream at or below `max_height` (falling back
    ///   to the lowest available if all streams exceed `max_height`), preferring H.264/VP9
    ///   for hardware decoding efficiency on macOS, and pairs it with the best audio stream
    ///   when the video stream is adaptive (video-only).
    pub fn select_streams(
        &self,
        quality: StreamQuality,
    ) -> Option<(Option<&VideoStream>, Option<&AudioStream>)> {
        let best_audio = self.best_audio_stream();

        if quality == StreamQuality::AudioOnly {
            return best_audio.map(|a| (None, Some(a)));
        }

        let target_height = quality.max_height().unwrap_or(1080);

        let video = self
            .video_streams
            .iter()
            .filter(|s| s.height <= target_height)
            .max_by_key(|s| Self::video_rank(s))
            .or_else(|| {
                self.video_streams
                    .iter()
                    .min_by_key(|s| (s.height, std::cmp::Reverse(s.bitrate_kbps.unwrap_or(0))))
            });

        match video {
            Some(v) if v.has_audio => Some((Some(v), None)),
            Some(v) => Some((Some(v), best_audio)),
            None => best_audio.map(|a| (None, Some(a))),
        }
    }

    pub fn best_audio_stream(&self) -> Option<&AudioStream> {
        self.audio_streams.iter().max_by_key(|a| {
            let non_tvhtml5 = u8::from(!Self::is_tvhtml5_url(&a.url));
            let hls_pref = u8::from(Self::is_hls_url(&a.url));
            let codec_bonus: u32 = if a.codec.contains("opus") {
                25
            } else if a.codec.starts_with("mp4a") || a.codec.contains("aac") {
                20
            } else {
                0
            };
            (
                non_tvhtml5,
                hls_pref,
                a.bitrate_kbps.unwrap_or(0) + codec_bonus,
                a.bitrate_kbps.unwrap_or(0),
            )
        })
    }

    /// Returns distinct available heights sorted descending.
    pub fn available_qualities(&self) -> Vec<StreamQuality> {
        let mut qualities: Vec<StreamQuality> = self
            .video_streams
            .iter()
            .map(|v| StreamQuality::from_height(v.height))
            .collect();
        qualities.sort_by_key(|q| std::cmp::Reverse(q.max_height().unwrap_or(0)));
        qualities.dedup();
        if !self.audio_streams.is_empty() {
            qualities.push(StreamQuality::AudioOnly);
        }
        qualities
    }

    fn is_hls_url(url: &str) -> bool {
        url.contains(".m3u8") || url.contains("/manifest/hls_")
    }

    fn is_tvhtml5_url(url: &str) -> bool {
        url.contains("c=TVHTML5")
    }

    fn video_rank(s: &VideoStream) -> (u8, u32, u8, u8, u32, u32) {
        // Deprioritize YouTube `c=TVHTML5` direct HTTPS URLs (which frequently return
        // HTTP 403 when opened by libmpv without a PO Token) behind playable HLS/web streams.
        let non_tvhtml5 = u8::from(!Self::is_tvhtml5_url(&s.url));
        let hls_pref = u8::from(Self::is_hls_url(&s.url));
        // Prefer H.264/VP9/AV1 (VideoToolbox decodes H.264/VP9/AV1 efficiently on Apple Silicon)
        let codec_pref = if s.codec.starts_with("avc1") || s.codec.contains("h264") {
            3
        } else if s.codec.starts_with("vp9") || s.codec.starts_with("vp09") {
            2
        } else {
            u8::from(s.codec.starts_with("av01"))
        };
        (
            non_tvhtml5,
            s.height,
            hls_pref,
            codec_pref,
            s.fps.unwrap_or(30),
            s.bitrate_kbps.unwrap_or(0),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SponsorCategory {
    Sponsor,
    SelfPromo,
    Interaction,
    Intro,
    Outro,
    Preview,
    Filler,
    MusicOfftopic,
}

impl SponsorCategory {
    pub const ALL: [Self; 8] = [
        Self::Sponsor,
        Self::SelfPromo,
        Self::Interaction,
        Self::Intro,
        Self::Outro,
        Self::Preview,
        Self::Filler,
        Self::MusicOfftopic,
    ];

    const SPECS: [(Self, &'static str, &'static str, u32); 8] = [
        (Self::Sponsor, "sponsor", "Sponsor", 0x00_d4_00),
        (
            Self::SelfPromo,
            "selfpromo",
            "Unpaid / Self Promotion",
            0xff_ff_00,
        ),
        (
            Self::Interaction,
            "interaction",
            "Interaction Reminder",
            0xcc_00_ff,
        ),
        (Self::Intro, "intro", "Intermission / Intro", 0x00_ff_ff),
        (Self::Outro, "outro", "Endcards / Credits", 0x02_02_ed),
        (Self::Preview, "preview", "Preview / Recap", 0x00_8f_d6),
        (Self::Filler, "filler", "Filler Tangent", 0x73_00_ff),
        (
            Self::MusicOfftopic,
            "music_offtopic",
            "Non-Music Section",
            0xff_99_00,
        ),
    ];

    pub fn api_name(self) -> &'static str {
        Self::SPECS[self as usize].1
    }

    pub fn from_api_name(name: &str) -> Option<Self> {
        Self::SPECS.iter().find(|spec| spec.1 == name).map(|spec| spec.0)
    }

    pub fn label(self) -> &'static str {
        Self::SPECS[self as usize].2
    }

    pub fn color_hex(self) -> u32 {
        Self::SPECS[self as usize].3
    }

    pub fn default_enabled() -> Vec<Self> {
        vec![Self::Sponsor, Self::SelfPromo, Self::Interaction, Self::Intro, Self::Outro]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SponsorSegment {
    pub uuid: String,
    pub category: SponsorCategory,
    pub start_secs: f64,
    pub end_secs: f64,
    pub video_duration_secs: Option<f64>,
}

impl SponsorSegment {
    pub fn contains(&self, position_secs: f64) -> bool {
        position_secs >= self.start_secs && position_secs < self.end_secs - 0.15
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subscription {
    pub channel_id: ChannelId,
    pub channel_name: String,
    pub avatar_url: Option<String>,
    pub subscribed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchHistoryEntry {
    pub video_id: VideoId,
    pub title: String,
    pub channel_name: String,
    pub channel_id: Option<ChannelId>,
    pub thumbnail_url: String,
    pub duration_secs: Option<u64>,
    pub resume_secs: f64,
    pub watched_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub item_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistItem {
    pub playlist_id: i64,
    pub video: VideoSummary,
    pub added_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CookieBrowser {
    #[default]
    None,
    Chrome,
    Brave,
    Firefox,
    Edge,
    Safari,
    CustomFile,
}

impl CookieBrowser {
    pub const ALL: [Self; 7] = [
        Self::None,
        Self::Chrome,
        Self::Brave,
        Self::Firefox,
        Self::Edge,
        Self::Safari,
        Self::CustomFile,
    ];

    const SPECS: [(Self, &'static str, Option<&'static str>); 7] = [
        (Self::None, "Off", None),
        (Self::Chrome, "Chrome", Some("chrome")),
        (Self::Brave, "Brave", Some("brave")),
        (Self::Firefox, "Firefox", Some("firefox")),
        (Self::Edge, "Edge", Some("edge")),
        (Self::Safari, "Safari", Some("safari")),
        (Self::CustomFile, "cookies.txt", None),
    ];

    pub fn label(self) -> &'static str {
        Self::SPECS[self as usize].1
    }

    /// Returns the browser identifier accepted by `yt-dlp --cookies-from-browser`.
    pub fn yt_dlp_arg(self) -> Option<&'static str> {
        Self::SPECS[self as usize].2
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoRating {
    Like,
    Dislike,
    None,
}

impl VideoRating {
    pub fn api_str(self) -> &'static str {
        match self {
            Self::Like => "like",
            Self::Dislike => "dislike",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YouTubeAccountProfile {
    pub channel_id: Option<ChannelId>,
    pub display_name: String,
    pub handle: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct YouTubePlaylistSummary {
    pub id: String,
    pub title: String,
    pub item_count: usize,
    pub thumbnail_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_unix: i64,
}

impl OAuthTokens {
    pub fn is_expired(&self, now_unix: i64) -> bool {
        now_unix >= self.expires_at_unix.saturating_sub(60)
    }
}

/// Supported local download presets (single-stream / muxed up to 1080p, no `ffmpeg` required).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DownloadMode {
    Video1080p,
    Video720p,
    Video480p,
    Video360p,
    AudioOnly,
}

impl DownloadMode {
    pub const VIDEO_MODES: [Self; 4] = [
        Self::Video1080p,
        Self::Video720p,
        Self::Video480p,
        Self::Video360p,
    ];

    pub const ALL: [Self; 5] = [
        Self::Video1080p,
        Self::Video720p,
        Self::Video480p,
        Self::Video360p,
        Self::AudioOnly,
    ];

    pub fn max_height(self) -> Option<u32> {
        match self {
            Self::Video1080p => Some(1080),
            Self::Video720p => Some(720),
            Self::Video480p => Some(480),
            Self::Video360p => Some(360),
            Self::AudioOnly => None,
        }
    }

    /// Returns the video download presets applicable to a stream whose maximum known height is
    /// `max_height` (always keeping at least the lowest video option when a height is known).
    pub fn video_modes_for_max_height(max_height: Option<u32>) -> Vec<Self> {
        let Some(limit) = max_height else {
            return Self::VIDEO_MODES.to_vec();
        };
        let filtered: Vec<Self> = Self::VIDEO_MODES
            .into_iter()
            .filter(|m| m.max_height().is_some_and(|h| h <= limit))
            .collect();
        if filtered.is_empty() {
            vec![Self::Video360p]
        } else {
            filtered
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Video1080p => "Video 1080p (Full HD)",
            Self::Video720p => "Video 720p (HD)",
            Self::Video480p => "Video 480p (SD)",
            Self::Video360p => "Video 360p",
            Self::AudioOnly => "Audio Only (M4A)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Video1080p => "1080p",
            Self::Video720p => "720p",
            Self::Video480p => "480p",
            Self::Video360p => "360p",
            Self::AudioOnly => "Audio",
        }
    }

    pub fn format_spec(self) -> &'static str {
        match self {
            Self::Video1080p => {
                "best[height<=1080][vcodec!=none][acodec!=none]/best[height<=1080]/best"
            }
            Self::Video720p => {
                "best[height<=720][vcodec!=none][acodec!=none]/best[height<=720]/best"
            }
            Self::Video480p => {
                "best[height<=480][vcodec!=none][acodec!=none]/best[height<=480]/best"
            }
            Self::Video360p => {
                "best[height<=360][vcodec!=none][acodec!=none]/best[height<=360]/best"
            }
            Self::AudioOnly => "bestaudio[ext=m4a]/bestaudio",
        }
    }
}

/// Live progress reported while downloading a media file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DownloadProgress {
    pub percent: Option<f32>,
    pub speed: Option<String>,
    pub eta: Option<String>,
}

/// Active `YouTube` TV OAuth 2.0 Device Code session (`TVHTML5` bearer token + refresh token).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvOAuthSession {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_unix: i64,
    pub client_id: String,
    pub client_secret: String,
}

impl TvOAuthSession {
    pub fn is_expired(&self, now_unix: i64) -> bool {
        now_unix >= self.expires_at_unix.saturating_sub(60)
    }
}

/// Pending OAuth 2.0 Device Authorization challenge displayed to the user for `google.com/device`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceLoginChallenge {
    pub user_code: String,
    pub verification_url: String,
    pub device_code: String,
    pub expires_in_secs: u64,
    pub interval_secs: u64,
    pub client_id: String,
    pub client_secret: String,
}

impl DeviceLoginChallenge {
    /// Builds the verification URL with `user_code` prefilled for 1-scan QR or 1-click browser login.
    pub fn verification_url_with_code(&self) -> String {
        let sep = if self.verification_url.contains('?') {
            '&'
        } else {
            '?'
        };
        format!(
            "{}{sep}user_code={}",
            self.verification_url.trim(),
            self.user_code.trim()
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub default_quality: StreamQuality,
    pub default_volume: f64,
    pub default_speed: f64,
    pub sponsorblock_enabled: bool,
    pub sponsorblock_categories: Vec<SponsorCategory>,
    pub auto_play_next: bool,
    pub save_watch_history: bool,
    pub subtitles_enabled: bool,
    pub preferred_subtitle_lang: String,
    pub dark_theme: bool,
    pub yt_dlp_path: Option<String>,
    pub download_dir: Option<String>,
    pub oauth_client_id: Option<String>,
    pub oauth_client_secret: Option<String>,
    pub cookie_browser: CookieBrowser,
    pub cookie_profile: Option<String>,
    pub cookies_file_path: Option<String>,
    pub sync_subscriptions_with_youtube: bool,
    pub run_in_background: bool,
    pub auto_pip_on_close: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            default_quality: StreamQuality::P1080,
            default_volume: 0.85,
            default_speed: 1.0,
            sponsorblock_enabled: true,
            sponsorblock_categories: SponsorCategory::default_enabled(),
            auto_play_next: true,
            save_watch_history: true,
            subtitles_enabled: false,
            preferred_subtitle_lang: "en".to_owned(),
            dark_theme: true,
            yt_dlp_path: None,
            download_dir: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            cookie_browser: CookieBrowser::None,
            cookie_profile: None,
            cookies_file_path: None,
            sync_subscriptions_with_youtube: true,
            run_in_background: true,
            auto_pip_on_close: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_video_stream(
        height: u32,
        codec: &str,
        fps: Option<u32>,
        bitrate_kbps: Option<u32>,
        has_audio: bool,
        format_id: &str,
    ) -> VideoStream {
        VideoStream {
            url: format!("https://example.com/{format_id}"),
            height,
            width: Some(height * 16 / 9),
            fps,
            codec: codec.to_owned(),
            bitrate_kbps,
            has_audio,
            ext: "mp4".to_owned(),
            format_id: format_id.to_owned(),
        }
    }

    fn make_audio_stream(
        codec: &str,
        bitrate_kbps: Option<u32>,
        format_id: &str,
    ) -> AudioStream {
        AudioStream {
            url: format!("https://example.com/{format_id}"),
            codec: codec.to_owned(),
            bitrate_kbps,
            language: Some("en".to_owned()),
            ext: "webm".to_owned(),
            format_id: format_id.to_owned(),
        }
    }

    fn empty_media() -> ResolvedMedia {
        ResolvedMedia {
            video_id: VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}")),
            title: "Test".to_owned(),
            channel_name: "Channel".to_owned(),
            duration_secs: Some(212.0),
            thumbnail_url: None,
            video_streams: Vec::new(),
            audio_streams: Vec::new(),
            subtitles: Vec::new(),
            chapters: Vec::new(),
            http_headers: Vec::new(),
        }
    }

    #[test]
    fn video_id_parses_all_valid_forms_and_formats_urls() {
        let raw = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(raw.as_str(), "dQw4w9WgXcQ");
        assert_eq!(raw.to_string(), "dQw4w9WgXcQ");
        assert_eq!(
            raw.watch_url(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            raw.default_thumbnail_url(),
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );

        // Hyphens and underscores are valid raw ID characters; surrounding whitespace is trimmed.
        let with_symbols = VideoId::parse("  aB_12-xY_9Z \n").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(with_symbols.as_str(), "aB_12-xY_9Z");

        let urls = [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=42s",
            "  https://youtube.com/watch?list=PL123&v=dQw4w9WgXcQ  ",
            "https://m.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://music.youtube.com/watch?v=dQw4w9WgXcQ&feature=share",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
            "https://www.youtu.be/dQw4w9WgXcQ",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ?feature=share",
            "https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1",
            "https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ",
            "https://www.youtube-nocookie.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/live/dQw4w9WgXcQ?si=xyz",
            "https://www.youtube.com/v/dQw4w9WgXcQ",
        ];

        for url in urls {
            let parsed = VideoId::parse(url).unwrap_or_else(|e| panic!("failed for `{url}`: {e}"));
            assert_eq!(parsed, raw, "mismatch for URL `{url}`");
        }
    }

    #[test]
    fn video_id_rejects_invalid_inputs() {
        let invalid = [
            "",
            "   ",
            "short",
            "1234567890",   // 10 chars (< 11)
            "123456789012", // 12 chars (> 11)
            "dQw4w9WgXc!",  // invalid char `!`
            "dQw4w9Wg cQ",  // internal space
            "https://example.com/watch?v=dQw4w9WgXcQ",
            "https://notyoutu.be/dQw4w9WgXcQ",
            "https://youtu.be/",
            "https://youtu.be/tooShort",
            "https://www.youtube.com/watch",
            "https://www.youtube.com/watch?v=tooShort",
            "https://www.youtube.com/channel/UC12345678901",
            "https://www.youtube.com/shorts/",
            "https://www.youtube.com/embed/invalid!id1",
        ];

        for input in invalid {
            let err = VideoId::parse(input);
            assert!(
                matches!(err, Err(CoreError::InvalidVideoId(_))),
                "expected InvalidVideoId for `{input}`, got {err:?}"
            );
        }
    }

    #[test]
    fn channel_id_validates_trims_and_displays() {
        let uc = ChannelId::new("  UCaYhcUwRBNscFNUKTjgPFiA \n").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(uc.as_str(), "UCaYhcUwRBNscFNUKTjgPFiA");
        assert_eq!(uc.to_string(), "UCaYhcUwRBNscFNUKTjgPFiA");

        let handle = ChannelId::new(" @rustlang ").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(handle.as_str(), "@rustlang");
        assert_eq!(handle.to_string(), "@rustlang");

        assert!(matches!(
            ChannelId::new(""),
            Err(CoreError::InvalidChannelId(_))
        ));
        assert!(matches!(
            ChannelId::new("   \t\r\n "),
            Err(CoreError::InvalidChannelId(_))
        ));
    }

    #[test]
    fn stream_quality_metadata_and_height_thresholds() {
        assert_eq!(StreamQuality::default(), StreamQuality::P1080);
        assert_eq!(
            StreamQuality::ALL,
            [
                StreamQuality::Auto,
                StreamQuality::P2160,
                StreamQuality::P1440,
                StreamQuality::P1080,
                StreamQuality::P720,
                StreamQuality::P480,
                StreamQuality::P360,
                StreamQuality::AudioOnly,
            ]
        );

        let expected = [
            (StreamQuality::Auto, Some(1080), "Auto (1080p)"),
            (StreamQuality::P2160, Some(2160), "2160p (4K)"),
            (StreamQuality::P1440, Some(1440), "1440p (2K)"),
            (StreamQuality::P1080, Some(1080), "1080p HD"),
            (StreamQuality::P720, Some(720), "720p HD"),
            (StreamQuality::P480, Some(480), "480p"),
            (StreamQuality::P360, Some(360), "360p"),
            (StreamQuality::AudioOnly, None, "Audio Only"),
        ];
        for (q, height, label) in expected {
            assert_eq!(q.max_height(), height);
            assert_eq!(q.label(), label);
        }

        // Threshold boundaries
        assert_eq!(StreamQuality::from_height(4320), StreamQuality::P2160);
        assert_eq!(StreamQuality::from_height(2160), StreamQuality::P2160);
        assert_eq!(StreamQuality::from_height(2159), StreamQuality::P1440);
        assert_eq!(StreamQuality::from_height(1440), StreamQuality::P1440);
        assert_eq!(StreamQuality::from_height(1439), StreamQuality::P1080);
        assert_eq!(StreamQuality::from_height(1080), StreamQuality::P1080);
        assert_eq!(StreamQuality::from_height(1079), StreamQuality::P720);
        assert_eq!(StreamQuality::from_height(720), StreamQuality::P720);
        assert_eq!(StreamQuality::from_height(719), StreamQuality::P480);
        assert_eq!(StreamQuality::from_height(480), StreamQuality::P480);
        assert_eq!(StreamQuality::from_height(479), StreamQuality::P360);
        assert_eq!(StreamQuality::from_height(360), StreamQuality::P360);
        assert_eq!(StreamQuality::from_height(144), StreamQuality::P360);
        assert_eq!(StreamQuality::from_height(0), StreamQuality::P360);
    }

    #[test]
    fn selects_adaptive_stream_with_best_audio() {
        let mut media = empty_media();
        media.video_streams = vec![
            make_video_stream(720, "avc1.64001f", Some(30), Some(2000), true, "22"),
            make_video_stream(1080, "avc1.64002a", Some(60), Some(4500), false, "299"),
        ];
        media.audio_streams = vec![make_audio_stream("opus", Some(160), "251")];

        let (v, a) = media
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected stream pair"));
        assert_eq!(v.map(|s| s.height), Some(1080));
        assert!(a.is_some());

        let (v720, a720) = media
            .select_streams(StreamQuality::P720)
            .unwrap_or_else(|| panic!("expected 720p stream"));
        assert_eq!(v720.map(|s| s.height), Some(720));
        assert!(a720.is_none());

        let (v_audio, a_only) = media
            .select_streams(StreamQuality::AudioOnly)
            .unwrap_or_else(|| panic!("expected audio only"));
        assert!(v_audio.is_none());
        assert!(a_only.is_some());
    }

    #[test]
    fn resolved_media_prefers_avc1_over_vp9_over_av01_over_unknown() {
        let mut media = empty_media();
        media.video_streams = vec![
            make_video_stream(1080, "unknown", Some(60), Some(9000), false, "unk"),
            make_video_stream(1080, "av01.0.08M.08", Some(60), Some(8000), false, "av1"),
            make_video_stream(1080, "vp9", Some(30), Some(3000), false, "vp9"),
            make_video_stream(1080, "avc1.640028", Some(30), Some(2000), false, "avc"),
        ];

        let (v, _) = media
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected avc1"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("avc"));

        // Drop avc1 -> vp9 beats av01
        media.video_streams.retain(|s| s.format_id != "avc");
        let (v, _) = media
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected vp9"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("vp9"));

        // Drop vp9 -> av01 beats unknown
        media.video_streams.retain(|s| s.format_id != "vp9");
        let (v, _) = media
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected av01"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("av1"));
    }

    #[test]
    fn resolved_media_fallback_and_empty_edge_cases() {
        // Completely empty media returns None for every quality.
        let empty = empty_media();
        assert!(empty.best_audio_stream().is_none());
        assert!(empty.select_streams(StreamQuality::P1080).is_none());
        assert!(empty.select_streams(StreamQuality::AudioOnly).is_none());
        assert_eq!(empty.available_qualities(), Vec::<StreamQuality>::new());

        // Target height below all video streams falls back to lowest available height (highest bitrate tiebreak).
        let mut high_only = empty_media();
        high_only.video_streams = vec![
            make_video_stream(1080, "avc1.640028", Some(30), Some(4000), false, "1080"),
            make_video_stream(720, "avc1.64001f", Some(30), Some(1500), false, "720-lo"),
            make_video_stream(720, "avc1.64001f", Some(30), Some(2500), false, "720-hi"),
        ];
        high_only.audio_streams = vec![make_audio_stream("opus", Some(128), "a1")];

        let (v, a) = high_only
            .select_streams(StreamQuality::P360)
            .unwrap_or_else(|| panic!("expected fallback to lowest video stream"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("720-hi"));
        assert_eq!(a.map(|s| s.format_id.as_str()), Some("a1"));

        // Audio-only media falls back to audio when video quality is requested.
        let mut audio_only = empty_media();
        audio_only.audio_streams = vec![make_audio_stream("mp4a.40.2", Some(128), "140")];
        let (v, a) = audio_only
            .select_streams(StreamQuality::P720)
            .unwrap_or_else(|| panic!("expected audio fallback"));
        assert!(v.is_none());
        assert_eq!(a.map(|s| s.format_id.as_str()), Some("140"));
        assert_eq!(audio_only.available_qualities(), vec![StreamQuality::AudioOnly]);

        // Video-only media returns None for AudioOnly quality and omits AudioOnly in available_qualities.
        let mut video_only = empty_media();
        video_only.video_streams = vec![
            make_video_stream(720, "avc1", Some(30), Some(2000), true, "720"),
            make_video_stream(2160, "vp9", Some(60), Some(15000), false, "2160"),
            make_video_stream(720, "vp9", Some(60), Some(2500), false, "720-dup"),
        ];
        assert!(video_only.select_streams(StreamQuality::AudioOnly).is_none());
        assert_eq!(
            video_only.available_qualities(),
            vec![StreamQuality::P2160, StreamQuality::P720]
        );
    }

    #[test]
    fn resolved_media_ranks_audio_streams_opus_over_aac_over_unknown() {
        let mut media = empty_media();
        media.audio_streams = vec![
            make_audio_stream("vorbis", Some(128), "unk"),
            make_audio_stream("mp4a.40.2", Some(128), "aac"),
            make_audio_stream("opus", Some(128), "opus"),
        ];
        assert_eq!(
            media.best_audio_stream().map(|a| a.format_id.as_str()),
            Some("opus")
        );

        media.audio_streams.retain(|a| a.format_id != "opus");
        assert_eq!(
            media.best_audio_stream().map(|a| a.format_id.as_str()),
            Some("aac")
        );

        // Significantly higher bitrate unknown stream still beats lower bitrate AAC.
        media
            .audio_streams
            .push(make_audio_stream("flac", Some(256), "hi-unk"));
        assert_eq!(
            media.best_audio_stream().map(|a| a.format_id.as_str()),
            Some("hi-unk")
        );

        // available_qualities appends AudioOnly when audio streams are present.
        media.video_streams = vec![
            make_video_stream(480, "avc1", Some(30), Some(1000), false, "480"),
            make_video_stream(1440, "vp9", Some(60), Some(8000), false, "1440"),
        ];
        assert_eq!(
            media.available_qualities(),
            vec![
                StreamQuality::P1440,
                StreamQuality::P480,
                StreamQuality::AudioOnly
            ]
        );
    }

    #[test]
    fn sponsor_category_round_trips_and_metadata() {
        assert_eq!(SponsorCategory::ALL.len(), 8);
        for cat in SponsorCategory::ALL {
            let api_name = cat.api_name();
            assert_eq!(SponsorCategory::from_api_name(api_name), Some(cat));
            assert_ne!(cat.label(), "");
            assert_ne!(cat.color_hex(), 0);
        }

        assert_eq!(SponsorCategory::from_api_name("unknown"), None);
        assert_eq!(SponsorCategory::from_api_name(""), None);
        assert_eq!(
            SponsorCategory::default_enabled(),
            vec![
                SponsorCategory::Sponsor,
                SponsorCategory::SelfPromo,
                SponsorCategory::Interaction,
                SponsorCategory::Intro,
                SponsorCategory::Outro,
            ]
        );
    }

    #[test]
    fn sponsor_segment_contains_handles_boundaries_and_margin() {
        let seg = SponsorSegment {
            uuid: "u1".to_owned(),
            category: SponsorCategory::Sponsor,
            start_secs: 10.0,
            end_secs: 20.0,
            video_duration_secs: Some(100.0),
        };

        assert!(!seg.contains(9.99)); // before start
        assert!(seg.contains(10.0)); // exact start
        assert!(seg.contains(15.0)); // middle
        assert!(seg.contains(19.84)); // just before end - 0.15
        assert!(!seg.contains(19.85)); // exact end - 0.15 margin boundary
        assert!(!seg.contains(19.95)); // inside 0.15s end margin
        assert!(!seg.contains(20.0)); // exact end
        assert!(!seg.contains(25.0)); // after end
    }

    #[test]
    fn app_settings_defaults_are_expected() {
        let settings = AppSettings::default();
        assert_eq!(settings.default_quality, StreamQuality::P1080);
        assert!((settings.default_volume - 0.85).abs() < f64::EPSILON);
        assert!((settings.default_speed - 1.0).abs() < f64::EPSILON);
        assert!(settings.sponsorblock_enabled);
        assert_eq!(
            settings.sponsorblock_categories,
            SponsorCategory::default_enabled()
        );
        assert!(settings.auto_play_next);
        assert!(settings.save_watch_history);
        assert!(!settings.subtitles_enabled);
        assert_eq!(settings.preferred_subtitle_lang, "en");
        assert!(settings.dark_theme);
        assert!(settings.yt_dlp_path.is_none());
        assert!(settings.download_dir.is_none());
    }

    #[test]
    fn download_mode_uses_muxed_1080p_and_audio_only_without_ffmpeg() {
        for mode in DownloadMode::ALL {
            assert!(
                !mode.format_spec().contains('+'),
                "{mode:?} must not require ffmpeg stream merging"
            );
        }
        assert!(DownloadMode::Video1080p.format_spec().contains("height<=1080"));
        assert!(DownloadMode::Video720p.format_spec().contains("height<=720"));
        assert!(DownloadMode::Video480p.format_spec().contains("height<=480"));
        assert!(DownloadMode::Video360p.format_spec().contains("height<=360"));
        assert!(DownloadMode::AudioOnly.format_spec().contains("bestaudio"));

        assert_eq!(
            DownloadMode::video_modes_for_max_height(None),
            DownloadMode::VIDEO_MODES.to_vec()
        );
        assert_eq!(
            DownloadMode::video_modes_for_max_height(Some(720)),
            vec![
                DownloadMode::Video720p,
                DownloadMode::Video480p,
                DownloadMode::Video360p,
            ]
        );
        assert_eq!(
            DownloadMode::video_modes_for_max_height(Some(240)),
            vec![DownloadMode::Video360p]
        );
    }

    #[test]
    fn select_streams_prefers_hls_over_higher_res_tvhtml5_403_url() {
        let mut hls_1080 = make_video_stream(1080, "avc1.640028", Some(30), Some(3000), true, "96");
        hls_1080.url = "https://manifest.googlevideo.com/api/manifest/hls_playlist/index.m3u8".into();
        let mut tv_2160 = make_video_stream(2160, "vp9", Some(60), Some(15000), false, "313");
        tv_2160.url = "https://rr1.googlevideo.com/videoplayback?itag=313&c=TVHTML5".into();

        let media = ResolvedMedia {
            video_id: VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}")),
            title: "Demo".into(),
            channel_name: "Demo".into(),
            duration_secs: Some(120.0),
            thumbnail_url: None,
            video_streams: vec![tv_2160, hls_1080],
            audio_streams: Vec::new(),
            subtitles: Vec::new(),
            chapters: Vec::new(),
            http_headers: Vec::new(),
        };

        let (v, a) = media
            .select_streams(StreamQuality::P2160)
            .unwrap_or_else(|| panic!("expected selected stream"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("96"));
        assert!(a.is_none());
    }
}
