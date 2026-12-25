use std::collections::HashSet;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::RwLock;
use reqwest::header::{
    ACCEPT_LANGUAGE, AUTHORIZATION, COOKIE, HeaderMap, HeaderValue, ORIGIN, REFERER, USER_AGENT,
};
use rutube_core::{
    ChannelDetails, ChannelId, ChannelSummary, Chapter, CoreError, HomeFeedChip, HomeFeedPage,
    Result, SearchFilter, SearchResultPage, Subscription, VideoDetails, VideoId, VideoRating,
    VideoSummary, YouTubeAccountProfile, YouTubeCatalog,
};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::cookies::YouTubeCookieJar;
use crate::parsers::{
    best_thumbnail_url, build_chapters, extract_text, parse_chapters_from_description, parse_count,
    parse_duration_secs,
};
use crate::tv_oauth::TV_USER_AGENT;

const DEFAULT_INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
const DEFAULT_SUGGEST_BASE: &str = "https://suggestqueries.google.com/complete/search";
const CLIENT_NAME: &str = "WEB";
const CLIENT_VERSION: &str = "2.20261217.11.00";
const TV_CLIENT_NAME: &str = "TVHTML5";
const TV_CLIENT_VERSION: &str = "7.20261216.16.00";
const TV_CLIENT_NAME_HEADER: &str = "7";
const YOUTUBE_ORIGIN_URL: &str = "https://www.youtube.com";
const YOUTUBE_TV_REFERER: &str = "https://www.youtube.com/tv";
const BROWSE_HOME: &str = "FEwhat_to_watch";
const BROWSE_TOPICS: &str = "FEtopics";
const BROWSE_TRENDING: &str = "FEtrending";
const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// `YouTube` Videos tab browse parameter (`videos` tab on a channel page).
const CHANNEL_VIDEOS_TAB_PARAMS: &str = "EgZ2aWRlb3PyBgQKAjoA";
/// `YouTube` Live/Streams tab browse parameter (`streams` tab on a channel page).
const CHANNEL_STREAMS_TAB_PARAMS: &str = "EgdzdHJlYW1z8gYECgJ6AA==";
/// Base64 prefix (`\x12\x07streams`) shared by `YouTube` Live/Streams tab browse parameters.
const CHANNEL_STREAMS_TAB_PARAMS_PREFIX: &str = "EgdzdHJlYW1z";
/// Maximum time to wait for optional live-stream enrichment on default search.
const SEARCH_LIVE_ENRICHMENT_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_REGION: &str = "US";
const MAX_SEARCH_CHANNELS: usize = 3;
const LIVE_BADGE_LABEL: &str = "LIVE";
const SHORTS_BADGE_LABEL: &str = "SHORTS";

/// Ad / promoted renderer object keys that must never be parsed or traversed.
const AD_RENDERER_KEYS: &[&str] = &[
    "adSlotRenderer",
    "promotedSparklesWebRenderer",
    "promotedSparklesTextSearchRenderer",
    "promotedVideoRenderer",
    "inFeedAdLayoutRenderer",
    "displayAdRenderer",
    "bannerPromoRenderer",
    "statementBannerRenderer",
    "compactPromotedVideoRenderer",
    "compactPromotedItemRenderer",
    "actionCompanionAdRenderer",
    "carouselAdRenderer",
    "searchPyvRenderer",
    "reelAdRenderer",
    "adPlacementRenderer",
    "playerAds",
    "adSlots",
    "adBreakHeartbeatParams",
    "fullWidthPortraitAdLayoutRenderer",
];

/// Client for `YouTube`'s public `InnerTube` JSON API (`/youtubei/v1/*`).
#[derive(Debug, Clone)]
pub struct InnerTubeClient {
    client: reqwest::Client,
    base_url: String,
    suggest_base_url: String,
    hl: String,
    gl: String,
    locale_overridden: bool,
    cookies: Arc<RwLock<Option<YouTubeCookieJar>>>,
    tv_bearer_token: Arc<RwLock<Option<String>>>,
    visitor_data: Arc<RwLock<Option<String>>>,
    cookie_session_rejected: Arc<AtomicBool>,
    tv_session_rejected: Arc<AtomicBool>,
}

impl Default for InnerTubeClient {
    fn default() -> Self {
        Self::new()
    }
}

impl InnerTubeClient {
    /// Creates a new `InnerTubeClient` configured with standard web headers and timeouts.
    pub fn new() -> Self {
        let client = build_http_client().unwrap_or_default();
        Self::with_client(client)
    }

    /// Creates a new `InnerTubeClient` using the provided `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            client,
            base_url: DEFAULT_INNERTUBE_BASE.to_owned(),
            suggest_base_url: DEFAULT_SUGGEST_BASE.to_owned(),
            hl: "en".to_owned(),
            gl: detect_system_region(),
            locale_overridden: false,
            cookies: Arc::new(RwLock::new(None)),
            tv_bearer_token: Arc::new(RwLock::new(None)),
            visitor_data: Arc::new(RwLock::new(None)),
            cookie_session_rejected: Arc::new(AtomicBool::new(false)),
            tv_session_rejected: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Shares the internal cookie jar handle so callers can update session cookies dynamically.
    #[must_use]
    pub fn with_cookie_jar_handle(
        mut self,
        cookies: Arc<RwLock<Option<YouTubeCookieJar>>>,
    ) -> Self {
        self.cookies = cookies;
        self
    }

    /// Shares the internal TV OAuth bearer token handle so callers can update tokens dynamically.
    #[must_use]
    pub fn with_tv_bearer_handle(mut self, token: Arc<RwLock<Option<String>>>) -> Self {
        self.tv_bearer_token = token;
        self
    }

    /// Updates or clears the active `YouTube` session cookie jar.
    pub fn set_cookie_jar(&self, jar: Option<YouTubeCookieJar>) {
        *self.cookies.write() = jar;
        *self.visitor_data.write() = None;
        self.cookie_session_rejected.store(false, Ordering::Release);
    }

    /// Updates or clears the active `YouTube` TV OAuth 2.0 Bearer access token.
    pub fn set_tv_bearer_token(&self, token: Option<String>) {
        *self.tv_bearer_token.write() = token;
        *self.visitor_data.write() = None;
        self.tv_session_rejected.store(false, Ordering::Release);
    }

    /// Returns a clone of the shared cookie jar handle.
    pub fn cookie_jar_handle(&self) -> Arc<RwLock<Option<YouTubeCookieJar>>> {
        Arc::clone(&self.cookies)
    }

    /// Returns a clone of the shared TV OAuth bearer token handle.
    pub fn tv_bearer_handle(&self) -> Arc<RwLock<Option<String>>> {
        Arc::clone(&self.tv_bearer_token)
    }

    /// Returns `true` if a `YouTube` TV OAuth 2.0 Bearer token is currently active.
    pub fn has_tv_bearer_token(&self) -> bool {
        self.tv_bearer_token
            .read()
            .as_deref()
            .is_some_and(|t| !t.is_empty())
    }

    /// Returns `true` if a signed-in `SAPISID` cookie session is currently active.
    pub fn has_authenticated_cookies(&self) -> bool {
        self.cookies
            .read()
            .as_ref()
            .is_some_and(YouTubeCookieJar::is_authenticated)
    }

    /// Overrides the `InnerTube` API base URL (useful for testing or custom proxies).
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }

    /// Overrides the interface language (`hl`) and region (`gl`) sent in the client context.
    #[must_use]
    pub fn with_locale(mut self, hl: impl Into<String>, gl: impl Into<String>) -> Self {
        self.hl = hl.into();
        self.gl = gl.into();
        self.locale_overridden = true;
        self
    }

    fn build_client_context(
        &self,
        client_name: &str,
        client_version: &str,
        is_authenticated: bool,
        visitor_data: Option<&str>,
    ) -> Value {
        let mut client = serde_json::Map::new();
        client.insert("clientName".to_owned(), Value::String(client_name.to_owned()));
        client.insert(
            "clientVersion".to_owned(),
            Value::String(client_version.to_owned()),
        );
        // Let YouTube infer the user's real account region & language when signed in
        // (unless the caller explicitly set a locale), preventing US-region recommendation bias.
        if !is_authenticated || self.locale_overridden {
            client.insert("hl".to_owned(), Value::String(self.hl.clone()));
            client.insert("gl".to_owned(), Value::String(self.gl.clone()));
        }
        if let Some(vis) = visitor_data {
            client.insert("visitorData".to_owned(), Value::String(vis.to_owned()));
        }
        json!({ "client": Value::Object(client) })
    }

    async fn decode_innertube_response(
        &self,
        endpoint: &str,
        response: reqwest::Response,
        is_tv_auth: bool,
    ) -> Result<Value> {
        let status = response.status();
        if !status.is_success() {
            if is_tv_auth && matches!(status.as_u16(), 401 | 403) {
                self.tv_session_rejected.store(true, Ordering::Release);
            }
            let err_body = response.text().await.unwrap_or_default();
            let snippet: String = err_body.chars().take(240).collect();
            return Err(CoreError::Network(format!(
                "InnerTube {endpoint} returned HTTP {status}: {snippet}"
            )));
        }

        let parsed = response.json::<Value>().await.map_err(|e| {
            CoreError::Network(format!("InnerTube {endpoint} JSON decode failed: {e}"))
        })?;
        crate::store_visitor_data(&self.visitor_data, &parsed);
        if is_tv_auth {
            match response_logged_in_state(&parsed) {
                Some(false) => self.tv_session_rejected.store(true, Ordering::Release),
                Some(true) => self.tv_session_rejected.store(false, Ordering::Release),
                None => {}
            }
        }
        Ok(parsed)
    }

    async fn post_endpoint(&self, endpoint: &str, mut body: Value) -> Result<Value> {
        let auth_headers = {
            let guard = self.cookies.read();
            guard
                .as_ref()
                .map(|jar| (jar.cookie_header(), jar.sapisidhash_header()))
        };
        let has_cookies = auth_headers.is_some();
        let visitor_data = self.visitor_data.read().clone();

        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "context".to_owned(),
                self.build_client_context(
                    CLIENT_NAME,
                    CLIENT_VERSION,
                    has_cookies,
                    visitor_data.as_deref(),
                ),
            );
        }

        let url = format!("{}/{endpoint}?prettyPrint=false", self.base_url);
        let mut req = self.client.post(&url).json(&body);

        if let Some(vis) = &visitor_data
            && let Ok(val) = HeaderValue::from_str(vis)
        {
            req = req.header("X-Goog-Visitor-Id", val);
        }

        if let Some((cookie_hdr, sapisid_hdr)) = auth_headers {
            if let Ok(val) = HeaderValue::from_str(&cookie_hdr) {
                req = req.header(COOKIE, val);
            }
            if let Some(auth) = sapisid_hdr
                && let Ok(val) = HeaderValue::from_str(&auth)
            {
                req = req
                    .header(AUTHORIZATION, val)
                    .header("X-Origin", HeaderValue::from_static(YOUTUBE_ORIGIN_URL))
                    .header("X-Goog-AuthUser", HeaderValue::from_static("0"))
                    .header("X-Youtube-Client-Name", HeaderValue::from_static("1"))
                    .header(
                        "X-Youtube-Client-Version",
                        HeaderValue::from_static(CLIENT_VERSION),
                    )
                    .header(
                        "X-Youtube-Bootstrap-Logged-In",
                        HeaderValue::from_static("true"),
                    );
            }
        }

        let response = req
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("InnerTube {endpoint} request failed: {e}")))?;

        self.decode_innertube_response(endpoint, response, false).await
    }

    async fn post_endpoint_tv(&self, endpoint: &str, mut body: Value) -> Result<Value> {
        let token = self.tv_bearer_token.read().clone().ok_or_else(|| {
            CoreError::Network("YouTube TV OAuth bearer token is not set".to_owned())
        })?;
        let visitor_data = self.visitor_data.read().clone();

        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "context".to_owned(),
                self.build_client_context(
                    TV_CLIENT_NAME,
                    TV_CLIENT_VERSION,
                    true,
                    visitor_data.as_deref(),
                ),
            );
        }

        let url = format!("{}/{endpoint}?prettyPrint=false", self.base_url);
        let auth_header = format!("Bearer {token}");
        let mut req = self
            .client
            .post(&url)
            .header(USER_AGENT, HeaderValue::from_static(TV_USER_AGENT))
            .header(ORIGIN, HeaderValue::from_static(YOUTUBE_ORIGIN_URL))
            .header(REFERER, HeaderValue::from_static(YOUTUBE_TV_REFERER))
            .header(
                "X-Youtube-Client-Name",
                HeaderValue::from_static(TV_CLIENT_NAME_HEADER),
            )
            .header(
                "X-Youtube-Client-Version",
                HeaderValue::from_static(TV_CLIENT_VERSION),
            )
            .json(&body);

        if let Ok(val) = HeaderValue::from_str(&auth_header) {
            req = req.header(AUTHORIZATION, val);
        }
        if let Some(vis) = &visitor_data
            && let Ok(val) = HeaderValue::from_str(vis)
        {
            req = req.header("X-Goog-Visitor-Id", val);
        }

        let response = req.send().await.map_err(|e| {
            CoreError::Network(format!("InnerTube TV {endpoint} request failed: {e}"))
        })?;

        self.decode_innertube_response(endpoint, response, true).await
    }

    async fn fetch_authenticated_browse(&self, browse_id: &str) -> Result<Vec<VideoSummary>> {
        if self.has_tv_bearer_token() {
            let json = self
                .post_endpoint_tv("browse", json!({ "browseId": browse_id }))
                .await?;
            return Ok(parse_video_list(&json));
        }
        if !self.has_authenticated_cookies() {
            return Ok(Vec::new());
        }
        let json = self
            .post_endpoint("browse", json!({ "browseId": browse_id }))
            .await?;
        match response_logged_in_state(&json) {
            Some(false) => {
                self.cookie_session_rejected.store(true, Ordering::Release);
                warn!("YouTube rejected cookies on {browse_id} (logged_in=0)");
            }
            Some(true) => {
                self.cookie_session_rejected.store(false, Ordering::Release);
            }
            None => {}
        }
        Ok(parse_video_list(&json))
    }

    async fn fetch_tv_home_feed(&self, continuation: Option<&str>) -> Option<HomeFeedPage> {
        if let Some(token) = continuation {
            if let Ok(json) = self
                .post_endpoint_tv("browse", json!({ "continuation": token }))
                .await
            {
                return Some(HomeFeedPage {
                    items: parse_video_list(&json),
                    continuation: extract_continuation_token(&json),
                    chips: extract_home_chips(&json),
                });
            }
            return None;
        }

        for browse_id in [BROWSE_HOME, BROWSE_TOPICS] {
            match self
                .post_endpoint_tv("browse", json!({ "browseId": browse_id }))
                .await
            {
                Ok(json) => {
                    let items = parse_video_list(&json);
                    if !items.is_empty() {
                        return Some(HomeFeedPage {
                            items,
                            continuation: extract_continuation_token(&json),
                            chips: extract_home_chips(&json),
                        });
                    }
                    debug!("TV {browse_id} returned 0 items; trying next feed");
                }
                Err(err) => {
                    debug!("TV {browse_id} failed ({err}); trying next feed");
                }
            }
        }
        None
    }

    async fn resolve_channel_browse_id(&self, id: &ChannelId) -> Result<String> {
        let raw = id.as_str();
        if raw.starts_with("UC") && raw.len() >= 16 {
            return Ok(raw.to_owned());
        }

        let target_url = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw.to_owned()
        } else if raw.starts_with('@') {
            format!("https://www.youtube.com/{raw}")
        } else {
            return Ok(raw.to_owned());
        };

        let json = self
            .post_endpoint("navigation/resolve_url", json!({ "url": target_url }))
            .await?;

        json.pointer("/endpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .ok_or_else(|| {
                CoreError::NotFound(format!("could not resolve channel handle `{raw}`"))
            })
    }
}

#[async_trait]
impl YouTubeCatalog for InnerTubeClient {
    async fn trending(&self) -> Result<Vec<VideoSummary>> {
        Ok(self.home_feed(None).await?.items)
    }

    async fn home_feed(&self, continuation: Option<&str>) -> Result<HomeFeedPage> {
        if self.has_tv_bearer_token()
            && let Some(page) = self.fetch_tv_home_feed(continuation).await
        {
            return Ok(page);
        }

        let has_cookies = self.has_authenticated_cookies();
        if !has_cookies {
            self.cookie_session_rejected.store(false, Ordering::Release);
        }

        if let Some(token) = continuation {
            let json = self
                .post_endpoint("browse", json!({ "continuation": token }))
                .await?;
            return Ok(HomeFeedPage {
                items: parse_video_list(&json),
                continuation: extract_continuation_token(&json),
                chips: extract_home_chips(&json),
            });
        }

        // When authenticated with browser cookies, fetch personalized Home (`FEwhat_to_watch`) first.
        let browse_order = if has_cookies {
            [BROWSE_HOME, BROWSE_TRENDING]
        } else {
            [BROWSE_TRENDING, BROWSE_HOME]
        };

        for browse_id in browse_order {
            match self
                .post_endpoint("browse", json!({ "browseId": browse_id }))
                .await
            {
                Ok(json) => {
                    if has_cookies && browse_id == BROWSE_HOME {
                        match response_logged_in_state(&json) {
                            Some(false) => {
                                self.cookie_session_rejected.store(true, Ordering::Release);
                                warn!(
                                    "YouTube rejected saved cookies on FEwhat_to_watch (logged_in=0; cookies rotated or expired)"
                                );
                            }
                            Some(true) => {
                                self.cookie_session_rejected.store(false, Ordering::Release);
                            }
                            None => {}
                        }
                    }
                    let items = parse_video_list(&json);
                    if !items.is_empty() {
                        if has_cookies && browse_id == BROWSE_HOME {
                            self.cookie_session_rejected.store(false, Ordering::Release);
                        }
                        return Ok(HomeFeedPage {
                            items,
                            continuation: extract_continuation_token(&json),
                            chips: extract_home_chips(&json),
                        });
                    }
                    debug!("{browse_id} returned 0 items; trying next feed");
                }
                Err(err) => {
                    debug!("{browse_id} failed ({err}); trying next feed");
                }
            }
        }

        let fallback = self.search("music OR tech 2026", None).await?;
        Ok(HomeFeedPage {
            items: fallback.items,
            continuation: None,
            chips: Vec::new(),
        })
    }

    fn cookie_session_rejected(&self) -> bool {
        self.cookie_session_rejected.load(Ordering::Acquire)
    }

    fn tv_session_rejected(&self) -> bool {
        self.tv_session_rejected.load(Ordering::Acquire)
    }

    async fn authenticated_account_profile(&self) -> Result<Option<YouTubeAccountProfile>> {
        if !self.has_tv_bearer_token() {
            return Ok(None);
        }
        let json = self
            .post_endpoint_tv("account/account_menu", json!({}))
            .await?;
        Ok(parse_account_menu_profile(&json))
    }

    async fn authenticated_rate_video(&self, id: &VideoId, rating: VideoRating) -> Result<()> {
        if !self.has_tv_bearer_token() {
            return Err(CoreError::Network(
                "Sign in with YouTube to like or rate videos".to_owned(),
            ));
        }
        let endpoint = match rating {
            VideoRating::Like => "like/like",
            VideoRating::Dislike => "like/dislike",
            VideoRating::None => "like/removelike",
        };
        self.post_endpoint_tv(endpoint, json!({ "target": { "videoId": id.as_str() } }))
            .await?;
        Ok(())
    }

    async fn authenticated_subscribe(&self, id: &ChannelId, subscribe: bool) -> Result<()> {
        if !self.has_tv_bearer_token() {
            return Err(CoreError::Network(
                "Sign in with YouTube to subscribe to channels".to_owned(),
            ));
        }
        let browse_id = self.resolve_channel_browse_id(id).await?;
        let endpoint = if subscribe {
            "subscription/subscribe"
        } else {
            "subscription/unsubscribe"
        };
        self.post_endpoint_tv(endpoint, json!({ "channelIds": [browse_id] }))
            .await?;
        Ok(())
    }

    async fn authenticated_watch_later(&self) -> Result<Vec<VideoSummary>> {
        self.fetch_authenticated_browse("VLWL").await
    }

    async fn authenticated_history(&self) -> Result<Vec<VideoSummary>> {
        self.fetch_authenticated_browse("FEhistory").await
    }

    async fn authenticated_subscriptions_feed(&self) -> Result<Vec<VideoSummary>> {
        self.fetch_authenticated_browse("FEsubscriptions").await
    }

    async fn authenticated_subscriptions_list(&self) -> Result<Vec<Subscription>> {
        let json = if self.has_tv_bearer_token() {
            self.post_endpoint_tv("browse", json!({ "browseId": "FEchannels" }))
                .await?
        } else if self.has_authenticated_cookies() {
            self.post_endpoint("browse", json!({ "browseId": "FEchannels" }))
                .await?
        } else {
            return Ok(Vec::new());
        };
        Ok(parse_subscribed_channels(&json, crate::oauth::unix_now()))
    }

    async fn search(&self, query: &str, continuation: Option<&str>) -> Result<SearchResultPage> {
        self.search_filtered(query, SearchFilter::All, continuation)
            .await
    }

    async fn search_filtered(
        &self,
        query: &str,
        filter: SearchFilter,
        continuation: Option<&str>,
    ) -> Result<SearchResultPage> {
        let payload = if let Some(token) = continuation {
            json!({ "continuation": token })
        } else if let Some(params) = filter.yt_params() {
            json!({ "query": query, "params": params })
        } else {
            json!({ "query": query })
        };

        let json = self.post_endpoint("search", payload).await?;
        let mut page = parse_search_response(query, &json);

        // YouTube's unfiltered `/search` frequently omits a matched channel's active
        // livestream when the stream title doesn't repeat the channel name. When the
        // first page of `All` results matches one or more channels and none of their
        // livestreams appear yet, fetch live matches and pin streams belonging to those
        // exact channels to the top.
        if continuation.is_none()
            && filter == SearchFilter::All
            && !page.channels.is_empty()
            && !has_matched_channel_livestream(&page)
            && let Some(live_params) = SearchFilter::Live.yt_params()
            && let Ok(Ok(live_json)) = tokio::time::timeout(
                SEARCH_LIVE_ENRICHMENT_TIMEOUT,
                self.post_endpoint("search", json!({ "query": query, "params": live_params })),
            )
            .await
        {
            pin_matching_channel_livestreams(&mut page, parse_video_list(&live_json));
        }

        Ok(page)
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>> {
        let trimmed = query.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.contains("youtube.com/")
            || trimmed.contains("youtu.be/")
        {
            return Ok(Vec::new());
        }

        let response = self
            .client
            .get(&self.suggest_base_url)
            .query(&[
                ("client", "firefox"),
                ("ds", "yt"),
                ("gl", self.gl.as_str()),
                ("q", trimmed),
            ])
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("YouTube suggest request failed: {e}")))?;

        if !response.status().is_success() {
            return Ok(Vec::new());
        }

        let json = response
            .json::<Value>()
            .await
            .map_err(|e| CoreError::Network(format!("YouTube suggest JSON decode failed: {e}")))?;
        Ok(parse_search_suggestions(&json))
    }

    async fn video_details(&self, id: &VideoId) -> Result<VideoDetails> {
        let vid = id.as_str();
        let (next_res, player_res) = tokio::join!(
            self.post_endpoint("next", json!({ "videoId": vid })),
            self.post_endpoint("player", json!({ "videoId": vid })),
        );

        let next_json = next_res.ok();
        let player_json = player_res.ok();

        if next_json.is_none() && player_json.is_none() {
            return Err(CoreError::Network(format!(
                "failed to fetch video details for {vid} from /next and /player"
            )));
        }

        parse_video_details(id, next_json.as_ref(), player_json.as_ref())
    }

    async fn channel_details(&self, id: &ChannelId) -> Result<ChannelDetails> {
        let browse_id = self.resolve_channel_browse_id(id).await?;

        let (videos_tab, streams_tab) = tokio::join!(
            self.post_endpoint(
                "browse",
                json!({
                    "browseId": browse_id,
                    "params": CHANNEL_VIDEOS_TAB_PARAMS,
                }),
            ),
            self.post_endpoint(
                "browse",
                json!({
                    "browseId": browse_id,
                    "params": CHANNEL_STREAMS_TAB_PARAMS,
                }),
            ),
        );

        let (mut details, stream_videos) = match (videos_tab, streams_tab) {
            (Ok(val), streams_res) => {
                let details = parse_channel_details(id, &val)?;
                let streams = streams_res
                    .as_ref()
                    .ok()
                    .map(extract_channel_streams_videos)
                    .unwrap_or_default();
                (details, streams)
            }
            (Err(_), streams_res) => {
                let streams = streams_res
                    .as_ref()
                    .ok()
                    .map(extract_channel_streams_videos)
                    .unwrap_or_default();
                match self
                    .post_endpoint("browse", json!({ "browseId": browse_id }))
                    .await
                {
                    Ok(home) => (parse_channel_details(id, &home)?, streams),
                    Err(home_err) => match streams_res {
                        Ok(val) => (parse_channel_details(id, &val)?, Vec::new()),
                        Err(_) => return Err(home_err),
                    },
                }
            }
        };

        details.videos = merge_channel_videos(
            details.videos,
            stream_videos,
            &details.id,
            &details.name,
            details.avatar_url.as_deref(),
        );

        if details.videos.is_empty()
            && let Ok(home_val) = self
                .post_endpoint("browse", json!({ "browseId": browse_id }))
                .await
            && let Ok(home_details) = parse_channel_details(id, &home_val)
        {
            return Ok(home_details);
        }

        Ok(details)
    }
}

fn build_http_client() -> reqwest::Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    headers.insert(ACCEPT_LANGUAGE, HeaderValue::from_static("en-US,en;q=0.9"));
    headers.insert(ORIGIN, HeaderValue::from_static("https://www.youtube.com"));
    headers.insert(
        REFERER,
        HeaderValue::from_static("https://www.youtube.com/"),
    );
    headers.insert("X-YouTube-Client-Name", HeaderValue::from_static("1"));
    headers.insert(
        "X-YouTube-Client-Version",
        HeaderValue::from_static(CLIENT_VERSION),
    );

    reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
}

/// Parses an ISO 3166-1 alpha-2 country/region code (e.g. `"VN"`, `"US"`, `"JP"`)
/// from a POSIX, BCP-47, or macOS `AppleLocale` string (e.g. `"vi_VN.UTF-8"`,
/// `"en_VN"`, `"en_US@rg=vnzzzz"`, `"zh-Hans-TW"`).
pub(crate) fn parse_locale_region(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let (before_at, after_at) = match trimmed.split_once('@') {
        Some((a, b)) => (a, Some(b)),
        None => (trimmed, None),
    };

    // macOS uses `@rg=vnzzzz` when language and region differ (e.g. English UI in Vietnam).
    if let Some(modifier) = after_at {
        for part in modifier.split(';') {
            let Some((key, val)) = part.split_once('=') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case("rg") {
                let code: String = val.trim().chars().take(2).collect();
                if code.len() == 2 && code.bytes().all(|b| b.is_ascii_alphabetic()) {
                    return Some(code.to_ascii_uppercase());
                }
            }
        }
    }

    let base = before_at.split('.').next().unwrap_or(before_at).trim();
    if base.is_empty()
        || base.eq_ignore_ascii_case("c")
        || base.eq_ignore_ascii_case("posix")
    {
        return None;
    }

    base.split(['_', '-'])
        .skip(1)
        .find(|seg| seg.len() == 2 && seg.bytes().all(|b| b.is_ascii_alphabetic()))
        .map(str::to_ascii_uppercase)
}

/// Resolves the OS region code (`gl`), prioritizing explicit `LC_ALL` overrides,
/// then macOS `AppleLocale` (so terminal `LANG=en_US.UTF-8` doesn't shadow a non-US
/// System Settings region like `en_US@rg=vnzzzz`), then `LC_MESSAGES` / `LANG`.
fn resolve_system_region(
    lc_all: Option<&str>,
    macos_locale: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
) -> String {
    for raw in [lc_all, macos_locale, lc_messages, lang]
        .into_iter()
        .flatten()
    {
        if let Some(region) = parse_locale_region(raw) {
            return region;
        }
    }
    DEFAULT_REGION.to_owned()
}

/// Detects the current OS region (`gl`) dynamically once per process.
fn detect_system_region() -> String {
    static DETECTED_REGION: OnceLock<String> = OnceLock::new();
    DETECTED_REGION
        .get_or_init(|| {
            let lc_all = std::env::var("LC_ALL").ok();
            if let Some(region) = lc_all.as_deref().and_then(parse_locale_region) {
                return region;
            }

            #[cfg(target_os = "macos")]
            let macos_locale = std::process::Command::new("defaults")
                .args(["read", "-g", "AppleLocale"])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| String::from_utf8(output.stdout).ok());
            #[cfg(not(target_os = "macos"))]
            let macos_locale: Option<String> = None;

            let lc_messages = std::env::var("LC_MESSAGES").ok();
            let lang = std::env::var("LANG").ok();

            resolve_system_region(
                lc_all.as_deref(),
                macos_locale.as_deref(),
                lc_messages.as_deref(),
                lang.as_deref(),
            )
        })
        .clone()
}

fn is_streams_tab_renderer(tab: &Value) -> bool {
    let url_matches = tab
        .pointer("/endpoint/browseEndpoint/canonicalBaseUrl")
        .or_else(|| tab.pointer("/endpoint/commandMetadata/webCommandMetadata/url"))
        .and_then(Value::as_str)
        .is_some_and(|url| {
            url.trim_end_matches('/')
                .to_ascii_lowercase()
                .ends_with("/streams")
        });
    if url_matches {
        return true;
    }

    let params_matches = tab
        .pointer("/endpoint/browseEndpoint/params")
        .and_then(Value::as_str)
        .is_some_and(|params| params.starts_with(CHANNEL_STREAMS_TAB_PARAMS_PREFIX));
    if params_matches {
        return true;
    }

    tab.get("title")
        .and_then(extract_text)
        .is_some_and(|title| {
            title.eq_ignore_ascii_case("live") || title.eq_ignore_ascii_case("streams")
        })
}

/// Extracts videos from a channel Streams/Live `/browse` response, returning empty
/// when `YouTube` silently fell back to another tab (e.g. Home) because the channel
/// has no Live tab.
fn extract_channel_streams_videos(root: &Value) -> Vec<VideoSummary> {
    if let Some(tabs) = root
        .pointer("/contents/twoColumnBrowseResultsRenderer/tabs")
        .and_then(Value::as_array)
    {
        return tabs
            .iter()
            .filter_map(|entry| entry.get("tabRenderer"))
            .find(|tab| tab.get("selected").and_then(Value::as_bool) == Some(true))
            .filter(|tab| is_streams_tab_renderer(tab))
            .and_then(|tab| tab.get("content"))
            .map(parse_video_list)
            .unwrap_or_default();
    }

    root.get("contents")
        .map(parse_video_list)
        .unwrap_or_default()
}

fn merge_channel_videos(
    videos: Vec<VideoSummary>,
    mut streams: Vec<VideoSummary>,
    channel_id: &ChannelId,
    channel_name: &str,
    avatar_url: Option<&str>,
) -> Vec<VideoSummary> {
    // Discard foreign-channel videos if any leaked from a featured shelf.
    streams.retain(|v| v.channel_id.as_ref().is_none_or(|cid| cid == channel_id));
    backfill_channel_videos(&mut streams, channel_id, channel_name, avatar_url);
    let (live_streams, stream_vods): (Vec<_>, Vec<_>) =
        streams.into_iter().partition(|v| v.is_live);
    let (live_uploads, regular_uploads): (Vec<_>, Vec<_>) =
        videos.into_iter().partition(|v| v.is_live);

    let mut merged = Vec::with_capacity(
        live_streams.len() + live_uploads.len() + regular_uploads.len() + stream_vods.len(),
    );
    let mut seen = HashSet::new();
    for video in live_streams
        .into_iter()
        .chain(live_uploads)
        .chain(regular_uploads)
        .chain(stream_vods)
    {
        if seen.insert(video.id.as_str().to_owned()) {
            merged.push(video);
        }
    }
    merged
}

/// Parses an `InnerTube` `/search` JSON response into a [`SearchResultPage`].
pub fn parse_search_response(query: &str, root: &Value) -> SearchResultPage {
    let channels = parse_search_channels(root);
    let items = parse_video_list(root);
    let continuation = extract_continuation_token(root);
    SearchResultPage {
        query: query.to_owned(),
        channels,
        items,
        continuation,
    }
}

fn has_matched_channel_livestream(page: &SearchResultPage) -> bool {
    let channel_ids: HashSet<&str> = page.channels.iter().map(|ch| ch.id.as_str()).collect();
    page.items.iter().any(|v| {
        v.is_live
            && v.channel_id
                .as_ref()
                .is_some_and(|cid| channel_ids.contains(cid.as_str()))
    })
}

fn pin_matching_channel_livestreams(
    page: &mut SearchResultPage,
    live_candidates: Vec<VideoSummary>,
) {
    let channel_ids: HashSet<&str> = page.channels.iter().map(|ch| ch.id.as_str()).collect();
    let matching_live: Vec<VideoSummary> = live_candidates
        .into_iter()
        .filter(|v| {
            v.is_live
                && v.channel_id
                    .as_ref()
                    .is_some_and(|cid| channel_ids.contains(cid.as_str()))
        })
        .collect();
    if matching_live.is_empty() {
        return;
    }

    let existing = std::mem::take(&mut page.items);
    let mut merged = Vec::with_capacity(matching_live.len() + existing.len());
    let mut seen = HashSet::new();
    for video in matching_live.into_iter().chain(existing) {
        if seen.insert(video.id.as_str().to_owned()) {
            merged.push(video);
        }
    }
    page.items = merged;
}

fn parse_search_channels(root: &Value) -> Vec<ChannelSummary> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk_search_channels(root, &mut out, &mut seen);
    out
}

fn walk_search_channels(
    value: &Value,
    out: &mut Vec<ChannelSummary>,
    seen: &mut HashSet<String>,
) {
    if out.len() >= MAX_SEARCH_CHANNELS {
        return;
    }
    match value {
        Value::Object(map) => {
            if map.keys().any(|k| is_ad_key(k)) {
                return;
            }
            if let Some(cr) = map.get("channelRenderer") {
                if let Some(channel) = parse_channel_summary(cr)
                    && seen.insert(channel.id.as_str().to_owned())
                {
                    out.push(channel);
                }
                return;
            }
            for child in map.values() {
                walk_search_channels(child, out, seen);
                if out.len() >= MAX_SEARCH_CHANNELS {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_search_channels(item, out, seen);
                if out.len() >= MAX_SEARCH_CHANNELS {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn parse_channel_summary(cr: &Value) -> Option<ChannelSummary> {
    let raw_id = cr.get("channelId").and_then(Value::as_str)?;
    let id = ChannelId::new(raw_id).ok()?;
    let name = cr.get("title").and_then(extract_text)?;

    let sub_count_text = cr.get("subscriberCountText").and_then(extract_text);
    let video_count_text = cr.get("videoCountText").and_then(extract_text);

    // YouTube search `channelRenderer` frequently puts `@handle` in `subscriberCountText`
    // and the actual subscriber count in `videoCountText`.
    let handle = cr
        .pointer("/navigationEndpoint/browseEndpoint/canonicalBaseUrl")
        .and_then(Value::as_str)
        .map(|s| s.trim_start_matches('/').to_owned())
        .filter(|s| s.starts_with('@'))
        .or_else(|| sub_count_text.clone().filter(|s| s.starts_with('@')));

    let subscriber_count_text = sub_count_text
        .filter(|s| !s.starts_with('@'))
        .or_else(|| video_count_text.filter(|s| !s.starts_with('@')));

    let avatar_url = cr.get("thumbnail").and_then(best_thumbnail_url);
    let description = cr.get("descriptionSnippet").and_then(extract_text);

    Some(ChannelSummary {
        id,
        name,
        handle,
        avatar_url,
        subscriber_count_text,
        description,
    })
}

/// Recursively collects deduplicated [`VideoSummary`] items from any `InnerTube` browse/search JSON,
/// explicitly skipping all advertisement and promoted renderers.
pub fn parse_video_list(root: &Value) -> Vec<VideoSummary> {
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    walk_videos(root, &mut items, &mut seen);
    items
}

struct VideoDetailsSources<'a> {
    player_vd: Option<&'a Value>,
    microformat: Option<&'a Value>,
    primary_info: Option<&'a Value>,
    secondary_info: Option<&'a Value>,
    owner: Option<&'a Value>,
}

fn extract_u64_field(obj: Option<&Value>, key: &str) -> Option<u64> {
    obj.and_then(|o| o.get(key)).and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
    })
}

fn extract_video_owner(
    src: &VideoDetailsSources<'_>,
) -> (String, Option<ChannelId>, Option<String>) {
    let channel_name = src
        .owner
        .and_then(|o| o.get("title"))
        .and_then(extract_text)
        .or_else(|| {
            src.player_vd
                .and_then(|v| v.get("author"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("ownerChannelName"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "Unknown Channel".to_owned());

    let channel_id = src
        .owner
        .and_then(|o| {
            o.pointer("/navigationEndpoint/browseEndpoint/browseId")
                .or_else(|| o.pointer("/title/runs/0/navigationEndpoint/browseEndpoint/browseId"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            src.player_vd
                .and_then(|v| v.get("channelId"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("externalChannelId"))
                .and_then(Value::as_str)
        })
        .and_then(|raw| ChannelId::new(raw).ok());

    let channel_avatar_url = src
        .owner
        .and_then(|o| o.get("thumbnail"))
        .and_then(best_thumbnail_url);

    (channel_name, channel_id, channel_avatar_url)
}

fn extract_video_summary(id: &VideoId, src: &VideoDetailsSources<'_>) -> VideoSummary {
    let title = src
        .primary_info
        .and_then(|p| p.get("title"))
        .and_then(extract_text)
        .or_else(|| {
            src.player_vd
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("title"))
                .and_then(extract_text)
        })
        .unwrap_or_else(|| id.as_str().to_owned());

    let (channel_name, channel_id, channel_avatar_url) = extract_video_owner(src);

    let thumbnail_url = src
        .player_vd
        .and_then(|v| v.get("thumbnail"))
        .and_then(best_thumbnail_url)
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("thumbnail"))
                .and_then(best_thumbnail_url)
        })
        .unwrap_or_else(|| id.default_thumbnail_url());

    let duration_secs = extract_u64_field(src.player_vd, "lengthSeconds")
        .or_else(|| extract_u64_field(src.microformat, "lengthSeconds"));

    let view_count = src
        .primary_info
        .and_then(|p| {
            p.pointer("/viewCount/videoViewCountRenderer/viewCount")
                .or_else(|| p.pointer("/viewCount/videoViewCountRenderer/shortViewCount"))
        })
        .and_then(extract_text)
        .and_then(|s| parse_count(&s))
        .or_else(|| extract_u64_field(src.player_vd, "viewCount"));

    let published_text = src
        .primary_info
        .and_then(|p| p.get("relativeDateText").or_else(|| p.get("dateText")))
        .and_then(extract_text)
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("publishDate").or_else(|| m.get("uploadDate")))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });

    let is_live = src
        .player_vd
        .and_then(|v| v.get("isLive"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || src
            .primary_info
            .and_then(|p| p.pointer("/viewCount/videoViewCountRenderer/isLive"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

    VideoSummary {
        id: id.clone(),
        title,
        channel_name,
        channel_id,
        channel_avatar_url,
        thumbnail_url,
        duration_secs,
        view_count,
        published_text,
        is_live,
        is_short: false,
        is_members_only: false,
    }
}

fn extract_video_description(src: &VideoDetailsSources<'_>) -> String {
    src.secondary_info
        .and_then(|s| {
            s.pointer("/attributedDescription/content")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| s.get("description").and_then(extract_text))
        })
        .or_else(|| {
            src.player_vd
                .and_then(|v| v.get("shortDescription"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            src.microformat
                .and_then(|m| m.get("description"))
                .and_then(extract_text)
        })
        .unwrap_or_default()
}

fn extract_video_keywords(player_vd: Option<&Value>) -> Vec<String> {
    player_vd
        .and_then(|v| v.get("keywords"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_related_videos(id: &VideoId, next_json: Option<&Value>) -> Vec<VideoSummary> {
    next_json
        .and_then(|j| {
            j.pointer("/contents/twoColumnWatchNextResults/secondaryResults")
                .or_else(|| j.get("contents"))
        })
        .map(|sec| {
            let mut items = parse_video_list(sec);
            items.retain(|v| v.id != *id);
            items
        })
        .unwrap_or_default()
}

/// Parses combined `/next` and `/player` `InnerTube` responses into [`VideoDetails`].
pub fn parse_video_details(
    id: &VideoId,
    next_json: Option<&Value>,
    player_json: Option<&Value>,
) -> Result<VideoDetails> {
    let secondary_info =
        next_json.and_then(|j| find_object_by_key(j, "videoSecondaryInfoRenderer"));
    let src = VideoDetailsSources {
        player_vd: player_json.and_then(|j| j.get("videoDetails")),
        microformat: player_json.and_then(|j| j.pointer("/microformat/playerMicroformatRenderer")),
        primary_info: next_json.and_then(|j| find_object_by_key(j, "videoPrimaryInfoRenderer")),
        secondary_info,
        owner: secondary_info
            .and_then(|s| s.pointer("/owner/videoOwnerRenderer"))
            .or_else(|| next_json.and_then(|j| find_object_by_key(j, "videoOwnerRenderer"))),
    };

    let summary = extract_video_summary(id, &src);
    let description = extract_video_description(&src);
    let like_count = src.primary_info.and_then(extract_like_count);
    let subscriber_count_text = src
        .owner
        .and_then(|o| o.get("subscriberCountText"))
        .and_then(extract_text);
    let keywords = extract_video_keywords(src.player_vd);

    let duration_f64 = summary.duration_secs.map(|d| d as f64);
    let mut chapters = next_json
        .map(|j| extract_chapters_from_next(j, duration_f64))
        .unwrap_or_default();
    if chapters.is_empty() {
        chapters = parse_chapters_from_description(&description, duration_f64);
    }

    let related = extract_related_videos(id, next_json);

    Ok(VideoDetails {
        summary,
        description,
        like_count,
        subscriber_count_text,
        chapters,
        related,
        keywords,
    })
}

fn extract_channel_identity(
    fallback_id: &ChannelId,
    metadata: Option<&Value>,
    page_header: Option<&Value>,
    page_vm: Option<&Value>,
    c4_header: Option<&Value>,
) -> (ChannelId, String) {
    let resolved_id = metadata
        .and_then(|m| m.get("externalId"))
        .and_then(Value::as_str)
        .or_else(|| {
            c4_header
                .and_then(|h| h.get("channelId"))
                .and_then(Value::as_str)
        })
        .and_then(|raw| ChannelId::new(raw).ok())
        .unwrap_or_else(|| fallback_id.clone());

    let name = metadata
        .and_then(|m| m.get("title"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            page_vm
                .and_then(|vm| vm.pointer("/title/dynamicTextViewModel/text"))
                .and_then(extract_text)
        })
        .or_else(|| {
            page_header
                .and_then(|h| h.get("pageTitle"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            c4_header
                .and_then(|h| h.get("title"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| resolved_id.as_str().to_owned());

    (resolved_id, name)
}

fn extract_channel_media_urls(
    metadata: Option<&Value>,
    page_vm: Option<&Value>,
    c4_header: Option<&Value>,
) -> (Option<String>, Option<String>) {
    let avatar_url = page_vm
        .and_then(|vm| {
            vm.pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image")
        })
        .and_then(best_thumbnail_url)
        .or_else(|| metadata.and_then(|m| m.get("avatar")).and_then(best_thumbnail_url))
        .or_else(|| c4_header.and_then(|h| h.get("avatar")).and_then(best_thumbnail_url));

    let banner_url = page_vm
        .and_then(|vm| vm.pointer("/banner/imageBannerViewModel/image"))
        .and_then(best_thumbnail_url)
        .or_else(|| c4_header.and_then(|h| h.get("banner")).and_then(best_thumbnail_url));

    (avatar_url, banner_url)
}

fn backfill_channel_videos(
    videos: &mut [VideoSummary],
    resolved_id: &ChannelId,
    name: &str,
    avatar_url: Option<&str>,
) {
    for video in videos {
        if video.channel_name.is_empty() || video.channel_name == "Unknown Channel" {
            name.clone_into(&mut video.channel_name);
        }
        if video.channel_id.is_none() {
            video.channel_id = Some(resolved_id.clone());
        }
        if video.channel_avatar_url.is_none() {
            video.channel_avatar_url = avatar_url.map(ToOwned::to_owned);
        }
    }
}

/// Parses an `InnerTube` channel `/browse` JSON response into [`ChannelDetails`].
pub fn parse_channel_details(fallback_id: &ChannelId, root: &Value) -> Result<ChannelDetails> {
    let metadata = root.pointer("/metadata/channelMetadataRenderer");
    let page_header = root.pointer("/header/pageHeaderRenderer");
    let page_vm = page_header.and_then(|h| h.pointer("/content/pageHeaderViewModel"));
    let c4_header = root.pointer("/header/c4TabbedHeaderRenderer");

    let (resolved_id, name) =
        extract_channel_identity(fallback_id, metadata, page_header, page_vm, c4_header);
    let (vm_handle, vm_subs) = extract_page_header_metadata(page_vm);

    let handle = vm_handle
        .or_else(|| {
            c4_header
                .and_then(|h| h.get("channelHandleText"))
                .and_then(extract_text)
        })
        .or_else(|| {
            metadata
                .and_then(|m| m.get("vanityChannelUrl"))
                .and_then(Value::as_str)
                .and_then(|url| url.rsplit('/').next())
                .filter(|seg| seg.starts_with('@'))
                .map(ToOwned::to_owned)
        });

    let subscriber_count_text = vm_subs.or_else(|| {
        c4_header
            .and_then(|h| h.get("subscriberCountText"))
            .and_then(extract_text)
    });

    let (avatar_url, banner_url) = extract_channel_media_urls(metadata, page_vm, c4_header);

    let description = metadata
        .and_then(|m| m.get("description"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            page_vm
                .and_then(|vm| vm.pointer("/description/descriptionPreviewViewModel/description"))
                .and_then(extract_text)
        })
        .unwrap_or_default();

    let mut videos = root
        .get("contents")
        .map(parse_video_list)
        .unwrap_or_default();
    backfill_channel_videos(&mut videos, &resolved_id, &name, avatar_url.as_deref());

    Ok(ChannelDetails {
        id: resolved_id,
        name,
        handle,
        avatar_url,
        banner_url,
        subscriber_count_text,
        description,
        videos,
    })
}

fn extract_page_header_metadata(page_vm: Option<&Value>) -> (Option<String>, Option<String>) {
    let mut handle = None;
    let mut subscribers = None;

    let Some(rows) = page_vm
        .and_then(|vm| vm.pointer("/metadata/contentMetadataViewModel/metadataRows"))
        .and_then(Value::as_array)
    else {
        return (None, None);
    };

    for row in rows {
        let Some(parts) = row.get("metadataParts").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            let Some(text) = part.get("text").and_then(extract_text) else {
                continue;
            };
            if text.starts_with('@') && handle.is_none() {
                handle = Some(text);
            } else if text.to_ascii_lowercase().contains("subscriber") && subscribers.is_none() {
                subscribers = Some(text);
            }
        }
    }

    (handle, subscribers)
}

fn walk_videos(value: &Value, out: &mut Vec<VideoSummary>, seen: &mut HashSet<String>) {
    match value {
        Value::Object(map) => {
            // Skip entire subtree if this object represents an ad or promoted slot.
            if map.keys().any(|k| is_ad_key(k)) {
                return;
            }

            if let Some(renderer) = map
                .get("videoRenderer")
                .or_else(|| map.get("gridVideoRenderer"))
                .or_else(|| map.get("compactVideoRenderer"))
                .or_else(|| map.get("playlistVideoRenderer"))
            {
                if let Some(video) = parse_standard_video_renderer(renderer)
                    && seen.insert(video.id.as_str().to_owned())
                {
                    out.push(video);
                }
                return;
            }

            if let Some(lockup) = map.get("lockupViewModel") {
                if let Some(video) = parse_lockup_view_model(lockup)
                    && seen.insert(video.id.as_str().to_owned())
                {
                    out.push(video);
                }
                return;
            }

            if let Some(tile) = map.get("tileRenderer") {
                if let Some(video) = parse_tile_renderer(tile)
                    && seen.insert(video.id.as_str().to_owned())
                {
                    out.push(video);
                }
                return;
            }

            if let Some(reel) = map.get("reelItemRenderer") {
                if let Some(video) = parse_reel_item_renderer(reel)
                    && seen.insert(video.id.as_str().to_owned())
                {
                    out.push(video);
                }
                return;
            }

            if let Some(short) = map.get("shortsLockupViewModel") {
                if let Some(video) = parse_shorts_lockup_view_model(short)
                    && seen.insert(video.id.as_str().to_owned())
                {
                    out.push(video);
                }
                return;
            }

            for (key, child) in map {
                if !is_ad_key(key) {
                    walk_videos(child, out, seen);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_videos(item, out, seen);
            }
        }
        _ => {}
    }
}

fn is_ad_key(key: &str) -> bool {
    AD_RENDERER_KEYS.contains(&key)
}

fn has_ad_badge(obj: &Value) -> bool {
    let Some(badges) = obj.get("badges").and_then(Value::as_array) else {
        return false;
    };
    badges.iter().any(|b| {
        let style = b
            .pointer("/metadataBadgeRenderer/style")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase();
        let label = b
            .pointer("/metadataBadgeRenderer/label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let is_ad_style = style == "BADGE_STYLE_TYPE_AD"
            || style.ends_with("_AD")
            || style.contains("_AD_")
            || style.contains("SPONSOR")
            || style.contains("PROMOTED");
        is_ad_style || label == "ad" || label == "sponsored"
    })
}

fn extract_renderer_owner(obj: &Value) -> (String, Option<ChannelId>, Option<String>) {
    let owner_field = obj
        .get("ownerText")
        .or_else(|| obj.get("longBylineText"))
        .or_else(|| obj.get("shortBylineText"));

    let channel_name = owner_field
        .and_then(extract_text)
        .unwrap_or_else(|| "Unknown Channel".to_owned());

    let channel_id = owner_field
        .and_then(extract_channel_id_from_runs)
        .or_else(|| {
            obj.pointer(
                "/channelThumbnailSupportedRenderers/channelThumbnailWithLinkRenderer/navigationEndpoint/browseEndpoint/browseId",
            )
            .and_then(Value::as_str)
            .and_then(|s| ChannelId::new(s).ok())
        });

    let channel_avatar_url = obj
        .pointer("/channelThumbnailSupportedRenderers/channelThumbnailWithLinkRenderer/thumbnail")
        .or_else(|| obj.get("channelThumbnail"))
        .and_then(best_thumbnail_url);

    (channel_name, channel_id, channel_avatar_url)
}

fn is_members_only_badge(style: &str, label: &str) -> bool {
    let upper_style = style.to_ascii_uppercase();
    let upper_label = label.to_ascii_uppercase();
    upper_style.contains("MEMBERS_ONLY")
        || upper_style.contains("MEMBERS_FIRST")
        || upper_label.contains("MEMBERS ONLY")
        || upper_label.contains("MEMBERS FIRST")
}

fn badge_array_has_members_only(badges: &[Value]) -> bool {
    badges.iter().any(|badge| {
        let style = badge
            .pointer("/badgeViewModel/badgeStyle")
            .or_else(|| badge.pointer("/metadataBadgeRenderer/style"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let label = badge
            .pointer("/badgeViewModel/badgeText")
            .or_else(|| badge.pointer("/metadataBadgeRenderer/label"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        is_members_only_badge(style, label)
    })
}

fn extract_renderer_flags(obj: &Value, duration_secs: &mut Option<u64>) -> (bool, bool, bool) {
    let mut is_live = false;
    let mut is_short = false;
    let mut is_members_only = false;

    if let Some(overlays) = obj.get("thumbnailOverlays").and_then(Value::as_array) {
        for overlay in overlays {
            let Some(status) = overlay.get("thumbnailOverlayTimeStatusRenderer") else {
                continue;
            };
            let style = status
                .get("style")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_uppercase();
            let text = status.get("text").and_then(extract_text);
            if style == LIVE_BADGE_LABEL
                || text
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(LIVE_BADGE_LABEL))
            {
                is_live = true;
            }
            if style == SHORTS_BADGE_LABEL
                || text
                    .as_deref()
                    .is_some_and(|t| t.eq_ignore_ascii_case(SHORTS_BADGE_LABEL))
            {
                is_short = true;
            }
            if duration_secs.is_none() {
                *duration_secs = text.as_deref().and_then(parse_duration_secs);
            }
        }
    }

    if let Some(badges) = obj.get("badges").and_then(Value::as_array) {
        for badge in badges {
            let style = badge
                .pointer("/metadataBadgeRenderer/style")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_uppercase();
            let label = badge
                .pointer("/metadataBadgeRenderer/label")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_uppercase();
            if style.contains(LIVE_BADGE_LABEL) || label == LIVE_BADGE_LABEL {
                is_live = true;
            }
            if is_members_only_badge(&style, &label) {
                is_members_only = true;
            }
        }
    }

    if obj.pointer("/navigationEndpoint/reelWatchEndpoint").is_some()
        || obj
            .pointer("/navigationEndpoint/commandMetadata/webCommandMetadata/url")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with("/shorts/"))
    {
        is_short = true;
    }

    (is_live, is_short, is_members_only)
}

fn parse_standard_video_renderer(obj: &Value) -> Option<VideoSummary> {
    if has_ad_badge(obj) {
        return None;
    }

    let raw_id = obj.get("videoId").and_then(Value::as_str)?;
    let id = VideoId::parse(raw_id).ok()?;

    let title = obj
        .get("title")
        .and_then(extract_text)
        .unwrap_or_else(|| id.as_str().to_owned());

    let (channel_name, channel_id, channel_avatar_url) = extract_renderer_owner(obj);

    let thumbnail_url = obj
        .get("thumbnail")
        .and_then(best_thumbnail_url)
        .unwrap_or_else(|| id.default_thumbnail_url());

    let length_text = obj.get("lengthText").and_then(extract_text);
    let mut duration_secs = length_text.as_deref().and_then(parse_duration_secs);
    let (mut is_live, is_short, is_members_only) = extract_renderer_flags(obj, &mut duration_secs);

    let view_text = obj
        .get("viewCountText")
        .or_else(|| obj.get("shortViewCountText"))
        .and_then(extract_text);
    if view_text
        .as_deref()
        .is_some_and(|t| t.to_ascii_lowercase().contains("watching"))
    {
        is_live = true;
    }
    let view_count = view_text.as_deref().and_then(parse_count);
    let published_text = obj.get("publishedTimeText").and_then(extract_text);

    Some(VideoSummary {
        id,
        title,
        channel_name,
        channel_id,
        channel_avatar_url,
        thumbnail_url,
        duration_secs,
        view_count,
        published_text,
        is_live,
        is_short,
        is_members_only,
    })
}

fn is_non_video_lockup(obj: &Value) -> bool {
    obj.get("contentType")
        .and_then(Value::as_str)
        .is_some_and(|ct| {
            let upper = ct.to_ascii_uppercase();
            upper.contains("PLAYLIST")
                || upper.contains("CHANNEL")
                || upper.contains("PODCAST")
                || upper.contains("MIX")
        })
}

fn extract_lockup_video_id(obj: &Value) -> Option<VideoId> {
    let raw_id = obj
        .get("contentId")
        .and_then(Value::as_str)
        .or_else(|| {
            obj.pointer(
                "/rendererContext/commandContext/onTap/innertubeCommand/watchEndpoint/videoId",
            )
            .and_then(Value::as_str)
        })
        .or_else(|| {
            obj.pointer(
                "/rendererContext/commandContext/onTap/innertubeCommand/reelWatchEndpoint/videoId",
            )
            .and_then(Value::as_str)
        })?;
    VideoId::parse(raw_id).ok()
}

#[derive(Default)]
struct MetadataAccumulator {
    channel_name: String,
    view_count: Option<u64>,
    published_text: Option<String>,
    is_live: bool,
}

impl MetadataAccumulator {
    fn ingest(&mut self, text: String, is_first_row: bool) -> bool {
        let lower = text.to_ascii_lowercase();
        if is_first_row && self.channel_name.is_empty() && !lower.contains("view") {
            self.channel_name = text;
            return true;
        }
        if lower.contains("view") || lower.contains("watching") {
            if lower.contains("watching") {
                self.is_live = true;
            }
            if self.view_count.is_none() {
                self.view_count = parse_count(&text);
            }
        } else if lower.contains("ago")
            || lower.contains("streamed")
            || lower.contains("premiered")
        {
            if self.published_text.is_none() {
                self.published_text = Some(text);
            }
        } else if self.channel_name.is_empty() {
            self.channel_name = text;
        }
        false
    }

    fn finish(mut self) -> (String, Option<u64>, Option<String>, bool) {
        if self.channel_name.is_empty() {
            "Unknown Channel".clone_into(&mut self.channel_name);
        }
        (
            self.channel_name,
            self.view_count,
            self.published_text,
            self.is_live,
        )
    }
}

fn extract_lockup_metadata_rows(
    meta: Option<&Value>,
    channel_id: &mut Option<ChannelId>,
) -> (String, Option<u64>, Option<String>, bool, bool) {
    let Some(rows) = meta
        .and_then(|m| m.pointer("/metadata/contentMetadataViewModel/metadataRows"))
        .and_then(Value::as_array)
    else {
        return ("Unknown Channel".to_owned(), None, None, false, false);
    };

    let mut acc = MetadataAccumulator::default();
    let mut is_members_only = false;
    for (row_idx, row) in rows.iter().enumerate() {
        if let Some(badges) = row.get("badges").and_then(Value::as_array)
            && badge_array_has_members_only(badges)
        {
            is_members_only = true;
        }
        let Some(parts) = row.get("metadataParts").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if let Some(badge) = part.get("badge")
                && badge_array_has_members_only(std::slice::from_ref(badge))
            {
                is_members_only = true;
            }
            let Some(text) = part.get("text").and_then(extract_text) else {
                continue;
            };
            if acc.ingest(text, row_idx == 0) && channel_id.is_none() {
                *channel_id = part
                    .pointer("/text/commandRuns/0/onTap/innertubeCommand/browseEndpoint/browseId")
                    .and_then(Value::as_str)
                    .and_then(|s| ChannelId::new(s).ok());
            }
        }
    }

    let (channel_name, view_count, published_text, is_live) = acc.finish();
    (
        channel_name,
        view_count,
        published_text,
        is_live,
        is_members_only,
    )
}

fn extract_lockup_thumbnail_overlays(
    thumb_vm: Option<&Value>,
    is_live: &mut bool,
    is_short: &mut bool,
) -> Option<u64> {
    let mut duration_secs = None;
    let overlays = thumb_vm
        .and_then(|t| t.get("overlays"))
        .and_then(Value::as_array)?;

    for overlay in overlays {
        let Some(badges) = overlay
            .pointer("/thumbnailOverlayBadgeViewModel/thumbnailBadges")
            .or_else(|| overlay.pointer("/thumbnailBottomOverlayViewModel/badges"))
            .and_then(Value::as_array)
        else {
            continue;
        };
        for badge in badges {
            let Some(vm) = badge.get("thumbnailBadgeViewModel") else {
                continue;
            };
            let style = vm
                .get("badgeStyle")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_uppercase();
            if style.contains(LIVE_BADGE_LABEL) {
                *is_live = true;
            }
            if let Some(text) = vm.get("text").and_then(Value::as_str) {
                if text.eq_ignore_ascii_case(LIVE_BADGE_LABEL) {
                    *is_live = true;
                } else if text.eq_ignore_ascii_case(SHORTS_BADGE_LABEL) {
                    *is_short = true;
                } else if duration_secs.is_none() {
                    duration_secs = parse_duration_secs(text);
                }
            }
        }
    }

    duration_secs
}

fn parse_lockup_view_model(obj: &Value) -> Option<VideoSummary> {
    if is_non_video_lockup(obj) {
        return None;
    }

    let id = extract_lockup_video_id(obj)?;
    let meta = obj.pointer("/metadata/lockupMetadataViewModel");
    let title = meta
        .and_then(|m| m.get("title"))
        .and_then(extract_text)
        .unwrap_or_else(|| id.as_str().to_owned());

    let channel_avatar_url = meta
        .and_then(|m| m.pointer("/image/decoratedAvatarViewModel/avatar/avatarViewModel/image"))
        .and_then(best_thumbnail_url);

    let mut channel_id = meta.and_then(|m| {
        m.pointer("/image/decoratedAvatarViewModel/rendererContext/commandContext/onTap/innertubeCommand/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .and_then(|s| ChannelId::new(s).ok())
    });

    let (channel_name, view_count, published_text, mut is_live, is_members_only) =
        extract_lockup_metadata_rows(meta, &mut channel_id);

    let thumb_vm = obj.pointer("/contentImage/thumbnailViewModel");
    let thumbnail_url = thumb_vm
        .and_then(|t| t.get("image"))
        .and_then(best_thumbnail_url)
        .unwrap_or_else(|| id.default_thumbnail_url());

    let mut is_short = obj
        .pointer("/rendererContext/commandContext/onTap/innertubeCommand/reelWatchEndpoint")
        .is_some();
    let duration_secs = extract_lockup_thumbnail_overlays(thumb_vm, &mut is_live, &mut is_short);

    Some(VideoSummary {
        id,
        title,
        channel_name,
        channel_id,
        channel_avatar_url,
        thumbnail_url,
        duration_secs,
        view_count,
        published_text,
        is_live,
        is_short,
        is_members_only,
    })
}

fn parse_tile_renderer(obj: &Value) -> Option<VideoSummary> {
    let raw_id = obj
        .pointer("/onSelectCommand/watchEndpoint/videoId")
        .or_else(|| obj.get("contentId"))
        .and_then(Value::as_str)?;
    let id = VideoId::parse(raw_id).ok()?;

    let meta = obj.pointer("/metadata/tileMetadataRenderer");
    let title = meta
        .and_then(|m| m.get("title"))
        .and_then(extract_text)
        .unwrap_or_else(|| id.as_str().to_owned());

    let mut acc = MetadataAccumulator::default();
    if let Some(lines) = meta.and_then(|m| m.get("lines")).and_then(Value::as_array) {
        for (line_idx, line) in lines.iter().enumerate() {
            let Some(items) = line
                .pointer("/lineRenderer/items")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for item in items {
                if let Some(text) = item.pointer("/lineItemRenderer/text").and_then(extract_text) {
                    acc.ingest(text, line_idx == 0);
                }
            }
        }
    }
    let (channel_name, view_count, published_text, is_live) = acc.finish();

    let header = obj.pointer("/header/tileHeaderRenderer");
    let thumbnail_url = header
        .and_then(|h| h.get("thumbnail"))
        .and_then(best_thumbnail_url)
        .unwrap_or_else(|| id.default_thumbnail_url());
    let mut duration_secs = None;
    let (header_live, is_short, header_members) = header.map_or((false, false, false), |h| {
        extract_renderer_flags(h, &mut duration_secs)
    });
    let meta_members = meta
        .and_then(|m| m.get("badges"))
        .and_then(Value::as_array)
        .is_some_and(|b| badge_array_has_members_only(b));

    Some(VideoSummary {
        id,
        title,
        channel_name,
        channel_id: None,
        channel_avatar_url: None,
        thumbnail_url,
        duration_secs,
        view_count,
        published_text,
        is_live: is_live || header_live,
        is_short,
        is_members_only: header_members || meta_members,
    })
}

fn parse_account_renderer(obj: &Value, handle_key: &str) -> Option<YouTubeAccountProfile> {
    let display_name = obj
        .get("accountName")
        .and_then(extract_text)
        .filter(|s| !s.is_empty())?;
    let handle = obj.get(handle_key).and_then(extract_text);
    let avatar_url = obj.get("accountPhoto").and_then(best_thumbnail_url);
    Some(YouTubeAccountProfile {
        channel_id: None,
        display_name,
        handle,
        avatar_url,
    })
}

/// Extracts the signed-in [`YouTubeAccountProfile`] from an `InnerTube` `account/account_menu` response.
pub fn parse_account_menu_profile(root: &Value) -> Option<YouTubeAccountProfile> {
    find_object_by_key(root, "activeAccountHeaderRenderer")
        .and_then(|h| parse_account_renderer(h, "channelHandle"))
        .or_else(|| {
            find_object_by_key(root, "accountItemRenderer")
                .and_then(|i| parse_account_renderer(i, "accountByline"))
        })
}

/// Recursively collects deduplicated subscribed channels from an `InnerTube` `FEchannels` response.
pub fn parse_subscribed_channels(root: &Value, now_unix: i64) -> Vec<Subscription> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    walk_subscribed_channels(root, now_unix, &mut out, &mut seen);
    out
}

fn walk_subscribed_channels(
    value: &Value,
    now_unix: i64,
    out: &mut Vec<Subscription>,
    seen: &mut HashSet<String>,
) {
    match value {
        Value::Object(map) => {
            if map.keys().any(|k| is_ad_key(k)) {
                return;
            }
            if let Some(sub) = parse_channel_subscription_object(map, now_unix) {
                if seen.insert(sub.channel_id.as_str().to_owned()) {
                    out.push(sub);
                }
                return;
            }
            for (k, v) in map {
                if !is_ad_key(k) {
                    walk_subscribed_channels(v, now_unix, out, seen);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                walk_subscribed_channels(item, now_unix, out, seen);
            }
        }
        _ => {}
    }
}

fn parse_channel_subscription_object(
    map: &serde_json::Map<String, Value>,
    now_unix: i64,
) -> Option<Subscription> {
    if let Some(ch) = map
        .get("channelRenderer")
        .or_else(|| map.get("gridChannelRenderer"))
    {
        let raw_id = ch
            .get("channelId")
            .or_else(|| ch.pointer("/navigationEndpoint/browseEndpoint/browseId"))
            .and_then(Value::as_str)?;
        let channel_id = ChannelId::new(raw_id).ok()?;
        let channel_name = ch
            .get("title")
            .and_then(extract_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| raw_id.to_owned());
        let avatar_url = ch.get("thumbnail").and_then(best_thumbnail_url);
        return Some(Subscription {
            channel_id,
            channel_name,
            avatar_url,
            subscribed_at: now_unix,
        });
    }

    if let Some(tile) = map.get("tileRenderer") {
        let raw_id = tile
            .pointer("/onSelectCommand/browseEndpoint/browseId")
            .and_then(Value::as_str)
            .filter(|id| id.starts_with("UC"))?;
        let channel_id = ChannelId::new(raw_id).ok()?;
        let channel_name = tile
            .pointer("/metadata/tileMetadataRenderer/title")
            .and_then(extract_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| raw_id.to_owned());
        let avatar_url = tile
            .pointer("/header/tileHeaderRenderer/thumbnail")
            .and_then(best_thumbnail_url);
        return Some(Subscription {
            channel_id,
            channel_name,
            avatar_url,
            subscribed_at: now_unix,
        });
    }

    None
}

fn parse_reel_item_renderer(obj: &Value) -> Option<VideoSummary> {
    let raw_id = obj.get("videoId").and_then(Value::as_str)?;
    let id = VideoId::parse(raw_id).ok()?;

    let title = obj
        .get("headline")
        .or_else(|| obj.get("title"))
        .and_then(extract_text)
        .unwrap_or_else(|| id.as_str().to_owned());

    let thumbnail_url = obj
        .get("thumbnail")
        .and_then(best_thumbnail_url)
        .unwrap_or_else(|| id.default_thumbnail_url());

    let view_count = obj
        .get("viewCountText")
        .and_then(extract_text)
        .and_then(|t| parse_count(&t));

    Some(VideoSummary {
        id,
        title,
        channel_name: "YouTube Shorts".to_owned(),
        channel_id: None,
        channel_avatar_url: None,
        thumbnail_url,
        duration_secs: None,
        view_count,
        published_text: None,
        is_live: false,
        is_short: true,
        is_members_only: false,
    })
}

fn parse_shorts_lockup_view_model(obj: &Value) -> Option<VideoSummary> {
    let raw_id = obj
        .pointer("/onTap/innertubeCommand/reelWatchEndpoint/videoId")
        .and_then(Value::as_str)?;
    let id = VideoId::parse(raw_id).ok()?;

    let title = obj
        .pointer("/overlayMetadata/primaryText")
        .and_then(extract_text)
        .unwrap_or_else(|| id.as_str().to_owned());

    let view_count = obj
        .pointer("/overlayMetadata/secondaryText")
        .and_then(extract_text)
        .and_then(|t| parse_count(&t));

    let thumbnail_url = obj
        .get("thumbnail")
        .and_then(best_thumbnail_url)
        .unwrap_or_else(|| id.default_thumbnail_url());

    Some(VideoSummary {
        id,
        title,
        channel_name: "YouTube Shorts".to_owned(),
        channel_id: None,
        channel_avatar_url: None,
        thumbnail_url,
        duration_secs: None,
        view_count,
        published_text: None,
        is_live: false,
        is_short: true,
        is_members_only: false,
    })
}

fn extract_channel_id_from_runs(value: &Value) -> Option<ChannelId> {
    let runs = value.get("runs").and_then(Value::as_array)?;
    for run in runs {
        if let Some(browse_id) = run
            .pointer("/navigationEndpoint/browseEndpoint/browseId")
            .and_then(Value::as_str)
            && let Ok(id) = ChannelId::new(browse_id)
        {
            return Some(id);
        }
        if let Some(canonical) = run
            .pointer("/navigationEndpoint/browseEndpoint/canonicalBaseUrl")
            .and_then(Value::as_str)
        {
            let trimmed = canonical.trim_start_matches('/');
            if let Ok(id) = ChannelId::new(trimmed) {
                return Some(id);
            }
        }
    }
    None
}

fn extract_continuation_token(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            if map.keys().any(|k| is_ad_key(k)) {
                return None;
            }
            if let Some(token) = map
                .get("continuationItemRenderer")
                .and_then(|c| c.pointer("/continuationEndpoint/continuationCommand/token"))
                .and_then(Value::as_str)
            {
                return Some(token.to_owned());
            }
            if let Some(token) = map
                .get("nextContinuationData")
                .and_then(|c| c.get("continuation"))
                .and_then(Value::as_str)
            {
                return Some(token.to_owned());
            }
            for (k, v) in map {
                if !is_ad_key(k)
                    && let Some(token) = extract_continuation_token(v)
                {
                    return Some(token);
                }
            }
            None
        }
        Value::Array(arr) => arr.iter().find_map(extract_continuation_token),
        _ => None,
    }
}

fn find_object_by_key<'a>(value: &'a Value, target_key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => {
            if let Some(found) = map.get(target_key) {
                return Some(found);
            }
            for (k, v) in map {
                if !is_ad_key(k)
                    && let Some(found) = find_object_by_key(v, target_key)
                {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => arr
            .iter()
            .find_map(|item| find_object_by_key(item, target_key)),
        _ => None,
    }
}

fn extract_like_count(primary_info: &Value) -> Option<u64> {
    // Modern segmentedLikeDislikeButtonViewModel
    if let Some(vm) = find_object_by_key(primary_info, "likeButtonViewModel") {
        if let Some(title) = find_object_by_key(vm, "buttonViewModel")
            .and_then(|b| b.get("title"))
            .and_then(Value::as_str)
            && let Some(count) = parse_count(title)
        {
            return Some(count);
        }
        if let Some(label) = find_object_by_key(vm, "buttonViewModel")
            .and_then(|b| b.get("accessibilityText"))
            .and_then(Value::as_str)
            && let Some(count) = parse_count(label)
        {
            return Some(count);
        }
    }

    // Legacy segmentedLikeDislikeButtonRenderer / toggleButtonRenderer
    if let Some(toggle) = find_object_by_key(primary_info, "toggleButtonRenderer") {
        if let Some(label) = toggle
            .pointer("/defaultText/accessibility/accessibilityData/label")
            .and_then(Value::as_str)
            && let Some(count) = parse_count(label)
        {
            return Some(count);
        }
        if let Some(text) = toggle.get("defaultText").and_then(extract_text)
            && let Some(count) = parse_count(&text)
        {
            return Some(count);
        }
    }

    None
}

fn extract_chapters_from_next(next_json: &Value, video_duration_secs: Option<f64>) -> Vec<Chapter> {
    let mut raw_chapters: Vec<(f64, String)> = Vec::new();
    collect_chapter_renderers(next_json, &mut raw_chapters);
    build_chapters(raw_chapters, video_duration_secs)
}

fn collect_chapter_renderers(value: &Value, out: &mut Vec<(f64, String)>) {
    match value {
        Value::Object(map) => {
            if let Some(ch) = map.get("chapterRenderer") {
                if let (Some(title), Some(ms)) = (
                    ch.get("title").and_then(extract_text),
                    ch.get("timeRangeStartMillis").and_then(Value::as_u64),
                ) {
                    out.push((ms as f64 / 1000.0, title));
                }
                return;
            }
            for (k, v) in map {
                if !is_ad_key(k) {
                    collect_chapter_renderers(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_chapter_renderers(item, out);
            }
        }
        _ => {}
    }
}

/// Parses a `YouTube` autocomplete JSON array (`["query", ["s1", "s2", ...]]`) into up to 8
/// deduplicated suggestion strings.
pub fn parse_search_suggestions(root: &Value) -> Vec<String> {
    let Some(items) = root.get(1).and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(raw) = item.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_owned());
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

/// Extracts personalized topic filter chips (`chipCloudChipRenderer`) from a Home `/browse` response.
pub fn extract_home_chips(root: &Value) -> Vec<HomeFeedChip> {
    let mut chips = Vec::new();
    let mut seen = HashSet::new();
    collect_home_chips(root, &mut chips, &mut seen);
    chips
}

fn collect_home_chips(value: &Value, out: &mut Vec<HomeFeedChip>, seen: &mut HashSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(chip) = map.get("chipCloudChipRenderer") {
                if let Some(label) = chip.get("text").and_then(extract_text) {
                    let trimmed = label.trim().to_owned();
                    let lower = trimmed.to_ascii_lowercase();
                    if !trimmed.is_empty()
                        && lower != "custom feed"
                        && seen.insert(lower)
                    {
                        let continuation = chip
                            .pointer("/navigationEndpoint/continuationCommand/token")
                            .or_else(|| chip.pointer("/onSelectCommand/continuationCommand/token"))
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let selected = chip
                            .get("isSelected")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        // Keep "All" (which resets to default Home) or chips with a real continuation token.
                        if selected || continuation.is_some() || trimmed.eq_ignore_ascii_case("all") {
                            out.push(HomeFeedChip {
                                label: trimmed,
                                continuation,
                                selected,
                            });
                        }
                    }
                }
                return;
            }
            for (k, v) in map {
                if !is_ad_key(k) {
                    collect_home_chips(v, out, seen);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_home_chips(item, out, seen);
            }
        }
        _ => {}
    }
}

/// Extracts the explicit `logged_in` boolean from `YouTube`'s `responseContext.serviceTrackingParams`,
/// returning `None` when the field is absent.
pub fn response_logged_in_state(root: &Value) -> Option<bool> {
    let services = root
        .pointer("/responseContext/serviceTrackingParams")
        .and_then(Value::as_array)?;
    for service in services {
        let Some(params) = service.get("params").and_then(Value::as_array) else {
            continue;
        };
        for param in params {
            if param.get("key").and_then(Value::as_str) == Some("logged_in") {
                return match param.get("value").and_then(Value::as_str) {
                    Some("1") => Some(true),
                    Some("0") => Some(false),
                    _ => None,
                };
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_search_items_json() -> Value {
        json!([
            {
                "adSlotRenderer": {
                    "fulfillmentContent": {
                        "fulfilledLayout": {
                            "inFeedAdLayoutRenderer": {
                                "videoRenderer": {
                                    "videoId": "adVideo1234",
                                    "title": { "simpleText": "Buy Now Ad" }
                                }
                            }
                        }
                    }
                }
            },
            {
                "promotedSparklesWebRenderer": {
                    "videoRenderer": {
                        "videoId": "promo123456",
                        "title": { "simpleText": "Promoted Junk" }
                    }
                }
            },
            {
                "videoRenderer": {
                    "videoId": "dQw4w9WgXcQ",
                    "title": { "runs": [{ "text": "Rust GPUI Deep Dive" }] },
                    "ownerText": {
                        "runs": [{
                            "text": "Systems Dev",
                            "navigationEndpoint": { "browseEndpoint": { "browseId": "UC1234567890abcdef" } }
                        }]
                    },
                    "channelThumbnailSupportedRenderers": {
                        "channelThumbnailWithLinkRenderer": {
                            "thumbnail": { "thumbnails": [{ "url": "//yt3.ggpht.com/avatar.jpg", "width": 68, "height": 68 }] }
                        }
                    },
                    "thumbnail": {
                        "thumbnails": [
                            { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/mqdefault.jpg", "width": 320, "height": 180 },
                            { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg", "width": 480, "height": 360 }
                        ]
                    },
                    "lengthText": { "simpleText": "14:25" },
                    "viewCountText": { "simpleText": "1,234,567 views" },
                    "publishedTimeText": { "simpleText": "2 weeks ago" }
                }
            },
            {
                "videoRenderer": {
                    "videoId": "liveVid1234",
                    "title": { "simpleText": "24/7 Lofi Coding Radio" },
                    "ownerText": { "runs": [{ "text": "Lofi Beats" }] },
                    "viewCountText": { "runs": [{ "text": "12.4K" }, { "text": " watching" }] },
                    "badges": [{
                        "metadataBadgeRenderer": {
                            "style": "BADGE_STYLE_TYPE_LIVE_NOW",
                            "label": LIVE_BADGE_LABEL
                        }
                    }]
                }
            },
            {
                "videoRenderer": {
                    "videoId": "shortVid123",
                    "title": { "simpleText": "60s Rust Tip" },
                    "ownerText": { "runs": [{ "text": "Rust Quick" }] },
                    "navigationEndpoint": { "reelWatchEndpoint": { "videoId": "shortVid123" } }
                }
            }
        ])
    }

    fn sample_search_response_json() -> Value {
        json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [
                                { "itemSectionRenderer": { "contents": sample_search_items_json() } },
                                {
                                    "continuationItemRenderer": {
                                        "continuationEndpoint": {
                                            "continuationCommand": { "token": "NEXT_PAGE_TOKEN_XYZ" }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn parses_search_results_and_skips_all_ads() {
        let sample = sample_search_response_json();

        let page = parse_search_response("rust gpui", &sample);
        assert_eq!(page.query, "rust gpui");
        assert_eq!(page.continuation.as_deref(), Some("NEXT_PAGE_TOKEN_XYZ"));
        assert_eq!(page.items.len(), 3);

        let first = &page.items[0];
        assert_eq!(first.id.as_str(), "dQw4w9WgXcQ");
        assert_eq!(first.title, "Rust GPUI Deep Dive");
        assert_eq!(first.channel_name, "Systems Dev");
        assert_eq!(
            first.channel_id.as_ref().map(ChannelId::as_str),
            Some("UC1234567890abcdef")
        );
        assert_eq!(
            first.channel_avatar_url.as_deref(),
            Some("https://yt3.ggpht.com/avatar.jpg")
        );
        assert_eq!(
            first.thumbnail_url,
            "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg"
        );
        assert_eq!(first.duration_secs, Some(865));
        assert_eq!(first.view_count, Some(1_234_567));
        assert_eq!(first.published_text.as_deref(), Some("2 weeks ago"));
        assert!(!first.is_live);
        assert!(!first.is_short);

        let live = &page.items[1];
        assert_eq!(live.id.as_str(), "liveVid1234");
        assert!(live.is_live);
        assert_eq!(live.view_count, Some(12_400));

        let short = &page.items[2];
        assert_eq!(short.id.as_str(), "shortVid123");
        assert!(short.is_short);
    }

    fn sample_lockup_browse_json() -> Value {
        let video_lockup = json!({
            "contentId": "abcDEF12345",
            "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
            "contentImage": {
                "thumbnailViewModel": {
                    "image": {
                        "sources": [{ "url": "https://i.ytimg.com/vi/abcDEF12345/maxresdefault.jpg", "width": 1280, "height": 720 }]
                    },
                    "overlays": [{
                        "thumbnailOverlayBadgeViewModel": {
                            "thumbnailBadges": [{ "thumbnailBadgeViewModel": { "text": "1:05:10" } }]
                        }
                    }]
                }
            },
            "metadata": {
                "lockupMetadataViewModel": {
                    "title": { "content": "Building Native macOS Apps in Rust" },
                    "image": {
                        "decoratedAvatarViewModel": {
                            "avatar": {
                                "avatarViewModel": {
                                    "image": { "sources": [{ "url": "https://yt3.ggpht.com/ch.png", "width": 88, "height": 88 }] }
                                }
                            },
                            "rendererContext": {
                                "commandContext": {
                                    "onTap": { "innertubeCommand": { "browseEndpoint": { "browseId": "UCmacRustChannel01" } } }
                                }
                            }
                        }
                    },
                    "metadata": {
                        "contentMetadataViewModel": {
                            "metadataRows": [
                                { "metadataParts": [{ "text": { "content": "Rust Native" } }] },
                                { "metadataParts": [{ "text": { "content": "420K views" } }, { "text": { "content": "3 days ago" } }] }
                            ]
                        }
                    }
                }
            }
        });

        json!({
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "richGridRenderer": {
                                    "contents": [
                                        { "richItemRenderer": { "content": { "lockupViewModel": video_lockup } } },
                                        {
                                            "richItemRenderer": {
                                                "content": {
                                                    "lockupViewModel": {
                                                        "contentId": "PL1234567890",
                                                        "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST"
                                                    }
                                                }
                                            }
                                        }
                                    ]
                                }
                            }
                        }
                    }]
                }
            }
        })
    }

    #[test]
    fn parses_lockup_view_model_for_trending_and_related() {
        let sample = sample_lockup_browse_json();

        let videos = parse_video_list(&sample);
        assert_eq!(videos.len(), 1);
        let v = &videos[0];
        assert_eq!(v.id.as_str(), "abcDEF12345");
        assert_eq!(v.title, "Building Native macOS Apps in Rust");
        assert_eq!(v.channel_name, "Rust Native");
        assert_eq!(
            v.channel_id.as_ref().map(ChannelId::as_str),
            Some("UCmacRustChannel01")
        );
        assert_eq!(v.duration_secs, Some(3910));
        assert_eq!(v.view_count, Some(420_000));
        assert_eq!(v.published_text.as_deref(), Some("3 days ago"));
    }

    fn sample_video_details_next_json() -> Value {
        let primary_info = json!({
            "title": { "runs": [{ "text": "Awesome Video" }] },
            "viewCount": { "videoViewCountRenderer": { "viewCount": { "simpleText": "540,210 views" } } },
            "relativeDateText": { "simpleText": "5 days ago" },
            "videoActions": {
                "menuRenderer": {
                    "topLevelButtons": [{
                        "segmentedLikeDislikeButtonViewModel": {
                            "likeButtonViewModel": {
                                "likeButtonViewModel": {
                                    "toggleButtonViewModel": {
                                        "toggleButtonViewModel": {
                                            "defaultButtonViewModel": { "buttonViewModel": { "title": "32K" } }
                                        }
                                    }
                                }
                            }
                        }
                    }]
                }
            }
        });
        let secondary_info = json!({
            "owner": {
                "videoOwnerRenderer": {
                    "title": { "runs": [{ "text": "Creator Name" }] },
                    "subscriberCountText": { "simpleText": "1.2M subscribers" },
                    "navigationEndpoint": { "browseEndpoint": { "browseId": "UCcreator00000001" } }
                }
            },
            "attributedDescription": { "content": "Full video description\n0:00 Start\n1:30 Middle" }
        });
        let related_results = json!([
            {
                "compactVideoRenderer": {
                    "videoId": "relVideo123",
                    "title": { "simpleText": "Related Tutorial" },
                    "longBylineText": { "runs": [{ "text": "Other Channel" }] },
                    "lengthText": { "simpleText": "8:12" },
                    "viewCountText": { "simpleText": "95K views" }
                }
            },
            {
                "adSlotRenderer": {
                    "compactVideoRenderer": { "videoId": "adRelated12", "title": { "simpleText": "Should Be Skipped" } }
                }
            }
        ]);
        let chapters = json!([
            { "chapterRenderer": { "title": { "simpleText": "Intro" }, "timeRangeStartMillis": 0 } },
            { "chapterRenderer": { "title": { "simpleText": "Main Topic" }, "timeRangeStartMillis": 90_000 } }
        ]);

        json!({
            "contents": {
                "twoColumnWatchNextResults": {
                    "results": {
                        "results": {
                            "contents": [
                                { "videoPrimaryInfoRenderer": primary_info },
                                { "videoSecondaryInfoRenderer": secondary_info }
                            ]
                        }
                    },
                    "secondaryResults": { "secondaryResults": { "results": related_results } }
                }
            },
            "playerOverlays": {
                "playerOverlayRenderer": {
                    "decoratedPlayerBarRenderer": {
                        "decoratedPlayerBarRenderer": {
                            "playerBar": {
                                "multiMarkersPlayerBarRenderer": {
                                    "markersMap": [{ "key": "DESCRIPTION_CHAPTERS", "value": { "chapters": chapters } }]
                                }
                            }
                        }
                    }
                }
            }
        })
    }

    #[test]
    fn parses_video_details_with_chapters_and_related() {
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let next_json = sample_video_details_next_json();
        let player_json = json!({
            "videoDetails": {
                "lengthSeconds": "300",
                "keywords": ["rust", "youtube", "gpui"]
            }
        });

        let details = parse_video_details(&id, Some(&next_json), Some(&player_json))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(details.summary.title, "Awesome Video");
        assert_eq!(details.summary.channel_name, "Creator Name");
        assert_eq!(details.summary.view_count, Some(540_210));
        assert_eq!(details.summary.duration_secs, Some(300));
        assert_eq!(details.like_count, Some(32_000));
        assert_eq!(
            details.subscriber_count_text.as_deref(),
            Some("1.2M subscribers")
        );
        assert_eq!(details.keywords, vec!["rust", "youtube", "gpui"]);
        assert_eq!(details.chapters.len(), 2);
        assert_eq!(details.chapters[0].title, "Intro");
        assert_eq!(details.chapters[0].end_secs, Some(90.0));
        assert_eq!(details.chapters[1].title, "Main Topic");
        assert_eq!(details.chapters[1].end_secs, Some(300.0));
        assert_eq!(details.related.len(), 1);
        assert_eq!(details.related[0].id.as_str(), "relVideo123");
    }

    #[test]
    fn parses_channel_details_and_backfills_video_owner() {
        let cid = ChannelId::new("@rustlang").unwrap_or_else(|e| panic!("{e}"));
        let sample = json!({
            "metadata": {
                "channelMetadataRenderer": {
                    "externalId": "UCaYhcUwRBNscFNUKTjgPFiA",
                    "title": "Rust",
                    "description": "The official Rust programming language channel."
                }
            },
            "header": {
                "pageHeaderRenderer": {
                    "content": {
                        "pageHeaderViewModel": {
                            "image": {
                                "decoratedAvatarViewModel": {
                                    "avatar": {
                                        "avatarViewModel": {
                                            "image": {
                                                "sources": [{ "url": "https://yt3.ggpht.com/rust.jpg", "width": 176, "height": 176 }]
                                            }
                                        }
                                    }
                                }
                            },
                            "metadata": {
                                "contentMetadataViewModel": {
                                    "metadataRows": [
                                        { "metadataParts": [{ "text": { "content": "@rustlang" } }] },
                                        { "metadataParts": [{ "text": { "content": "150K subscribers" } }] }
                                    ]
                                }
                            }
                        }
                    }
                }
            },
            "contents": {
                "twoColumnBrowseResultsRenderer": {
                    "tabs": [{
                        "tabRenderer": {
                            "content": {
                                "richGridRenderer": {
                                    "contents": [{
                                        "richItemRenderer": {
                                            "content": {
                                                "videoRenderer": {
                                                    "videoId": "rustConf202",
                                                    "title": { "simpleText": "RustConf Keynote" },
                                                    "lengthText": { "simpleText": "45:00" }
                                                }
                                            }
                                        }
                                    }]
                                }
                            }
                        }
                    }]
                }
            }
        });

        let details = parse_channel_details(&cid, &sample).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(details.id.as_str(), "UCaYhcUwRBNscFNUKTjgPFiA");
        assert_eq!(details.name, "Rust");
        assert_eq!(details.handle.as_deref(), Some("@rustlang"));
        assert_eq!(
            details.subscriber_count_text.as_deref(),
            Some("150K subscribers")
        );
        assert_eq!(details.videos.len(), 1);
        assert_eq!(details.videos[0].channel_name, "Rust");
        assert_eq!(
            details.videos[0].channel_id.as_ref().map(ChannelId::as_str),
            Some("UCaYhcUwRBNscFNUKTjgPFiA")
        );
    }

    #[test]
    fn skips_sponsored_badge_but_keeps_regular_badges() {
        let sample = json!([
            {
                "videoRenderer": {
                    "videoId": "keep4KVideo",
                    "title": { "simpleText": "4K Nature Documentary" },
                    "ownerText": { "runs": [{ "text": "Nature HD" }] },
                    "badges": [
                        { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "4K" } },
                        { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "CC" } }
                    ]
                }
            },
            {
                "videoRenderer": {
                    "videoId": "skipAdVideo",
                    "title": { "simpleText": "Sponsored Product" },
                    "ownerText": { "runs": [{ "text": "Ad Co" }] },
                    "badges": [
                        { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_AD", "label": "Sponsored" } }
                    ]
                }
            }
        ]);

        let items = parse_video_list(&sample);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id.as_str(), "keep4KVideo");
    }

    #[test]
    fn video_details_falls_back_to_description_chapters() {
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let player_json = json!({
            "videoDetails": {
                "title": "Rust Tutorial",
                "author": "Dev",
                "lengthSeconds": "600",
                "shortDescription": "Learn Rust fast!\n0:00 Setup\n2:00 Ownership\n5:30 Async"
            }
        });

        let details =
            parse_video_details(&id, None, Some(&player_json)).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(details.chapters.len(), 3);
        assert_eq!(details.chapters[0].title, "Setup");
        assert_eq!(details.chapters[1].title, "Ownership");
        assert_eq!(details.chapters[2].title, "Async");
        assert_eq!(details.chapters[2].end_secs, Some(600.0));
    }

    #[test]
    fn extracts_logged_in_state_from_response_context() {
        let logged_in = json!({
            "responseContext": {
                "serviceTrackingParams": [
                    { "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "1" }] }
                ]
            }
        });
        assert_eq!(response_logged_in_state(&logged_in), Some(true));

        let logged_out = json!({
            "responseContext": {
                "serviceTrackingParams": [
                    { "service": "GFEEDBACK", "params": [{ "key": "logged_in", "value": "0" }] }
                ]
            }
        });
        assert_eq!(response_logged_in_state(&logged_out), Some(false));

        assert_eq!(response_logged_in_state(&json!({})), None);
    }

    #[test]
    fn extracts_home_topic_chips_and_skips_custom_feed_modal() {
        let sample = json!({
            "header": {
                "feedFilterChipBarRenderer": {
                    "contents": [
                        {
                            "chipCloudChipRenderer": {
                                "text": { "simpleText": "Custom feed" },
                                "navigationEndpoint": { "continuationCommand": { "token": "tok_custom" } }
                            }
                        },
                        {
                            "chipCloudChipRenderer": {
                                "text": { "simpleText": "All" },
                                "isSelected": true
                            }
                        },
                        {
                            "chipCloudChipRenderer": {
                                "text": { "runs": [{ "text": "Computer programming" }] },
                                "navigationEndpoint": { "continuationCommand": { "token": "tok_prog" } }
                            }
                        },
                        {
                            "chipCloudChipRenderer": {
                                "text": { "simpleText": "Computer programming" },
                                "navigationEndpoint": { "continuationCommand": { "token": "tok_dup" } }
                            }
                        }
                    ]
                }
            }
        });

        let chips = extract_home_chips(&sample);
        assert_eq!(chips.len(), 2);
        assert_eq!(chips[0].label, "All");
        assert!(chips[0].selected);
        assert_eq!(chips[0].continuation, None);
        assert_eq!(chips[1].label, "Computer programming");
        assert_eq!(chips[1].continuation.as_deref(), Some("tok_prog"));
    }

    #[test]
    fn parses_deduplicates_and_caps_search_suggestions() {
        let sample = json!([
            "nhac chill",
            [
                "nhạc chill",
                "NHẠC CHILL",
                "nhac chill nhe nhang",
                "   ",
                "s3",
                "s4",
                "s5",
                "s6",
                "s7",
                "s8",
                "s9-overflow"
            ]
        ]);
        let parsed = parse_search_suggestions(&sample);
        assert_eq!(parsed.len(), 8);
        assert_eq!(parsed[0], "nhạc chill");
        assert_eq!(parsed[1], "nhac chill nhe nhang");
        assert!(!parsed.iter().any(|s| s == "s9-overflow"));
        assert_eq!(parse_search_suggestions(&json!({})), Vec::<String>::new());
    }

    #[test]
    fn parses_tvhtml5_lockup_bottom_overlay_tile_renderer_and_account_menu() {
        let tv_feed = json!({
            "contents": [
                {
                    "lockupViewModel": {
                        "contentId": "dQw4w9WgXcQ",
                        "metadata": {
                            "lockupMetadataViewModel": {
                                "title": { "content": "TV Lockup Video" },
                                "metadata": {
                                    "contentMetadataViewModel": {
                                        "metadataRows": [
                                            { "metadataParts": [{ "text": { "content": "TV Creator" } }] },
                                            { "metadataParts": [{ "text": { "content": "12K views" } }, { "text": { "content": "2 days ago" } }] }
                                        ]
                                    }
                                }
                            }
                        },
                        "contentImage": {
                            "thumbnailViewModel": {
                                "overlays": [
                                    {
                                        "thumbnailBottomOverlayViewModel": {
                                            "badges": [
                                                { "thumbnailBadgeViewModel": { "text": "12:34" } }
                                            ]
                                        }
                                    }
                                ]
                            }
                        }
                    }
                },
                {
                    "tileRenderer": {
                        "contentId": "jNQXAC9IVRw",
                        "metadata": {
                            "tileMetadataRenderer": {
                                "title": { "simpleText": "Me at the zoo" },
                                "lines": [
                                    { "lineRenderer": { "items": [{ "lineItemRenderer": { "text": { "simpleText": "jawed" } } }] } },
                                    { "lineRenderer": { "items": [{ "lineItemRenderer": { "text": { "simpleText": "300M views" } } }] } }
                                ]
                            }
                        }
                    }
                }
            ]
        });

        let videos = parse_video_list(&tv_feed);
        assert_eq!(videos.len(), 2);
        assert_eq!(videos[0].title, "TV Lockup Video");
        assert_eq!(videos[0].duration_secs, Some(754));
        assert_eq!(videos[1].title, "Me at the zoo");
        assert_eq!(videos[1].channel_name, "jawed");

        let menu = json!({
            "actions": [{
                "openPopupAction": {
                    "popup": {
                        "multiPageMenuRenderer": {
                            "header": {
                                "activeAccountHeaderRenderer": {
                                    "accountName": { "simpleText": "Amber" },
                                    "channelHandle": { "simpleText": "@amber" }
                                }
                            }
                        }
                    }
                }
            }]
        });
        let profile = parse_account_menu_profile(&menu).unwrap_or_else(|| panic!("expected profile"));
        assert_eq!(profile.display_name, "Amber");
        assert_eq!(profile.handle.as_deref(), Some("@amber"));
    }

    #[test]
    fn parses_subscribed_channels_from_fechannels() {
        let channels_json = json!({
            "items": [
                {
                    "channelRenderer": {
                        "channelId": "UC_sub_one_0001",
                        "title": { "simpleText": "Rust Channel" }
                    }
                },
                {
                    "tileRenderer": {
                        "onSelectCommand": { "browseEndpoint": { "browseId": "UC_sub_two_0002" } },
                        "metadata": {
                            "tileMetadataRenderer": { "title": { "simpleText": "TV Sub Channel" } }
                        }
                    }
                }
            ]
        });
        let subs = parse_subscribed_channels(&channels_json, 1_700_000_000);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].channel_name, "Rust Channel");
        assert_eq!(subs[1].channel_name, "TV Sub Channel");
    }

    #[test]
    fn parses_members_only_badge_on_lockup_and_standard_video_renderers() {
        let feed = json!({
            "items": [
                {
                    "lockupViewModel": {
                        "contentId": "rWYvoFV3CeQ",
                        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                        "metadata": {
                            "lockupMetadataViewModel": {
                                "title": { "content": "Members Lockup Video" },
                                "metadata": {
                                    "contentMetadataViewModel": {
                                        "metadataRows": [
                                            { "metadataParts": [{ "text": { "content": "8 days ago" } }] },
                                            { "badges": [{ "badgeViewModel": { "badgeText": "Members only", "badgeStyle": "BADGE_MEMBERS_ONLY" } }] }
                                        ]
                                    }
                                }
                            }
                        }
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "bpYRN289LD8",
                        "title": { "simpleText": "Members Standard Video" },
                        "badges": [
                            { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_MEMBERS_ONLY", "label": "Members only" } }
                        ]
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "dQw4w9WgXcQ",
                        "title": { "simpleText": "Public Video" },
                        "badges": [
                            { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_SIMPLE", "label": "4K" } }
                        ]
                    }
                }
            ]
        });

        let videos = parse_video_list(&feed);
        assert_eq!(videos.len(), 3);
        assert!(videos[0].is_members_only);
        assert!(videos[1].is_members_only);
        assert!(!videos[2].is_members_only);
    }

    #[test]
    fn parses_locale_region_from_posix_bcp47_and_macos_formats() {
        assert_eq!(parse_locale_region("vi_VN.UTF-8").as_deref(), Some("VN"));
        assert_eq!(parse_locale_region("en_VN").as_deref(), Some("VN"));
        assert_eq!(parse_locale_region("en_US@rg=vnzzzz").as_deref(), Some("VN"));
        assert_eq!(parse_locale_region("zh-Hans-TW").as_deref(), Some("TW"));
        assert_eq!(parse_locale_region("ja_JP.UTF-8").as_deref(), Some("JP"));
        assert_eq!(parse_locale_region("fr_FR@euro").as_deref(), Some("FR"));
        assert_eq!(parse_locale_region("C.UTF-8"), None);
        assert_eq!(parse_locale_region("POSIX"), None);
        assert_eq!(parse_locale_region("en"), None);
        assert_eq!(parse_locale_region(""), None);
    }

    #[test]
    fn parses_search_channels_and_videos_from_search_response() {
        let root = json!({
            "contents": [
                {
                    "channelRenderer": {
                        "channelId": "UCi9EpcD2GHmF8kDyyhx_aIg",
                        "title": { "simpleText": "DrNho - Summoners war - Gamer" },
                        "subscriberCountText": { "simpleText": "@DrNhoSwGaming" },
                        "videoCountText": { "simpleText": "20.9K subscribers" },
                        "descriptionSnippet": { "runs": [{ "text": "Summoners War RTA & Guild Siege" }] },
                        "thumbnail": {
                            "thumbnails": [
                                { "url": "//yt3.ggpht.com/avatar-small.jpg", "width": 88, "height": 88 },
                                { "url": "//yt3.ggpht.com/avatar-large.jpg", "width": 176, "height": 176 }
                            ]
                        },
                        "navigationEndpoint": {
                            "browseEndpoint": {
                                "canonicalBaseUrl": "/@DrNhoSwGaming"
                            }
                        }
                    }
                },
                {
                    "videoRenderer": {
                        "videoId": "myQmj1_s_tM",
                        "title": { "runs": [{ "text": "Light vam + Artamiel in Spec" }] },
                        "badges": [
                            { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                        ]
                    }
                }
            ]
        });

        let page = parse_search_response("dr nhọ", &root);
        assert_eq!(page.channels.len(), 1);
        assert_eq!(page.channels[0].id.as_str(), "UCi9EpcD2GHmF8kDyyhx_aIg");
        assert_eq!(page.channels[0].name, "DrNho - Summoners war - Gamer");
        assert_eq!(page.channels[0].handle.as_deref(), Some("@DrNhoSwGaming"));
        assert_eq!(
            page.channels[0].subscriber_count_text.as_deref(),
            Some("20.9K subscribers")
        );
        assert_eq!(
            page.channels[0].avatar_url.as_deref(),
            Some("https://yt3.ggpht.com/avatar-large.jpg")
        );
        assert_eq!(
            page.channels[0].description.as_deref(),
            Some("Summoners War RTA & Guild Siege")
        );
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].is_live);
    }

    #[test]
    fn merge_channel_videos_pins_active_live_streams_first_and_deduplicates() {
        let ch_id = ChannelId::new("UCi9EpcD2GHmF8kDyyhx_aIg").unwrap_or_else(|e| panic!("{e}"));
        let mk = |id: &str, is_live: bool| VideoSummary {
            id: VideoId::parse(id).unwrap_or_else(|e| panic!("{e}")),
            title: id.to_owned(),
            channel_name: "Unknown Channel".to_owned(),
            channel_id: None,
            channel_avatar_url: None,
            thumbnail_url: String::new(),
            duration_secs: None,
            view_count: None,
            published_text: None,
            is_live,
            is_short: false,
            is_members_only: false,
        };

        let uploads = vec![mk("upload00001", false), mk("sharedVod01", false)];
        let streams = vec![
            mk("liveNow0001", true),
            mk("sharedVod01", false),
            mk("pastVod0002", false),
        ];

        let merged = merge_channel_videos(uploads, streams, &ch_id, "DrNho", Some("https://img"));
        let ids: Vec<&str> = merged.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["liveNow0001", "upload00001", "sharedVod01", "pastVod0002"]
        );
        assert_eq!(merged[0].channel_name, "DrNho");
        assert_eq!(merged[0].channel_id.as_ref(), Some(&ch_id));
    }

    #[test]
    fn resolve_system_region_prioritizes_lc_all_and_macos_locale_over_lang() {
        // On macOS, terminal LANG=en_US.UTF-8 must not shadow System Settings AppleLocale.
        assert_eq!(
            resolve_system_region(None, Some("en_US@rg=vnzzzz"), None, Some("en_US.UTF-8")),
            "VN"
        );
        // Explicit LC_ALL still overrides AppleLocale.
        assert_eq!(
            resolve_system_region(
                Some("ja_JP.UTF-8"),
                Some("en_US@rg=vnzzzz"),
                None,
                Some("en_US.UTF-8")
            ),
            "JP"
        );
        // Non-macOS falls back cleanly to LC_MESSAGES / LANG / default US.
        assert_eq!(
            resolve_system_region(None, None, None, Some("vi_VN.UTF-8")),
            "VN"
        );
        assert_eq!(resolve_system_region(None, None, None, None), "US");
    }

    #[test]
    fn extract_channel_streams_videos_ignores_home_tab_fallback() {
        let mk_tab_doc = |title: &str, url: &str, vid: &str| {
            json!({
                "contents": {
                    "twoColumnBrowseResultsRenderer": {
                        "tabs": [{
                            "tabRenderer": {
                                "title": title,
                                "selected": true,
                                "endpoint": {
                                    "browseEndpoint": { "canonicalBaseUrl": url }
                                },
                                "content": {
                                    "richGridRenderer": {
                                        "contents": [{
                                            "videoRenderer": {
                                                "videoId": vid,
                                                "title": { "simpleText": "Live Now" },
                                                "badges": [
                                                    { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                                                ]
                                            }
                                        }]
                                    }
                                }
                            }
                        }]
                    }
                }
            })
        };

        let home_fallback = mk_tab_doc("Home", "/@regularchannel/featured", "featured001");
        assert_eq!(extract_channel_streams_videos(&home_fallback), Vec::new());

        let real_streams_tab = mk_tab_doc("Live", "/@drnho/streams", "myQmj1_s_tM");
        let extracted = extract_channel_streams_videos(&real_streams_tab);
        assert_eq!(extracted.len(), 1);
        assert_eq!(extracted[0].id.as_str(), "myQmj1_s_tM");
    }

    #[test]
    fn merge_channel_videos_drops_foreign_channel_streams() {
        let ch_id = ChannelId::new("UCi9EpcD2GHmF8kDyyhx_aIg").unwrap_or_else(|e| panic!("{e}"));
        let other_id =
            ChannelId::new("UCotherChannel000000001").unwrap_or_else(|e| panic!("{e}"));
        let foreign_live = VideoSummary {
            id: VideoId::parse("foreign0001").unwrap_or_else(|e| panic!("{e}")),
            title: "Other Channel Stream".to_owned(),
            channel_name: "Other".to_owned(),
            channel_id: Some(other_id),
            channel_avatar_url: None,
            thumbnail_url: String::new(),
            duration_secs: None,
            view_count: None,
            published_text: None,
            is_live: true,
            is_short: false,
            is_members_only: false,
        };
        let merged = merge_channel_videos(Vec::new(), vec![foreign_live], &ch_id, "DrNho", None);
        assert_eq!(merged, Vec::new());
    }
}
