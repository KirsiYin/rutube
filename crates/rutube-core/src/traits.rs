use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{CoreError, Result};
use crate::models::{
    ChannelDetails, ChannelId, DownloadMode, DownloadProgress, HomeFeedPage, ResolvedMedia,
    SearchResultPage, SponsorCategory, SponsorSegment, Subscription, VideoDetails, VideoId,
    VideoRating, VideoSummary, YouTubeAccountProfile, YouTubePlaylistSummary,
};

pub type DownloadProgressCallback = Arc<dyn Fn(DownloadProgress) + Send + Sync>;

#[async_trait]
pub trait YouTubeCatalog: Send + Sync {
    async fn trending(&self) -> Result<Vec<VideoSummary>>;

    /// Fetches a paginated Home feed slice (initial or continuation / topic chip token).
    async fn home_feed(&self, continuation: Option<&str>) -> Result<HomeFeedPage> {
        if continuation.is_some() {
            return Ok(HomeFeedPage::default());
        }
        let items = self.trending().await?;
        Ok(HomeFeedPage {
            items,
            continuation: None,
            chips: Vec::new(),
        })
    }
    async fn search(&self, query: &str, continuation: Option<&str>) -> Result<SearchResultPage>;

    /// Fetches live autocomplete suggestions for a partial search query.
    async fn search_suggestions(&self, _query: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn video_details(&self, id: &VideoId) -> Result<VideoDetails>;
    async fn channel_details(&self, id: &ChannelId) -> Result<ChannelDetails>;

    /// Fetches personalized `YouTube` Watch Later (`VLWL`) when authenticated via cookies.
    async fn authenticated_watch_later(&self) -> Result<Vec<VideoSummary>> {
        Ok(Vec::new())
    }

    /// Fetches personalized `YouTube` Watch History (`FEhistory`) when authenticated via cookies.
    async fn authenticated_history(&self) -> Result<Vec<VideoSummary>> {
        Ok(Vec::new())
    }

    /// Fetches personalized `YouTube` Subscriptions feed (`FEsubscriptions`) when authenticated via cookies.
    async fn authenticated_subscriptions_feed(&self) -> Result<Vec<VideoSummary>> {
        Ok(Vec::new())
    }

    /// Returns `true` if the most recent authenticated feed request was rejected by `YouTube`
    /// (`logged_in = 0`), indicating the saved cookie session has expired or been rotated.
    fn cookie_session_rejected(&self) -> bool {
        false
    }
}

#[async_trait]
pub trait StreamResolver: Send + Sync {
    async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia>;

    /// Downloads a video or audio stream locally (up to 1080p muxed / audio without `ffmpeg`).
    async fn download(
        &self,
        _id: &VideoId,
        _mode: DownloadMode,
        _output_dir: &Path,
        _on_progress: DownloadProgressCallback,
    ) -> Result<PathBuf> {
        Err(CoreError::Extractor(
            "downloading is not supported by this stream resolver".to_owned(),
        ))
    }
}

#[async_trait]
pub trait SponsorBlockProvider: Send + Sync {
    async fn fetch_segments(
        &self,
        id: &VideoId,
        categories: &[SponsorCategory],
    ) -> Result<Vec<SponsorSegment>>;
}

/// Official Google OAuth 2.0 + `YouTube` Data API v3 sync provider.
#[async_trait]
pub trait YouTubeSyncProvider: Send + Sync {
    async fn fetch_profile(&self, access_token: &str) -> Result<YouTubeAccountProfile>;
    async fn list_subscriptions(&self, access_token: &str) -> Result<Vec<Subscription>>;
    async fn subscribe(&self, access_token: &str, channel_id: &ChannelId) -> Result<()>;
    async fn unsubscribe(&self, access_token: &str, channel_id: &ChannelId) -> Result<()>;
    async fn list_playlists(&self, access_token: &str) -> Result<Vec<YouTubePlaylistSummary>>;
    async fn rate_video(
        &self,
        access_token: &str,
        video_id: &VideoId,
        rating: VideoRating,
    ) -> Result<()>;
}
