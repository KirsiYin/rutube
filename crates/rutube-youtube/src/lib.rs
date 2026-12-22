pub mod cookies;
pub mod innertube;
pub mod oauth;
pub mod parsers;
pub mod sponsorblock;
pub mod tv_oauth;
pub mod visionos;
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
pub use visionos::{LayeredResolver, VISIONOS_USER_AGENT, VisionOsResolver, parse_hls_master};
pub use yt_dlp::{YtDlpResolver, parse_yt_dlp_json};

/// Convenience bundle combining `YouTube` catalog (`InnerTube`), ad-free stream resolution
/// (native `visionOS` first, `yt-dlp` as fallback), and `SponsorBlock` segment lookup.
#[derive(Debug, Clone, Default)]
pub struct YouTubeServices {
    pub catalog: InnerTubeClient,
    pub native_resolver: VisionOsResolver,
    pub resolver: YtDlpResolver,
    pub sponsorblock: SponsorBlockApi,
}

impl YouTubeServices {
    /// Creates a new `YouTubeServices` bundle, optionally configuring a custom `yt-dlp` path.
    pub fn new(yt_dlp_path: Option<PathBuf>) -> Self {
        Self {
            catalog: InnerTubeClient::new(),
            native_resolver: VisionOsResolver::new(),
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

    /// The stream resolver the app plays through: native `visionOS` first, then `yt-dlp`.
    pub fn layered_resolver(&self) -> LayeredResolver {
        layered_resolver(self.native_resolver.clone(), self.resolver.clone())
    }
}

/// Builds the app's stream resolver from a native resolver and a `yt-dlp` fallback.
pub fn layered_resolver(native: VisionOsResolver, yt_dlp: YtDlpResolver) -> LayeredResolver {
    LayeredResolver::new(std::sync::Arc::new(native), std::sync::Arc::new(yt_dlp))
}

/// Persists `responseContext.visitorData` from an `InnerTube` JSON response when present.
pub(crate) fn store_visitor_data(
    slot: &parking_lot::RwLock<Option<String>>,
    response: &serde_json::Value,
) {
    if let Some(vis) = response
        .pointer("/responseContext/visitorData")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
    {
        *slot.write() = Some(vis.to_owned());
    }
}

/// Inserts an entry into a bounded TTL cache, evicting expired items and the oldest entry
/// when full.
pub(crate) fn put_ttl_cached<T: Clone>(
    cache: &parking_lot::RwLock<std::collections::HashMap<String, (std::time::Instant, T)>>,
    key: String,
    value: &T,
    ttl: std::time::Duration,
    max_entries: usize,
) {
    let mut guard = cache.write();
    guard.retain(|_, (ts, _)| ts.elapsed() < ttl);
    if guard.len() >= max_entries
        && let Some(oldest) = guard
            .iter()
            .min_by_key(|(_, (ts, _))| *ts)
            .map(|(k, _)| k.clone())
    {
        guard.remove(&oldest);
    }
    guard.insert(key, (std::time::Instant::now(), value.clone()));
}
