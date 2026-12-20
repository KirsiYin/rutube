pub mod cookies;
pub mod innertube;
pub mod oauth;
pub mod parsers;
pub mod sponsorblock;
pub mod tv_oauth;
pub mod yt_dlp;

use std::path::PathBuf;

pub use cookies::{
    CookieSource, YouTubeCookieJar, compute_sapisidhash, export_browser_cookies, sha1_hex,
};
pub use innertube::{
    InnerTubeClient, parse_channel_details, parse_search_response, parse_video_details,
    parse_video_list,
};
pub use oauth::{
    KeychainTokenStore, OAuthConfig, PkceChallenge, YouTubeDataApiClient, build_authorization_url,
    compute_s256_challenge, exchange_authorization_code, refresh_oauth_token,
    run_desktop_oauth_login,
};
pub use sponsorblock::{SponsorBlockApi, parse_sponsorblock_response, video_id_hash_prefix};
pub use tv_oauth::{
    TvDevicePollOutcome, TvOAuthClientCredentials, TvOAuthTokenStore, extract_kabuki_script_url,
    extract_tv_oauth_candidates, parse_tv_token_poll_response,
    poll_tv_device_login_until_complete, poll_tv_device_token_once, refresh_tv_oauth_session,
    start_tv_device_login,
};
pub use yt_dlp::{YtDlpResolver, parse_yt_dlp_json};

/// Convenience bundle combining `YouTube` catalog (`InnerTube`), ad-free stream resolution
/// (`yt-dlp`), and `SponsorBlock` segment lookup.
#[derive(Debug, Clone, Default)]
pub struct YouTubeServices {
    pub catalog: InnerTubeClient,
    pub resolver: YtDlpResolver,
    pub sponsorblock: SponsorBlockApi,
}

impl YouTubeServices {
    /// Creates a new `YouTubeServices` bundle, optionally configuring a custom `yt-dlp` path.
    pub fn new(yt_dlp_path: Option<PathBuf>) -> Self {
        Self {
            catalog: InnerTubeClient::new(),
            resolver: YtDlpResolver::new(yt_dlp_path),
            sponsorblock: SponsorBlockApi::new(),
        }
    }

    /// Replaces the `yt-dlp` resolver path, returning the updated bundle.
    #[must_use]
    pub fn with_yt_dlp_path(mut self, yt_dlp_path: Option<PathBuf>) -> Self {
        self.resolver = YtDlpResolver::new(yt_dlp_path);
        self
    }
}
