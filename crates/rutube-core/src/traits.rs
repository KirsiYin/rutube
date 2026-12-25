use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;

use crate::error::{CoreError, Result};
use crate::models::{
    ChannelDetails, ChannelId, DownloadMode, DownloadProgress, HomeFeedPage, ResolvedMedia,
    SearchFilter, SearchResultPage, SponsorCategory, SponsorSegment, Subscription, VideoDetails,
    VideoId, VideoRating, VideoSummary, YouTubeAccountProfile, YouTubePlaylistSummary,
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

    /// Executes a `YouTube` search with an optional [`SearchFilter`] (`All`, `Live`, `Today`, etc.).
    async fn search_filtered(
        &self,
        query: &str,
        filter: SearchFilter,
        continuation: Option<&str>,
    ) -> Result<SearchResultPage> {
        let _ = filter;
        self.search(query, continuation).await
    }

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

    /// Fetches personalized `YouTube` Subscriptions feed (`FEsubscriptions`) when authenticated.
    async fn authenticated_subscriptions_feed(&self) -> Result<Vec<VideoSummary>> {
        Ok(Vec::new())
    }

    /// Fetches the signed-in user's subscribed channels list (`FEchannels`) when authenticated.
    async fn authenticated_subscriptions_list(&self) -> Result<Vec<Subscription>> {
        Ok(Vec::new())
    }

    /// Returns `true` if the most recent authenticated feed request was rejected by `YouTube`
    /// (`logged_in = 0`), indicating the saved cookie session has expired or been rotated.
    fn cookie_session_rejected(&self) -> bool {
        false
    }

    /// Returns `true` if the most recent TV OAuth bearer request was rejected by `YouTube`
    /// (`401` or `logged_in = 0`), indicating the access token should be refreshed.
    fn tv_session_rejected(&self) -> bool {
        false
    }

    /// Fetches the signed-in `YouTube` account profile via `InnerTube` (`account/account_menu`).
    async fn authenticated_account_profile(&self) -> Result<Option<YouTubeAccountProfile>> {
        Ok(None)
    }

    /// Rates a video (`Like`, `Dislike`, or `None`) via authenticated `InnerTube`.
    async fn authenticated_rate_video(&self, _id: &VideoId, _rating: VideoRating) -> Result<()> {
        Err(crate::CoreError::Network(
            "authenticated InnerTube rating is not available".to_owned(),
        ))
    }

    /// Subscribes or unsubscribes to a channel via authenticated `InnerTube`.
    async fn authenticated_subscribe(&self, _id: &ChannelId, _subscribe: bool) -> Result<()> {
        Err(crate::CoreError::Network(
            "authenticated InnerTube subscribe is not available".to_owned(),
        ))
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
