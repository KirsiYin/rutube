use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Context, Window};
use gpui_component::theme::{Theme, ThemeMode};
use parking_lot::RwLock;
use rutube_core::{
    AppSettings, ChannelDetails, ChannelId, CookieBrowser, DownloadMode, DownloadProgress,
    DownloadProgressCallback, HomeFeedChip, OAuthTokens, PlaybackStatus, PlayerCommand,
    PlayerSnapshot, ResolvedMedia, SearchResultPage, SponsorBlockProvider, SponsorSegment,
    StreamQuality, StreamResolver, Subscription, VideoDetails, VideoId, VideoRating, VideoSummary,
    WatchHistoryEntry, YouTubeAccountProfile, YouTubeCatalog, YouTubePlaylistSummary,
    YouTubeSyncProvider,
};
use rutube_player::MpvPlayer;
use rutube_storage::{Storage, ThumbnailCache};
use rutube_youtube::{
    CookieSource, KeychainTokenStore, OAuthConfig, YouTubeCookieJar, YouTubeDataApiClient,
    YouTubeServices, export_browser_cookies, refresh_oauth_token, run_desktop_oauth_login,
};
use tracing::{error, info, warn};

use crate::runtime::{ImageLoader, TokioBridge};

pub type WindowHook = Arc<dyn Fn(&mut gpui::App) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Home,
    Search,
    Subscriptions,
    Channel(ChannelId),
    Watch(VideoId),
    WatchLater,
    History,
    Settings,
}

#[derive(Debug, Clone)]
pub struct ToastMessage {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadStatus {
    Downloading,
    Completed(PathBuf),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ActiveDownload {
    pub video_id: VideoId,
    pub title: String,
    pub mode: DownloadMode,
    pub status: DownloadStatus,
    pub percent: Option<f32>,
    pub speed: Option<String>,
    pub eta: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WatchSession {
    pub video_id: VideoId,
    pub initial_summary: Option<VideoSummary>,
    pub details: Option<VideoDetails>,
    pub resolved: Option<ResolvedMedia>,
    pub sponsor_segments: Vec<SponsorSegment>,
    pub selected_quality: StreamQuality,
    pub active_subtitle: Option<usize>,
    pub loading_stream: bool,
    pub loading_details: bool,
    pub stream_error: Option<String>,
    pub description_expanded: bool,
    pub theater_mode: bool,
}

impl WatchSession {
    pub fn new(
        video_id: VideoId,
        summary: Option<VideoSummary>,
        quality: StreamQuality,
    ) -> Self {
        Self {
            video_id,
            initial_summary: summary,
            details: None,
            resolved: None,
            sponsor_segments: Vec::new(),
            selected_quality: quality,
            active_subtitle: None,
            loading_stream: true,
            loading_details: true,
            stream_error: None,
            description_expanded: false,
            theater_mode: false,
        }
    }

    pub fn display_title(&self) -> String {
        if let Some(d) = &self.details {
            return d.summary.title.clone();
        }
        if let Some(r) = &self.resolved {
            return r.title.clone();
        }
        if let Some(s) = &self.initial_summary {
            return s.title.clone();
        }
        format!("Video {}", self.video_id)
    }

    pub fn display_channel_name(&self) -> String {
        if let Some(d) = &self.details {
            return d.summary.channel_name.clone();
        }
        if let Some(r) = &self.resolved {
            return r.channel_name.clone();
        }
        if let Some(s) = &self.initial_summary {
            return s.channel_name.clone();
        }
        String::new()
    }

    pub fn display_channel_id(&self) -> Option<ChannelId> {
        self.details
            .as_ref()
            .and_then(|d| d.summary.channel_id.clone())
            .or_else(|| {
                self.initial_summary
                    .as_ref()
                    .and_then(|s| s.channel_id.clone())
            })
    }

    pub fn display_thumbnail(&self) -> String {
        self.details
            .as_ref()
            .map(|d| d.summary.thumbnail_url.clone())
            .or_else(|| self.resolved.as_ref().and_then(|r| r.thumbnail_url.clone()))
            .or_else(|| self.initial_summary.as_ref().map(|s| s.thumbnail_url.clone()))
            .unwrap_or_else(|| self.video_id.default_thumbnail_url())
    }

    pub fn summary_for_storage(&self) -> VideoSummary {
        let resolved_duration = self
            .resolved
            .as_ref()
            .and_then(|r| r.duration_secs.map(|d| d as u64));
        if let Some(d) = &self.details {
            let mut summary = d.summary.clone();
            if summary.duration_secs.is_none() {
                summary.duration_secs = resolved_duration;
            }
            return summary;
        }
        if let Some(s) = &self.initial_summary {
            let mut summary = s.clone();
            if summary.duration_secs.is_none() {
                summary.duration_secs = resolved_duration;
            }
            return summary;
        }
        VideoSummary {
            id: self.video_id.clone(),
            title: self.display_title(),
            channel_name: self.display_channel_name(),
            channel_id: self.display_channel_id(),
            channel_avatar_url: None,
            thumbnail_url: self.display_thumbnail(),
            duration_secs: resolved_duration,
            view_count: None,
            published_text: None,
            is_live: false,
            is_short: false,
        }
    }
}

pub struct AppState {
    pub route: Route,
    pub route_history: Vec<Route>,
    pub sidebar_collapsed: bool,

    // Core services
    pub catalog: Arc<dyn YouTubeCatalog>,
    pub resolver: Arc<dyn StreamResolver>,
    pub sponsorblock: Arc<dyn SponsorBlockProvider>,
    pub sync_provider: Arc<dyn YouTubeSyncProvider>,
    pub cookie_jar: Arc<RwLock<Option<YouTubeCookieJar>>>,
    pub cookie_source: Arc<RwLock<CookieSource>>,
    pub storage: Storage,
    pub player: MpvPlayer,
    pub images: ImageLoader,

    // Hybrid YouTube account & sync state
    pub oauth_tokens: Option<OAuthTokens>,
    pub oauth_in_progress: bool,
    pub account_profile: Option<YouTubeAccountProfile>,
    pub youtube_playlists: Vec<YouTubePlaylistSummary>,
    pub cookie_session_active: bool,
    pub cookie_session_expired: bool,
    pub cookie_sync_in_progress: bool,
    pub sync_in_progress: bool,
    pub liked_video_ids: HashSet<String>,

    // Window / PiP / Background lifecycle
    pub pip_window_open: bool,
    pub on_toggle_pip: Option<WindowHook>,
    pub on_focus_main: Option<WindowHook>,

    // Settings & local library
    pub settings: AppSettings,
    pub subscriptions: Vec<Subscription>,
    pub subscribed_ids: HashSet<String>,
    pub watch_later_ids: HashSet<String>,
    pub watch_later_videos: Vec<VideoSummary>,
    pub watch_history: Vec<WatchHistoryEntry>,
    pub recent_searches: Vec<String>,

    // Browse & discovery state
    pub home_videos: Vec<VideoSummary>,
    pub home_continuation: Option<String>,
    pub home_chips: Vec<HomeFeedChip>,
    pub active_home_chip: Option<String>,
    pub home_loading: bool,
    pub home_loading_more: bool,
    pub home_error: Option<String>,
    home_load_generation: u64,

    pub search_query: String,
    pub search_page: Option<SearchResultPage>,
    pub search_loading: bool,
    pub search_loading_more: bool,
    pub search_error: Option<String>,
    pub search_suggestions: Vec<String>,
    pub search_suggestions_open: bool,
    pub selected_suggestion_idx: Option<usize>,
    search_suggest_generation: u64,
    search_suggest_abort: Option<tokio::task::AbortHandle>,
    suppress_next_suggest_query: Option<String>,

    pub subscriptions_feed: Vec<VideoSummary>,
    pub subscriptions_loading: bool,
    pub subscriptions_error: Option<String>,

    pub channel_details: Option<ChannelDetails>,
    pub channel_loading: bool,
    pub channel_error: Option<String>,

    // Active playback state
    pub watch: Option<WatchSession>,
    pub player_snapshot: PlayerSnapshot,
    pub is_fullscreen: bool,

    // Active download state
    pub active_download: Option<ActiveDownload>,
    download_abort: Option<tokio::task::AbortHandle>,
    download_generation: u64,

    // Feedback
    pub toast: Option<ToastMessage>,
    toast_generation: u64,
    active_load_generation: u64,
    frame_dirty_flag: Arc<AtomicBool>,
    last_saved_position: f64,
}

pub struct AppServices {
    pub catalog: Arc<dyn YouTubeCatalog>,
    pub resolver: Arc<dyn StreamResolver>,
    pub sponsorblock: Arc<dyn SponsorBlockProvider>,
    pub sync_provider: Arc<dyn YouTubeSyncProvider>,
    pub cookie_jar: Arc<RwLock<Option<YouTubeCookieJar>>>,
    pub cookie_source: Arc<RwLock<CookieSource>>,
    pub storage: Storage,
    pub player: MpvPlayer,
    pub images: ImageLoader,
    pub settings: AppSettings,
    pub frame_dirty_flag: Arc<AtomicBool>,
    pub auto_load_home: bool,
    pub start_sync_loop: bool,
    pub load_keychain_on_start: bool,
}

impl AppServices {
    pub fn init() -> anyhow::Result<Self> {
        let storage = Storage::open_default().or_else(|err| {
            warn!("Falling back to in-memory storage: {err}");
            Storage::open_in_memory()
        })?;
        let settings = storage.load_settings().unwrap_or_default();
        let yt_dlp_path = settings.yt_dlp_path.as_ref().map(PathBuf::from);
        let youtube = YouTubeServices::new(yt_dlp_path);
        let cookie_jar = youtube.catalog.cookie_jar_handle();
        let cookie_source = youtube.resolver.cookie_source_handle();

        // Only restore cookies for InnerTube + yt-dlp when a verified cookie jar file
        // actually exists on disk and parses as signed-in; never pass an unverified
        // `--cookies-from-browser` flag to yt-dlp on startup.
        let initial_cookie_source = CookieSource::from_settings(
            settings.cookie_browser,
            settings.cookie_profile.as_deref(),
            settings.cookies_file_path.as_deref(),
        );
        let initial_jar_path = match &initial_cookie_source {
            CookieSource::File(p) => Some(p.clone()),
            CookieSource::Browser { .. } => Some(exported_cookie_jar_path()),
            CookieSource::None => None,
        };
        if let Some(jar_path) = initial_jar_path
            && jar_path.is_file()
            && let Ok(jar) = YouTubeCookieJar::from_netscape_file(&jar_path)
            && jar.is_authenticated()
        {
            *cookie_jar.write() = Some(jar);
            *cookie_source.write() = CookieSource::File(jar_path);
        }

        let thumb_cache = ThumbnailCache::open_default()
            .or_else(|_| ThumbnailCache::new(std::env::temp_dir().join("rutube-thumbs")))?;
        let images = ImageLoader::new(thumb_cache);

        let frame_dirty_flag = Arc::new(AtomicBool::new(false));
        let flag_for_cb = Arc::clone(&frame_dirty_flag);
        let player = MpvPlayer::with_notify(Arc::new(move || {
            flag_for_cb.store(true, Ordering::Release);
        }))?;
        let _ = player.set_volume(settings.default_volume);
        let _ = player.set_speed(settings.default_speed);

        Ok(Self {
            catalog: Arc::new(youtube.catalog),
            resolver: Arc::new(youtube.resolver),
            sponsorblock: Arc::new(youtube.sponsorblock),
            sync_provider: Arc::new(YouTubeDataApiClient::new()),
            cookie_jar,
            cookie_source,
            storage,
            player,
            images,
            settings,
            frame_dirty_flag,
            auto_load_home: true,
            start_sync_loop: true,
            load_keychain_on_start: true,
        })
    }
}

struct LocalLibrarySnapshot {
    subscriptions: Vec<Subscription>,
    subscribed_ids: HashSet<String>,
    watch_later_videos: Vec<VideoSummary>,
    watch_later_ids: HashSet<String>,
    watch_history: Vec<WatchHistoryEntry>,
    recent_searches: Vec<String>,
}

impl LocalLibrarySnapshot {
    fn load(storage: &Storage) -> Self {
        let subscriptions = storage.list_subscriptions().unwrap_or_default();
        let subscribed_ids = subscriptions
            .iter()
            .map(|s| s.channel_id.as_str().to_owned())
            .collect();
        let watch_history = storage.list_watch_history(100).unwrap_or_default();
        let recent_searches = storage.recent_searches(12).unwrap_or_default();
        let (watch_later_videos, watch_later_ids) = AppState::load_watch_later_from_db(storage);
        Self {
            subscriptions,
            subscribed_ids,
            watch_later_videos,
            watch_later_ids,
            watch_history,
            recent_searches,
        }
    }
}

impl AppState {
    pub fn new(services: AppServices, cx: &mut Context<Self>) -> Self {
        let cookie_session_active = services
            .cookie_jar
            .read()
            .as_ref()
            .is_some_and(YouTubeCookieJar::is_authenticated);
        let oauth_tokens = if services.load_keychain_on_start {
            KeychainTokenStore::default().load().ok().flatten()
        } else {
            None
        };
        let lib = LocalLibrarySnapshot::load(&services.storage);

        let mut state = Self {
            route: Route::Home,
            route_history: Vec::new(),
            sidebar_collapsed: false,
            catalog: services.catalog,
            resolver: services.resolver,
            sponsorblock: services.sponsorblock,
            sync_provider: services.sync_provider,
            cookie_jar: services.cookie_jar,
            cookie_source: services.cookie_source,
            storage: services.storage,
            player: services.player,
            images: services.images,
            oauth_tokens,
            oauth_in_progress: false,
            account_profile: None,
            youtube_playlists: Vec::new(),
            cookie_session_active,
            cookie_session_expired: false,
            cookie_sync_in_progress: false,
            sync_in_progress: false,
            liked_video_ids: HashSet::new(),
            pip_window_open: false,
            on_toggle_pip: None,
            on_focus_main: None,
            settings: services.settings,
            subscriptions: lib.subscriptions,
            subscribed_ids: lib.subscribed_ids,
            watch_later_ids: lib.watch_later_ids,
            watch_later_videos: lib.watch_later_videos,
            watch_history: lib.watch_history,
            recent_searches: lib.recent_searches,
            home_videos: Vec::new(),
            home_continuation: None,
            home_chips: Vec::new(),
            active_home_chip: None,
            home_loading: false,
            home_loading_more: false,
            home_error: None,
            home_load_generation: 0,
            search_query: String::new(),
            search_page: None,
            search_loading: false,
            search_loading_more: false,
            search_error: None,
            search_suggestions: Vec::new(),
            search_suggestions_open: false,
            selected_suggestion_idx: None,
            search_suggest_generation: 0,
            search_suggest_abort: None,
            suppress_next_suggest_query: None,
            subscriptions_feed: Vec::new(),
            subscriptions_loading: false,
            subscriptions_error: None,
            channel_details: None,
            channel_loading: false,
            channel_error: None,
            watch: None,
            player_snapshot: PlayerSnapshot::default(),
            is_fullscreen: false,
            active_download: None,
            download_abort: None,
            download_generation: 0,
            toast: None,
            toast_generation: 0,
            active_load_generation: 0,
            frame_dirty_flag: services.frame_dirty_flag,
            last_saved_position: 0.0,
        };

        state.start_background_tasks(
            services.start_sync_loop,
            services.load_keychain_on_start,
            services.auto_load_home,
            cx,
        );
        state
    }

    fn start_background_tasks(
        &mut self,
        start_sync_loop: bool,
        load_keychain_on_start: bool,
        auto_load_home: bool,
        cx: &mut Context<Self>,
    ) {
        if start_sync_loop {
            self.start_player_sync_loop(cx);
        }
        if self.oauth_tokens.is_some() && load_keychain_on_start {
            self.sync_youtube_account(cx);
        }
        if auto_load_home {
            self.load_home(cx);
        }
    }

    fn load_watch_later_from_db(storage: &Storage) -> (Vec<VideoSummary>, HashSet<String>) {
        if let Ok(pl_id) = storage.watch_later_playlist_id()
            && let Ok(items) = storage.list_playlist_items(pl_id)
        {
            let videos: Vec<VideoSummary> = items.into_iter().map(|i| i.video).collect();
            let ids = videos.iter().map(|v| v.id.as_str().to_owned()).collect();
            return (videos, ids);
        }
        (Vec::new(), HashSet::new())
    }

    fn start_player_sync_loop(&self, cx: &mut Context<Self>) {
        let dirty = Arc::clone(&self.frame_dirty_flag);
        cx.spawn(async move |this, cx| {
            loop {
                let is_active = this
                    .read_with(cx, |s, _| s.watch.is_some())
                    .unwrap_or(false);
                let sleep_ms = if is_active { 120 } else { 500 };
                cx.background_executor()
                    .timer(Duration::from_millis(sleep_ms))
                    .await;

                let was_dirty = dirty.swap(false, Ordering::AcqRel);
                if !was_dirty && !is_active {
                    continue;
                }

                let keep_going = this.update(cx, |state, cx| {
                    state.sync_player_snapshot(was_dirty, cx);
                });

                if keep_going.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn sync_player_snapshot(&mut self, was_dirty: bool, cx: &mut Context<Self>) {
        let prev = self.player_snapshot.clone();
        let snapshot = self.player.snapshot();

        if let Some(skipped) = snapshot.last_skipped_segment.clone() {
            self.player.clear_last_skipped_segment();
            self.show_toast(
                format!("Skipped {} segment", skipped.category.label()),
                false,
                cx,
            );
        }

        if self.settings.save_watch_history
            && let Some(watch) = &self.watch
            && snapshot.position_secs > 1.0
            && (snapshot.position_secs - self.last_saved_position).abs() >= 5.0
        {
            self.last_saved_position = snapshot.position_secs;
            let video_id = watch.video_id.clone();
            if let Err(err) = self
                .storage
                .update_resume_position(&video_id, snapshot.position_secs)
            {
                warn!("Failed to update resume position for {video_id}: {err}");
            }
            if let Some(entry) = self
                .watch_history
                .iter_mut()
                .find(|e| e.video_id == video_id)
            {
                entry.resume_secs = snapshot.position_secs;
            }
        }

        if self.settings.auto_play_next
            && prev.status != PlaybackStatus::Ended
            && snapshot.status == PlaybackStatus::Ended
            && let Some(next_video) = self
                .watch
                .as_ref()
                .and_then(|w| w.details.as_ref())
                .and_then(|d| d.related.first().cloned())
        {
            self.open_video(next_video.id.clone(), Some(next_video), cx);
        }

        let ui_changed = was_dirty
            || snapshot.status != prev.status
            || (snapshot.position_secs as i64) != (prev.position_secs as i64)
            || (snapshot.duration_secs as i64) != (prev.duration_secs as i64)
            || (snapshot.volume - prev.volume).abs() > 0.005
            || snapshot.muted != prev.muted
            || (snapshot.speed - prev.speed).abs() > 0.005
            || snapshot.subtitle_enabled != prev.subtitle_enabled
            || snapshot.active_subtitle_index != prev.active_subtitle_index;
        self.player_snapshot = snapshot;
        if ui_changed {
            cx.notify();
        }
    }

    pub fn navigate(&mut self, next: Route, cx: &mut Context<Self>) {
        if self.route != next {
            self.route_history.push(self.route.clone());
            if self.route_history.len() > 32 {
                self.route_history.remove(0);
            }
            self.route = next;
            self.images.reset_min_capacity();
            cx.notify();
        }
    }

    pub fn navigate_back(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.route_history.pop() {
            self.route = prev;
            self.images.reset_min_capacity();
            cx.notify();
        }
    }

    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.toast_generation = self.toast_generation.wrapping_add(1);
        let toast_gen = self.toast_generation;
        self.toast = Some(ToastMessage {
            text: text.into(),
            is_error,
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |state, cx| {
                if state.toast_generation == toast_gen {
                    state.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn trigger_image_load(&self, url: &str, cx: &mut Context<Self>) {
        let tokio_handle = TokioBridge::handle(cx);
        let flag = Arc::clone(&self.frame_dirty_flag);
        self.images.request_load(url, &tokio_handle, move || {
            flag.store(true, Ordering::Release);
        });
    }

    pub fn can_auto_refresh_browser_cookies(&self) -> bool {
        !matches!(
            self.settings.cookie_browser,
            CookieBrowser::None | CookieBrowser::CustomFile
        )
    }

    pub fn load_home(&mut self, cx: &mut Context<Self>) {
        self.load_home_with_refresh(true, cx);
    }

    fn load_home_with_refresh(&mut self, allow_cookie_refresh: bool, cx: &mut Context<Self>) {
        if self.home_loading {
            return;
        }
        self.active_home_chip = None;
        self.spawn_home_feed_replace(None, allow_cookie_refresh, cx);
    }

    pub fn select_home_chip(
        &mut self,
        label: String,
        continuation: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = continuation else {
            self.home_loading = false;
            self.load_home_with_refresh(true, cx);
            return;
        };

        self.active_home_chip = Some(label);
        self.home_continuation = None;
        self.spawn_home_feed_replace(Some(token), false, cx);
    }

    fn spawn_home_feed_replace(
        &mut self,
        continuation: Option<String>,
        allow_cookie_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        self.home_load_generation = self.home_load_generation.wrapping_add(1);
        let gen_id = self.home_load_generation;
        self.home_loading = true;
        self.home_loading_more = false;
        self.home_error = None;
        cx.notify();

        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);
        let is_initial = continuation.is_none();

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { catalog.home_feed(continuation.as_deref()).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                if state.home_load_generation != gen_id {
                    return;
                }
                state.home_loading = false;
                match result {
                    Ok(Ok(page)) => {
                        state.home_videos = page.items;
                        state.home_continuation = page.continuation;
                        if is_initial && !page.chips.is_empty() {
                            state.home_chips = page.chips;
                        }
                        state.home_error = None;
                        if is_initial {
                            state.handle_home_cookie_session_state(allow_cookie_refresh, cx);
                        }
                    }
                    Ok(Err(err)) => {
                        error!("Failed to load home feed: {err}");
                        state.home_error = Some(err.to_string());
                    }
                    Err(join_err) => {
                        state.home_error = Some(join_err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_home(&mut self, cx: &mut Context<Self>) {
        if self.home_loading || self.home_loading_more {
            return;
        }
        let Some(token) = self.home_continuation.clone() else {
            return;
        };

        let gen_id = self.home_load_generation;
        self.home_loading_more = true;
        cx.notify();

        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { catalog.home_feed(Some(&token)).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                if state.home_load_generation != gen_id {
                    return;
                }
                state.home_loading_more = false;
                match result {
                    Ok(Ok(page)) => {
                        let existing: HashSet<String> = state
                            .home_videos
                            .iter()
                            .map(|v| v.id.as_str().to_owned())
                            .collect();
                        for item in page.items {
                            if !existing.contains(item.id.as_str()) {
                                state.home_videos.push(item);
                            }
                        }
                        state.home_continuation = page.continuation;
                    }
                    Ok(Err(err)) => {
                        warn!("Failed to load more home videos: {err}");
                    }
                    Err(join_err) => {
                        warn!("Home load-more task error: {join_err}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_home_cookie_session_state(
        &mut self,
        allow_cookie_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.cookie_session_active {
            self.cookie_session_expired = false;
            return;
        }

        if !self.catalog.cookie_session_rejected() {
            self.cookie_session_expired = false;
            return;
        }

        if allow_cookie_refresh
            && self.can_auto_refresh_browser_cookies()
            && !self.cookie_sync_in_progress
        {
            info!("Saved YouTube cookies expired; refreshing fresh session from browser");
            self.refresh_browser_cookies_for_home(cx);
        } else {
            self.cookie_session_expired = true;
        }
    }

    fn refresh_browser_cookies_for_home(&mut self, cx: &mut Context<Self>) {
        let browser = self.settings.cookie_browser;
        let profile = self.settings.cookie_profile.clone();
        let yt_dlp_path = self.settings.yt_dlp_path.as_ref().map(PathBuf::from);
        let jar_dest = exported_cookie_jar_path();
        self.cookie_sync_in_progress = true;

        let tokio_handle = TokioBridge::handle(cx);
        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move {
                    let resolver = rutube_youtube::YtDlpResolver::new(yt_dlp_path);
                    let bin = resolver.discover_binary()?;
                    let jar =
                        export_browser_cookies(&bin, browser, profile.as_deref(), &jar_dest)
                            .await?;
                    Ok::<_, rutube_core::CoreError>((CookieSource::File(jar_dest), jar))
                })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.cookie_sync_in_progress = false;
                match result {
                    Ok(Ok((resolved_source, jar))) if jar.is_authenticated() => {
                        *state.cookie_source.write() = resolved_source;
                        *state.cookie_jar.write() = Some(jar);
                        state.cookie_session_expired = false;
                        state.load_home_with_refresh(false, cx);
                    }
                    _ => {
                        state.cookie_session_expired = true;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn selected_suggestion(&self) -> Option<String> {
        self.selected_suggestion_idx
            .and_then(|idx| self.search_suggestions.get(idx))
            .cloned()
    }

    pub fn close_search_suggestions(&mut self, cx: &mut Context<Self>) {
        self.search_suggest_generation = self.search_suggest_generation.wrapping_add(1);
        if let Some(handle) = self.search_suggest_abort.take() {
            handle.abort();
        }
        if self.search_suggestions_open || self.selected_suggestion_idx.is_some() {
            self.search_suggestions_open = false;
            self.selected_suggestion_idx = None;
            cx.notify();
        }
    }

    pub fn move_suggestion_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.search_suggestions.len();
        if !self.search_suggestions_open || len == 0 {
            return;
        }
        let next = match self.selected_suggestion_idx {
            None if delta > 0 => Some(0),
            None => Some(len - 1),
            Some(cur) if delta > 0 => (cur + 1 < len).then_some(cur + 1),
            Some(cur) => cur.checked_sub(1),
        };
        self.selected_suggestion_idx = next;
        cx.notify();
    }

    pub fn request_search_suggestions(&mut self, raw_query: &str, cx: &mut Context<Self>) {
        self.search_suggest_generation = self.search_suggest_generation.wrapping_add(1);
        if let Some(handle) = self.search_suggest_abort.take() {
            handle.abort();
        }
        let gen_id = self.search_suggest_generation;
        self.selected_suggestion_idx = None;

        let trimmed = raw_query.trim();
        if self
            .suppress_next_suggest_query
            .as_deref()
            .is_some_and(|q| q == trimmed)
        {
            self.suppress_next_suggest_query = None;
            return;
        }
        self.suppress_next_suggest_query = None;

        if trimmed.is_empty() {
            self.search_suggestions = self.recent_searches.iter().take(6).cloned().collect();
            self.search_suggestions_open = !self.search_suggestions.is_empty();
            cx.notify();
            return;
        }

        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.contains("youtube.com/")
            || trimmed.contains("youtu.be/")
        {
            self.search_suggestions.clear();
            self.search_suggestions_open = false;
            cx.notify();
            return;
        }

        let local_matches = matching_recent_searches(&self.recent_searches, trimmed);
        self.search_suggestions.clone_from(&local_matches);
        self.search_suggestions_open = true;
        cx.notify();

        let query = trimmed.to_owned();
        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);
        let join_handle = tokio_handle.spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            catalog.search_suggestions(&query).await
        });
        self.search_suggest_abort = Some(join_handle.abort_handle());

        cx.spawn(async move |this, cx| {
            let result = join_handle.await;

            let _ = this.update(cx, |state, cx| {
                if state.search_suggest_generation != gen_id || !state.search_suggestions_open {
                    return;
                }
                state.search_suggest_abort = None;
                if let Ok(Ok(remote)) = result {
                    state.search_suggestions = merge_search_suggestions(&local_matches, remote);
                    state.search_suggestions_open = !state.search_suggestions.is_empty();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn submit_search(&mut self, raw_input: &str, cx: &mut Context<Self>) {
        self.close_search_suggestions(cx);
        let trimmed = raw_input.trim();
        if trimmed.is_empty() {
            return;
        }
        self.suppress_next_suggest_query = Some(trimmed.to_owned());

        // If the user pasted a direct YouTube URL or 11-char Video ID, open it directly!
        if let Ok(video_id) = VideoId::parse(trimmed) {
            self.open_video(video_id, None, cx);
            return;
        }

        let query = trimmed.to_owned();
        let _ = self.storage.record_search(&query);
        self.recent_searches = self.storage.recent_searches(12).unwrap_or_default();
        self.search_query.clone_from(&query);
        self.search_loading = true;
        self.search_loading_more = false;
        self.search_error = None;
        self.navigate(Route::Search, cx);

        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { catalog.search(&query, None).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.search_loading = false;
                match result {
                    Ok(Ok(page)) => {
                        state.search_page = Some(page);
                        state.search_error = None;
                    }
                    Ok(Err(err)) => {
                        state.search_error = Some(err.to_string());
                    }
                    Err(join_err) => {
                        state.search_error = Some(join_err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn load_more_search(&mut self, cx: &mut Context<Self>) {
        if self.search_loading_more {
            return;
        }
        let Some(page) = &self.search_page else {
            return;
        };
        let Some(token) = page.continuation.clone() else {
            return;
        };
        let query = page.query.clone();

        self.search_loading_more = true;
        cx.notify();

        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { catalog.search(&query, Some(&token)).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.search_loading_more = false;
                if let Ok(Ok(next_page)) = result
                    && let Some(current) = &mut state.search_page
                {
                    let existing: HashSet<String> = current
                        .items
                        .iter()
                        .map(|v| v.id.as_str().to_owned())
                        .collect();
                    for item in next_page.items {
                        if !existing.contains(item.id.as_str()) {
                            current.items.push(item);
                        }
                    }
                    current.continuation = next_page.continuation;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_video(
        &mut self,
        video_id: VideoId,
        summary: Option<VideoSummary>,
        cx: &mut Context<Self>,
    ) {
        self.active_load_generation = self.active_load_generation.wrapping_add(1);
        let load_gen = self.active_load_generation;
        self.last_saved_position = 0.0;
        self.player_snapshot.position_secs = 0.0;
        self.player_snapshot.duration_secs = 0.0;

        let resume_secs = self
            .storage
            .get_resume_position(&video_id)
            .ok()
            .flatten()
            .unwrap_or(0.0);

        let quality = self.settings.default_quality;
        self.watch = Some(WatchSession::new(video_id.clone(), summary, quality));
        self.navigate(Route::Watch(video_id.clone()), cx);
        let _ = self.player.stop();

        self.spawn_stream_and_sponsor_load(video_id.clone(), load_gen, resume_secs, cx);
        self.spawn_video_details_load(video_id, load_gen, cx);
    }

    fn spawn_stream_and_sponsor_load(
        &self,
        video_id: VideoId,
        load_gen: u64,
        resume_secs: f64,
        cx: &mut Context<Self>,
    ) {
        let resolver = Arc::clone(&self.resolver);
        let sponsorblock = Arc::clone(&self.sponsorblock);
        let sb_enabled = self.settings.sponsorblock_enabled;
        let sb_categories = self.settings.sponsorblock_categories.clone();
        let tokio_handle = TokioBridge::handle(cx);
        let vid_for_err = video_id.clone();

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move {
                    let media_fut = resolver.resolve(&video_id);
                    let sb_fut = async {
                        if sb_enabled && !sb_categories.is_empty() {
                            sponsorblock
                                .fetch_segments(&video_id, &sb_categories)
                                .await
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        }
                    };
                    tokio::join!(media_fut, sb_fut)
                })
                .await;

            let _ = this.update(cx, |state, cx| {
                if state.active_load_generation != load_gen {
                    return;
                }
                state.apply_stream_load_result(result, &vid_for_err, resume_secs, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_stream_load_result(
        &mut self,
        result: std::result::Result<(rutube_core::Result<ResolvedMedia>, Vec<SponsorSegment>), tokio::task::JoinError>,
        vid_for_err: &VideoId,
        resume_secs: f64,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok((Ok(media), segments)) => {
                let start_at = if let Some(dur) = media.duration_secs
                    && resume_secs > 5.0
                    && resume_secs < dur - 10.0
                {
                    resume_secs
                } else {
                    0.0
                };
                if let Some(watch) = &mut self.watch {
                    watch.loading_stream = false;
                    watch.stream_error = None;
                    watch.sponsor_segments = segments;
                    watch.resolved = Some(media);
                }
                self.start_playback_for_current_watch(start_at, cx);
                self.record_current_watch_history();
            }
            Ok((Err(err), _)) => {
                error!("Stream resolution failed for {vid_for_err}: {err}");
                if let Some(watch) = &mut self.watch {
                    watch.loading_stream = false;
                    watch.stream_error = Some(err.to_string());
                }
                self.show_toast(format!("Failed to load video: {err}"), true, cx);
            }
            Err(join_err) => {
                if let Some(watch) = &mut self.watch {
                    watch.loading_stream = false;
                    watch.stream_error = Some(join_err.to_string());
                }
            }
        }
    }

    fn spawn_video_details_load(&self, video_id: VideoId, load_gen: u64, cx: &mut Context<Self>) {
        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);
        cx.spawn(async move |this, cx| {
            let details_res = tokio_handle
                .spawn(async move { catalog.video_details(&video_id).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                if state.active_load_generation != load_gen {
                    return;
                }
                if let Some(watch) = &mut state.watch {
                    watch.loading_details = false;
                    if let Ok(Ok(details)) = details_res {
                        watch.details = Some(details);
                    }
                }
                state.record_current_watch_history();
                cx.notify();
            });
        })
        .detach();
    }

    fn start_playback_for_current_watch(&mut self, start_secs: f64, cx: &mut Context<Self>) {
        let Some(watch) = &mut self.watch else {
            return;
        };
        let Some(media) = &watch.resolved else {
            return;
        };

        let Some((video_opt, audio_opt)) = media.select_streams(watch.selected_quality) else {
            watch.stream_error = Some("No playable video or audio streams available.".into());
            return;
        };

        let (primary_url, secondary_audio) = match (video_opt, audio_opt) {
            (Some(v), Some(a)) => (v.url.clone(), Some(a.url.clone())),
            (Some(v), None) => (v.url.clone(), None),
            (None, Some(a)) => (a.url.clone(), None),
            (None, None) => return,
        };

        let subtitle_urls: Vec<String> = media.subtitles.iter().map(|s| s.url.clone()).collect();
        let preferred_sub = if self.settings.subtitles_enabled {
            media
                .subtitles
                .iter()
                .position(|s| {
                    s.language_code
                        .starts_with(&self.settings.preferred_subtitle_lang)
                })
                .or_else(|| (!media.subtitles.is_empty()).then_some(0))
        } else {
            None
        };
        watch.active_subtitle = preferred_sub;

        let cmd = PlayerCommand::Load {
            video_url: primary_url,
            audio_url: secondary_audio,
            subtitle_urls,
            http_headers: media.http_headers.clone(),
            start_secs,
            sponsor_segments: watch.sponsor_segments.clone(),
            sponsorblock_enabled: self.settings.sponsorblock_enabled,
        };

        info!(
            "Starting libmpv playback for {} at {:?} (resume={start_secs:.1}s)",
            watch.video_id, watch.selected_quality
        );
        if let Err(err) = self.player.send(cmd) {
            watch.stream_error = Some(err.to_string());
            self.show_toast(format!("Player error: {err}"), true, cx);
            return;
        }
        if let Some(sub_idx) = preferred_sub {
            let _ = self.player.set_subtitle_track(Some(sub_idx));
        }
    }

    pub fn switch_quality(&mut self, quality: StreamQuality, cx: &mut Context<Self>) {
        let current_pos = self.player_snapshot.position_secs;
        if let Some(watch) = &mut self.watch {
            if watch.selected_quality == quality {
                return;
            }
            watch.selected_quality = quality;
        }
        self.start_playback_for_current_watch(current_pos, cx);
        self.show_toast(format!("Switched quality to {}", quality.label()), false, cx);
    }

    pub fn set_subtitle(&mut self, track_index: Option<usize>, cx: &mut Context<Self>) {
        if let Some(watch) = &mut self.watch {
            watch.active_subtitle = track_index;
        }
        let _ = self.player.set_subtitle_track(track_index);
        cx.notify();
    }

    pub fn set_speed(&mut self, speed: f64, cx: &mut Context<Self>) {
        let clamped = speed.clamp(0.25, 2.5);
        let _ = self.player.set_speed(clamped);
        self.player_snapshot.speed = clamped;
        cx.notify();
    }

    pub fn set_volume(&mut self, volume: f64, cx: &mut Context<Self>) {
        let clamped = volume.clamp(0.0, 1.5);
        let _ = self.player.set_volume(clamped);
        self.player_snapshot.volume = clamped;
        cx.notify();
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let next = !self.player_snapshot.muted;
        let _ = self.player.set_muted(next);
        self.player_snapshot.muted = next;
        cx.notify();
    }

    pub fn close_player(&mut self, cx: &mut Context<Self>) {
        let _ = self.player.stop();
        self.watch = None;
        self.player_snapshot = PlayerSnapshot::default();
        if matches!(self.route, Route::Watch(_)) {
            self.navigate(Route::Home, cx);
        }
        cx.notify();
    }

    fn record_current_watch_history(&mut self) {
        if !self.settings.save_watch_history {
            return;
        }
        let Some(watch) = &self.watch else {
            return;
        };
        let summary = watch.summary_for_storage();
        let resume_secs = if self.player_snapshot.position_secs > 1.0 {
            self.player_snapshot.position_secs
        } else {
            self.storage
                .get_resume_position(&summary.id)
                .ok()
                .flatten()
                .unwrap_or(0.0)
        };
        let entry = WatchHistoryEntry {
            video_id: summary.id,
            title: summary.title,
            channel_name: summary.channel_name,
            channel_id: summary.channel_id,
            thumbnail_url: summary.thumbnail_url,
            duration_secs: summary.duration_secs,
            resume_secs,
            watched_at: unix_now_secs(),
        };
        if let Err(err) = self.storage.record_watch(&entry) {
            warn!(
                "Failed to record watch history for {}: {err}",
                entry.video_id
            );
            return;
        }
        match self.storage.list_watch_history(100) {
            Ok(entries) => self.watch_history = entries,
            Err(err) => warn!("Failed to reload watch history: {err}"),
        }
    }

    pub fn toggle_subscribe(
        &mut self,
        channel_id: ChannelId,
        channel_name: String,
        avatar_url: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_sub = self.subscribed_ids.contains(channel_id.as_str());
        let remote_cid = channel_id.clone();
        if is_sub {
            if let Err(err) = self.storage.unsubscribe(&channel_id) {
                self.show_toast(format!("Failed to unsubscribe: {err}"), true, cx);
                return;
            }
            self.subscribed_ids.remove(channel_id.as_str());
            self.show_toast(format!("Unsubscribed from {channel_name}"), false, cx);
        } else {
            let sub = Subscription {
                channel_id,
                channel_name,
                avatar_url,
                subscribed_at: unix_now_secs(),
            };
            if let Err(err) = self.storage.subscribe(&sub) {
                self.show_toast(format!("Failed to subscribe: {err}"), true, cx);
                return;
            }
            self.subscribed_ids.insert(sub.channel_id.as_str().to_owned());
            self.show_toast(format!("Subscribed to {}", sub.channel_name), false, cx);
        }
        self.subscriptions = self.storage.list_subscriptions().unwrap_or_default();

        // Mirror 2-way subscription change to YouTube when OAuth is connected.
        if self.settings.sync_subscriptions_with_youtube
            && let Some(token) = self
                .oauth_tokens
                .as_ref()
                .map(|t| t.access_token.clone())
        {
            let provider = Arc::clone(&self.sync_provider);
            let tokio_handle = TokioBridge::handle(cx);
            cx.spawn(async move |this, cx| {
                let res = tokio_handle
                    .spawn(async move {
                        if is_sub {
                            provider.unsubscribe(&token, &remote_cid).await
                        } else {
                            provider.subscribe(&token, &remote_cid).await
                        }
                    })
                    .await;
                if let Ok(Err(err)) = res {
                    warn!("YouTube subscription sync failed: {err}");
                    let _ = this.update(cx, |s, cx| {
                        s.show_toast(format!("Local saved, YouTube sync failed: {err}"), true, cx);
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub fn toggle_watch_later(&mut self, video: &VideoSummary, cx: &mut Context<Self>) {
        match self.storage.toggle_watch_later(video) {
            Ok(added) => {
                let (videos, ids) = Self::load_watch_later_from_db(&self.storage);
                self.watch_later_videos = videos;
                self.watch_later_ids = ids;
                let msg = if added {
                    "Saved to Watch Later"
                } else {
                    "Removed from Watch Later"
                };
                self.show_toast(msg, false, cx);
            }
            Err(err) => {
                self.show_toast(format!("Storage error: {err}"), true, cx);
            }
        }
    }

    pub fn open_channel(&mut self, channel_id: ChannelId, cx: &mut Context<Self>) {
        self.channel_loading = true;
        self.channel_error = None;
        self.channel_details = None;
        self.navigate(Route::Channel(channel_id.clone()), cx);

        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { catalog.channel_details(&channel_id).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.channel_loading = false;
                match result {
                    Ok(Ok(details)) => {
                        state.channel_details = Some(details);
                    }
                    Ok(Err(err)) => {
                        state.channel_error = Some(err.to_string());
                    }
                    Err(join_err) => {
                        state.channel_error = Some(join_err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn open_subscriptions(&mut self, cx: &mut Context<Self>) {
        self.navigate(Route::Subscriptions, cx);
        self.refresh_subscriptions_feed(cx);
    }

    pub fn refresh_subscriptions_feed(&mut self, cx: &mut Context<Self>) {
        self.subscriptions = self.storage.list_subscriptions().unwrap_or_default();
        if self.subscriptions.is_empty() {
            self.subscriptions_feed.clear();
            self.subscriptions_loading = false;
            cx.notify();
            return;
        }
        if self.subscriptions_loading {
            return;
        }
        self.subscriptions_loading = true;
        self.subscriptions_error = None;
        cx.notify();

        let subs = self.subscriptions.clone();
        let catalog = Arc::clone(&self.catalog);
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move {
                    let mut aggregated = Vec::new();
                    let mut seen = HashSet::new();
                    // Fetch latest videos from up to 12 subscribed channels concurrently in small batches
                    for chunk in subs.chunks(4).take(3) {
                        let mut handles = Vec::new();
                        for sub in chunk {
                            let cat = Arc::clone(&catalog);
                            let cid = sub.channel_id.clone();
                            handles.push(tokio::spawn(async move {
                                cat.channel_details(&cid).await
                            }));
                        }
                        for h in handles {
                            if let Ok(Ok(details)) = h.await {
                                for video in details.videos.into_iter().take(6) {
                                    if seen.insert(video.id.as_str().to_owned()) {
                                        aggregated.push(video);
                                    }
                                }
                            }
                        }
                    }
                    aggregated
                })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.subscriptions_loading = false;
                match result {
                    Ok(feed) => {
                        state.subscriptions_feed = feed;
                    }
                    Err(err) => {
                        state.subscriptions_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn remove_history_item(&mut self, id: &VideoId, cx: &mut Context<Self>) {
        let _ = self.storage.remove_from_history(id);
        self.watch_history = self.storage.list_watch_history(100).unwrap_or_default();
        cx.notify();
    }

    pub fn clear_history(&mut self, cx: &mut Context<Self>) {
        let _ = self.storage.clear_watch_history();
        self.watch_history.clear();
        self.show_toast("Watch history cleared", false, cx);
    }

    pub fn import_subscriptions_text(&mut self, content: &str, cx: &mut Context<Self>) {
        match self.storage.import_subscriptions_from_str(content) {
            Ok(count) => {
                self.subscriptions = self.storage.list_subscriptions().unwrap_or_default();
                self.subscribed_ids = self
                    .subscriptions
                    .iter()
                    .map(|s| s.channel_id.as_str().to_owned())
                    .collect();
                self.show_toast(format!("Imported {count} subscription(s)"), false, cx);
            }
            Err(err) => {
                self.show_toast(format!("Import failed: {err}"), true, cx);
            }
        }
    }

    pub fn set_save_watch_history(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.settings.save_watch_history == enabled {
            return;
        }
        let mut updated = self.settings.clone();
        updated.save_watch_history = enabled;
        if let Err(err) = self.storage.save_settings(&updated) {
            self.show_toast(format!("Failed to save settings: {err}"), true, cx);
            return;
        }
        self.settings = updated;
        if enabled {
            self.record_current_watch_history();
            self.show_toast("Watch history resumed", false, cx);
        } else {
            self.show_toast("Watch history paused", false, cx);
        }
    }

    pub fn apply_settings(
        &mut self,
        new_settings: AppSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let theme_changed = new_settings.dark_theme != self.settings.dark_theme;
        let yt_dlp_changed = new_settings.yt_dlp_path != self.settings.yt_dlp_path;
        let sb_changed = new_settings.sponsorblock_enabled != self.settings.sponsorblock_enabled
            || new_settings.sponsorblock_categories != self.settings.sponsorblock_categories;
        let history_enabled_now =
            !self.settings.save_watch_history && new_settings.save_watch_history;

        if let Err(err) = self.storage.save_settings(&new_settings) {
            self.show_toast(format!("Failed to save settings: {err}"), true, cx);
            return;
        }
        self.settings = new_settings;

        if history_enabled_now {
            self.record_current_watch_history();
        }

        if theme_changed {
            let mode = if self.settings.dark_theme {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            Theme::change(mode, Some(window), cx);
        }

        if yt_dlp_changed {
            let path = self.settings.yt_dlp_path.as_ref().map(PathBuf::from);
            self.resolver = Arc::new(
                rutube_youtube::YtDlpResolver::new(path)
                    .with_cookie_source_handle(Arc::clone(&self.cookie_source)),
            );
        }

        if sb_changed && let Some(watch) = &self.watch {
            let _ = self.player.send(PlayerCommand::SetSponsorBlock {
                enabled: self.settings.sponsorblock_enabled,
                segments: watch.sponsor_segments.clone(),
            });
        }

        cx.notify();
    }

    pub fn is_oauth_signed_in(&self) -> bool {
        self.oauth_tokens.is_some()
    }

    pub fn has_active_playback(&self) -> bool {
        self.watch.is_some()
            && !matches!(
                self.player_snapshot.status,
                PlaybackStatus::Idle | PlaybackStatus::Ended
            )
    }

    pub fn auth_status_label(&self) -> String {
        if self.oauth_tokens.is_some() {
            self.account_profile
                .as_ref()
                .map_or_else(|| "Signed in".to_owned(), |p| p.display_name.clone())
        } else if self.cookie_session_active && self.cookie_session_expired {
            "Session expired".to_owned()
        } else if self.cookie_session_active {
            "Connected".to_owned()
        } else {
            "Sign in".to_owned()
        }
    }

    pub fn trigger_toggle_pip(state: &gpui::Entity<Self>, cx: &mut gpui::App) {
        if let Some(hook) = state.read(cx).on_toggle_pip.clone() {
            hook(cx);
        }
    }

    pub fn trigger_focus_main(state: &gpui::Entity<Self>, cx: &mut gpui::App) {
        if let Some(hook) = state.read(cx).on_focus_main.clone() {
            hook(cx);
        }
    }

    pub fn effective_oauth_credentials(&self) -> (Option<String>, Option<String>) {
        let client_id = self
            .settings
            .oauth_client_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| option_env!("RUTUBE_OAUTH_CLIENT_ID").map(ToOwned::to_owned));
        let client_secret = self
            .settings
            .oauth_client_secret
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| option_env!("RUTUBE_OAUTH_CLIENT_SECRET").map(ToOwned::to_owned));
        (client_id, client_secret)
    }

    pub fn has_saved_oauth_credentials(&self) -> bool {
        self.effective_oauth_credentials().0.is_some()
    }

    pub fn start_oauth_login(&mut self, cx: &mut Context<Self>) {
        if self.oauth_in_progress {
            return;
        }
        let (client_id_opt, client_secret) = self.effective_oauth_credentials();
        let client_id = client_id_opt.unwrap_or_default();
        let config = match OAuthConfig::new(client_id, client_secret) {
            Ok(c) => c,
            Err(err) => {
                self.show_toast(err.to_string(), true, cx);
                return;
            }
        };

        self.oauth_in_progress = true;
        self.show_toast("Opening Google Sign-In in your browser...", false, cx);

        let tokio_handle = TokioBridge::handle(cx);
        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move { run_desktop_oauth_login(&config).await })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.oauth_in_progress = false;
                match result {
                    Ok(Ok(tokens)) => {
                        if let Err(err) = KeychainTokenStore::default().save(&tokens) {
                            warn!("Could not save OAuth tokens to macOS Keychain: {err}");
                        }
                        state.oauth_tokens = Some(tokens);
                        state.show_toast("Signed in to Google! Syncing YouTube...", false, cx);
                        state.sync_youtube_account(cx);
                    }
                    Ok(Err(err)) => {
                        state.show_toast(format!("Google Sign-In failed: {err}"), true, cx);
                    }
                    Err(join_err) => {
                        state.show_toast(format!("Sign-In task error: {join_err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn disconnect_oauth(&mut self, cx: &mut Context<Self>) {
        let _ = KeychainTokenStore::default().clear();
        self.oauth_tokens = None;
        self.account_profile = None;
        self.youtube_playlists.clear();
        self.liked_video_ids.clear();
        self.show_toast("Signed out", false, cx);
    }

    pub fn connect_browser_cookies(&mut self, cx: &mut Context<Self>) {
        if self.cookie_sync_in_progress {
            return;
        }
        let source = CookieSource::from_settings(
            self.settings.cookie_browser,
            self.settings.cookie_profile.as_deref(),
            self.settings.cookies_file_path.as_deref(),
        );
        if !source.is_enabled() {
            self.clear_cookie_session(cx);
            return;
        }

        self.cookie_sync_in_progress = true;
        cx.notify();

        let yt_dlp_path = self.settings.yt_dlp_path.as_ref().map(PathBuf::from);
        let jar_dest = exported_cookie_jar_path();
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle
                .spawn(async move {
                    match &source {
                        CookieSource::File(path) => {
                            let jar = YouTubeCookieJar::from_netscape_file(path)?;
                            Ok::<_, rutube_core::CoreError>((source, jar))
                        }
                        CookieSource::Browser { browser, profile } => {
                            let resolver = rutube_youtube::YtDlpResolver::new(yt_dlp_path);
                            let bin = resolver.discover_binary()?;
                            let jar =
                                export_browser_cookies(&bin, *browser, profile.as_deref(), &jar_dest)
                                    .await?;
                            Ok((CookieSource::File(jar_dest), jar))
                        }
                        CookieSource::None => Err(rutube_core::CoreError::Extractor(
                            "no cookie source configured".to_owned(),
                        )),
                    }
                })
                .await;

            let _ = this.update(cx, |state, cx| {
                state.cookie_sync_in_progress = false;
                match result {
                    Ok(Ok((resolved_source, jar))) => {
                        let authenticated = jar.is_authenticated();
                        *state.cookie_source.write() = resolved_source;
                        *state.cookie_jar.write() = Some(jar);
                        state.cookie_session_active = authenticated;
                        state.cookie_session_expired = false;
                        if authenticated {
                            state.show_toast("Connected browser session", false, cx);
                            state.load_home_with_refresh(false, cx);
                            state.sync_youtube_account(cx);
                        } else {
                            state.show_toast(
                                "No signed-in YouTube session found. Sign in on youtube.com first.",
                                true,
                                cx,
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        state.cookie_session_active = false;
                        state.show_toast(format!("Cookie sync failed: {err}"), true, cx);
                    }
                    Err(join_err) => {
                        state.cookie_session_active = false;
                        state.show_toast(format!("Cookie task failed: {join_err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn clear_cookie_session(&mut self, cx: &mut Context<Self>) {
        *self.cookie_jar.write() = None;
        *self.cookie_source.write() = CookieSource::None;
        let _ = std::fs::remove_file(exported_cookie_jar_path());
        self.cookie_session_active = false;
        self.cookie_session_expired = false;
        if self.settings.cookie_browser != CookieBrowser::None {
            self.settings.cookie_browser = CookieBrowser::None;
            let _ = self.storage.save_settings(&self.settings);
        }
        self.show_toast("Disconnected browser session", false, cx);
        self.load_home(cx);
    }

    pub fn sync_youtube_account(&mut self, cx: &mut Context<Self>) {
        if self.sync_in_progress {
            return;
        }
        if self.oauth_tokens.is_none() && !self.cookie_session_active {
            self.show_toast("Sign in or connect your browser session first.", true, cx);
            return;
        }

        self.sync_in_progress = true;
        cx.notify();

        let (oauth_client_id, oauth_client_secret) = self.effective_oauth_credentials();
        let request = RemoteSyncRequest {
            tokens: self.oauth_tokens.clone(),
            oauth_client_id,
            oauth_client_secret,
            sync_provider: Arc::clone(&self.sync_provider),
            catalog: Arc::clone(&self.catalog),
            cookies_active: self.cookie_session_active,
        };
        let tokio_handle = TokioBridge::handle(cx);

        cx.spawn(async move |this, cx| {
            let result = tokio_handle.spawn(fetch_remote_youtube_sync(request)).await;
            let _ = this.update(cx, |state, cx| {
                state.sync_in_progress = false;
                match result {
                    Ok(payload) => state.apply_remote_youtube_sync(payload, cx),
                    Err(join_err) => {
                        state.show_toast(format!("Sync failed: {join_err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_remote_youtube_sync(&mut self, payload: RemoteSyncResult, cx: &mut Context<Self>) {
        if payload.updated_tokens.is_some() {
            self.oauth_tokens = payload.updated_tokens;
        }
        if let Some(profile) = payload.profile {
            self.account_profile = Some(profile);
        }

        let synced_subs = payload
            .remote_subs
            .into_iter()
            .filter(|sub| self.storage.subscribe(sub).is_ok())
            .count();
        if synced_subs > 0 {
            self.subscriptions = self.storage.list_subscriptions().unwrap_or_default();
            self.subscribed_ids = self
                .subscriptions
                .iter()
                .map(|s| s.channel_id.as_str().to_owned())
                .collect();
        }
        if !payload.remote_playlists.is_empty() {
            self.youtube_playlists = payload.remote_playlists;
        }

        let synced_wl = payload
            .remote_wl
            .into_iter()
            .filter(|v| {
                !self.watch_later_ids.contains(v.id.as_str())
                    && self.storage.toggle_watch_later(v).is_ok()
            })
            .count();
        if synced_wl > 0 {
            let (videos, ids) = Self::load_watch_later_from_db(&self.storage);
            self.watch_later_videos = videos;
            self.watch_later_ids = ids;
        }
        if !payload.remote_sub_feed.is_empty() {
            self.subscriptions_feed = payload.remote_sub_feed;
        }

        if let Some(err) = payload.oauth_error {
            self.show_toast(format!("Sync warning: {err}"), true, cx);
        } else {
            self.show_toast(
                format!(
                    "Synced YouTube ({synced_subs} subs, {} playlists, {synced_wl} new Watch Later)",
                    self.youtube_playlists.len()
                ),
                false,
                cx,
            );
        }
    }

    pub fn rate_current_video(&mut self, rating: VideoRating, cx: &mut Context<Self>) {
        let Some(watch) = &self.watch else {
            return;
        };
        let Some(token) = self
            .oauth_tokens
            .as_ref()
            .map(|t| t.access_token.clone())
        else {
            self.show_toast("Sign in with Google OAuth in Settings to like videos.", true, cx);
            return;
        };
        let video_id = watch.video_id.clone();
        let effective = if rating == VideoRating::Like
            && self.liked_video_ids.contains(video_id.as_str())
        {
            VideoRating::None
        } else {
            rating
        };

        let provider = Arc::clone(&self.sync_provider);
        let tokio_handle = TokioBridge::handle(cx);
        cx.spawn(async move |this, cx| {
            let res = tokio_handle
                .spawn(async move { provider.rate_video(&token, &video_id, effective).await })
                .await;
            let _ = this.update(cx, |state, cx| {
                match res {
                    Ok(Ok(())) => {
                        if let Some(w) = &state.watch {
                            if effective == VideoRating::Like {
                                state.liked_video_ids.insert(w.video_id.as_str().to_owned());
                                state.show_toast("Liked on YouTube", false, cx);
                            } else {
                                state.liked_video_ids.remove(w.video_id.as_str());
                                state.show_toast("Updated video rating on YouTube", false, cx);
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        state.show_toast(format!("Failed to rate video: {err}"), true, cx);
                    }
                    Err(err) => {
                        state.show_toast(format!("Rating task error: {err}"), true, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut updated = self.settings.clone();
        updated.dark_theme = !updated.dark_theme;
        self.apply_settings(updated, window, cx);
    }

    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.toggle_fullscreen();
        self.is_fullscreen = !self.is_fullscreen;
        cx.notify();
    }

    pub fn download_dir(&self) -> PathBuf {
        if let Some(raw) = self
            .settings
            .download_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(rest) = raw.strip_prefix("~/")
                && let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
            {
                return home.join(rest);
            }
            return PathBuf::from(raw);
        }

        directories::UserDirs::new()
            .and_then(|u| u.download_dir().map(std::path::Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir)
    }

    pub fn set_download_dir(&mut self, dir: &std::path::Path, cx: &mut Context<Self>) {
        let display = dir.to_string_lossy().into_owned();
        self.settings.download_dir = Some(display.clone());
        if let Err(err) = self.storage.save_settings(&self.settings) {
            warn!("Failed to persist download_dir: {err}");
        }
        self.show_toast(format!("Download folder set to {display}"), false, cx);
        cx.notify();
    }

    pub fn abort_active_download(&mut self) {
        if let Some(handle) = self.download_abort.take() {
            handle.abort();
        }
    }

    pub fn cancel_download(&mut self, cx: &mut Context<Self>) {
        self.download_generation = self.download_generation.wrapping_add(1);
        self.abort_active_download();
        self.active_download = None;
        self.show_toast("Download cancelled", false, cx);
        cx.notify();
    }

    pub fn dismiss_download(&mut self, cx: &mut Context<Self>) {
        if self
            .active_download
            .as_ref()
            .is_some_and(|d| matches!(d.status, DownloadStatus::Downloading))
        {
            self.cancel_download(cx);
            return;
        }
        self.active_download = None;
        cx.notify();
    }

    pub fn start_download(
        &mut self,
        video_id: VideoId,
        title: String,
        mode: DownloadMode,
        cx: &mut Context<Self>,
    ) {
        self.abort_active_download();
        self.download_generation = self.download_generation.wrapping_add(1);
        let dl_gen = self.download_generation;
        let output_dir = self.download_dir();

        self.active_download = Some(ActiveDownload {
            video_id: video_id.clone(),
            title,
            mode,
            status: DownloadStatus::Downloading,
            percent: Some(0.0),
            speed: None,
            eta: None,
        });
        self.show_toast(
            format!("Starting download ({})...", mode.short_label()),
            false,
            cx,
        );

        let resolver = Arc::clone(&self.resolver);
        let tokio_handle = TokioBridge::handle(cx);
        let (prog_tx, prog_rx) = tokio::sync::mpsc::unbounded_channel::<DownloadProgress>();
        let on_progress: DownloadProgressCallback = Arc::new(move |progress| {
            let _ = prog_tx.send(progress);
        });

        let join_handle = tokio_handle.spawn(async move {
            resolver
                .download(&video_id, mode, &output_dir, on_progress)
                .await
        });
        self.download_abort = Some(join_handle.abort_handle());

        Self::spawn_download_progress_listener(dl_gen, prog_rx, cx);

        cx.spawn(async move |this, cx| {
            let result = join_handle.await;
            let _ = this.update(cx, |state, cx| {
                if state.download_generation != dl_gen {
                    return;
                }
                state.download_abort = None;
                state.apply_download_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn spawn_download_progress_listener(
        dl_gen: u64,
        mut prog_rx: tokio::sync::mpsc::UnboundedReceiver<DownloadProgress>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(progress) = prog_rx.recv().await {
                let keep_going = this
                    .update(cx, |state, cx| {
                        if state.download_generation != dl_gen {
                            return false;
                        }
                        if let Some(active) = &mut state.active_download {
                            if let Some(pct) = progress.percent {
                                active.percent = Some(pct.clamp(0.0, 100.0));
                            }
                            if progress.speed.is_some() {
                                active.speed = progress.speed;
                            }
                            if progress.eta.is_some() {
                                active.eta = progress.eta;
                            }
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_download_result(
        &mut self,
        result: std::result::Result<rutube_core::Result<PathBuf>, tokio::task::JoinError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(Ok(saved_path)) => {
                info!("Download completed: {}", saved_path.display());
                if let Some(active) = &mut self.active_download {
                    active.status = DownloadStatus::Completed(saved_path);
                    active.percent = Some(100.0);
                    active.speed = None;
                    active.eta = None;
                }
                self.show_toast("Download complete", false, cx);
            }
            Ok(Err(err)) => {
                error!("Download failed: {err}");
                let message = err.to_string();
                if let Some(active) = &mut self.active_download {
                    active.status = DownloadStatus::Failed(message.clone());
                }
                self.show_toast(format!("Download failed: {message}"), true, cx);
            }
            Err(join_err) if !join_err.is_cancelled() => {
                let message = join_err.to_string();
                if let Some(active) = &mut self.active_download {
                    active.status = DownloadStatus::Failed(message);
                }
            }
            Err(_) => {}
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.abort_active_download();
    }
}

fn matching_recent_searches(recent: &[String], query: &str) -> Vec<String> {
    let lower = query.to_lowercase();
    recent
        .iter()
        .filter(|s| s.to_lowercase().contains(&lower))
        .take(3)
        .cloned()
        .collect()
}

fn merge_search_suggestions(local: &[String], remote: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(8);
    for item in local.iter().cloned().chain(remote) {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_owned());
            if out.len() >= 8 {
                break;
            }
        }
    }
    out
}

struct RemoteSyncRequest {
    tokens: Option<OAuthTokens>,
    oauth_client_id: Option<String>,
    oauth_client_secret: Option<String>,
    sync_provider: Arc<dyn YouTubeSyncProvider>,
    catalog: Arc<dyn YouTubeCatalog>,
    cookies_active: bool,
}

#[derive(Default)]
struct RemoteSyncResult {
    updated_tokens: Option<OAuthTokens>,
    profile: Option<YouTubeAccountProfile>,
    remote_subs: Vec<Subscription>,
    remote_playlists: Vec<YouTubePlaylistSummary>,
    remote_wl: Vec<VideoSummary>,
    remote_sub_feed: Vec<VideoSummary>,
    oauth_error: Option<String>,
}

async fn fetch_remote_youtube_sync(req: RemoteSyncRequest) -> RemoteSyncResult {
    let mut out = RemoteSyncResult {
        updated_tokens: req.tokens.clone(),
        ..RemoteSyncResult::default()
    };

    if let Some(mut toks) = req.tokens {
        if toks.is_expired(unix_now_secs())
            && let Some(ref refresh_tok) = toks.refresh_token
            && let Some(cid) = req.oauth_client_id.as_deref()
            && let Ok(cfg) = OAuthConfig::new(cid, req.oauth_client_secret)
        {
            match refresh_oauth_token(&cfg, refresh_tok).await {
                Ok(refreshed) => {
                    let _ = KeychainTokenStore::default().save(&refreshed);
                    toks = refreshed.clone();
                    out.updated_tokens = Some(refreshed);
                }
                Err(err) => out.oauth_error = Some(format!("Token refresh failed: {err}")),
            }
        }
        if out.oauth_error.is_none() {
            match req.sync_provider.fetch_profile(&toks.access_token).await {
                Ok(p) => out.profile = Some(p),
                Err(err) => out.oauth_error = Some(err.to_string()),
            }
            out.remote_subs = req
                .sync_provider
                .list_subscriptions(&toks.access_token)
                .await
                .unwrap_or_default();
            out.remote_playlists = req
                .sync_provider
                .list_playlists(&toks.access_token)
                .await
                .unwrap_or_default();
        }
    }

    if req.cookies_active {
        out.remote_wl = req
            .catalog
            .authenticated_watch_later()
            .await
            .unwrap_or_default();
        out.remote_sub_feed = req
            .catalog
            .authenticated_subscriptions_feed()
            .await
            .unwrap_or_default();
    }
    out
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn exported_cookie_jar_path() -> PathBuf {
    directories::ProjectDirs::from("com", "rutube", "RuTube")
        .map_or_else(
            || std::env::temp_dir().join("rutube-youtube-cookies.txt"),
            |dirs| dirs.data_local_dir().join("youtube-cookies.txt"),
        )
}

#[cfg(test)]
mod tests {
    use rutube_core::{
        ChannelId, ResolvedMedia, StreamQuality, VideoDetails, VideoId, VideoSummary,
    };

    use super::WatchSession;

    fn sample_video_id() -> VideoId {
        VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"))
    }

    fn sample_channel_id(raw: &str) -> ChannelId {
        ChannelId::new(raw).unwrap_or_else(|e| panic!("{e}"))
    }

    fn sample_summary(title: &str, channel: &str, channel_id: Option<&str>, thumb: &str) -> VideoSummary {
        VideoSummary {
            id: sample_video_id(),
            title: title.to_owned(),
            channel_name: channel.to_owned(),
            channel_id: channel_id.map(sample_channel_id),
            channel_avatar_url: None,
            thumbnail_url: thumb.to_owned(),
            duration_secs: Some(300),
            view_count: Some(10_000),
            published_text: Some("1 day ago".to_owned()),
            is_live: false,
            is_short: false,
        }
    }

    fn sample_resolved(title: &str, channel: &str, thumb: Option<&str>, duration: Option<f64>) -> ResolvedMedia {
        ResolvedMedia {
            video_id: sample_video_id(),
            title: title.to_owned(),
            channel_name: channel.to_owned(),
            duration_secs: duration,
            thumbnail_url: thumb.map(ToOwned::to_owned),
            video_streams: Vec::new(),
            audio_streams: Vec::new(),
            subtitles: Vec::new(),
            chapters: Vec::new(),
            http_headers: Vec::new(),
        }
    }

    fn sample_details(summary: VideoSummary) -> VideoDetails {
        VideoDetails {
            summary,
            description: "Description".to_owned(),
            like_count: Some(500),
            subscriber_count_text: Some("50K".to_owned()),
            chapters: Vec::new(),
            related: Vec::new(),
            keywords: Vec::new(),
        }
    }

    #[test]
    fn watch_session_fallback_defaults_when_empty() {
        let vid = sample_video_id();
        let session = WatchSession::new(vid.clone(), None, StreamQuality::Auto);

        assert_eq!(session.display_title(), "Video dQw4w9WgXcQ");
        assert_eq!(session.display_channel_name(), "");
        assert_eq!(session.display_channel_id(), None);
        assert_eq!(session.display_thumbnail(), vid.default_thumbnail_url());

        let stored = session.summary_for_storage();
        assert_eq!(stored.id, vid);
        assert_eq!(stored.title, "Video dQw4w9WgXcQ");
        assert_eq!(stored.channel_name, "");
        assert_eq!(stored.channel_id, None);
        assert_eq!(stored.thumbnail_url, vid.default_thumbnail_url());
        assert_eq!(stored.duration_secs, None);
    }

    #[test]
    fn watch_session_uses_initial_summary_when_no_resolved_or_details() {
        let vid = sample_video_id();
        let initial = sample_summary(
            "Initial Title",
            "Initial Channel",
            Some("UC_initial_01"),
            "https://example.com/initial.jpg",
        );
        let session = WatchSession::new(vid, Some(initial.clone()), StreamQuality::P1080);

        assert_eq!(session.display_title(), "Initial Title");
        assert_eq!(session.display_channel_name(), "Initial Channel");
        assert_eq!(
            session.display_channel_id(),
            Some(sample_channel_id("UC_initial_01"))
        );
        assert_eq!(session.display_thumbnail(), "https://example.com/initial.jpg");
        assert_eq!(session.summary_for_storage(), initial);
    }

    #[test]
    fn watch_session_resolved_overrides_initial_for_display_and_populates_storage_when_no_initial() {
        let vid = sample_video_id();
        let initial = sample_summary(
            "Initial Title",
            "Initial Channel",
            Some("UC_initial_01"),
            "https://example.com/initial.jpg",
        );
        let mut session = WatchSession::new(vid.clone(), Some(initial.clone()), StreamQuality::Auto);
        session.resolved = Some(sample_resolved(
            "Resolved Title",
            "Resolved Channel",
            Some("https://example.com/resolved.jpg"),
            Some(245.9),
        ));

        assert_eq!(session.display_title(), "Resolved Title");
        assert_eq!(session.display_channel_name(), "Resolved Channel");
        // ResolvedMedia has no channel_id, so falls back to initial_summary
        assert_eq!(
            session.display_channel_id(),
            Some(sample_channel_id("UC_initial_01"))
        );
        assert_eq!(session.display_thumbnail(), "https://example.com/resolved.jpg");
        // When initial_summary is present and details is absent, summary_for_storage preserves initial_summary
        assert_eq!(session.summary_for_storage(), initial);

        // When resolved has thumbnail_url = None, falls back to initial_summary thumbnail
        if let Some(res) = &mut session.resolved {
            res.thumbnail_url = None;
        }
        assert_eq!(session.display_thumbnail(), "https://example.com/initial.jpg");

        // When initial_summary is None and resolved is Some, summary_for_storage uses resolved fields
        let mut resolved_only = WatchSession::new(vid.clone(), None, StreamQuality::Auto);
        resolved_only.resolved = Some(sample_resolved(
            "Resolved Only Title",
            "Resolved Only Channel",
            Some("https://example.com/res_only.jpg"),
            Some(182.4),
        ));
        let stored = resolved_only.summary_for_storage();
        assert_eq!(stored.id, vid);
        assert_eq!(stored.title, "Resolved Only Title");
        assert_eq!(stored.channel_name, "Resolved Only Channel");
        assert_eq!(stored.channel_id, None);
        assert_eq!(stored.thumbnail_url, "https://example.com/res_only.jpg");
        assert_eq!(stored.duration_secs, Some(182));
    }

    #[test]
    fn watch_session_details_takes_highest_priority_over_resolved_and_initial() {
        let vid = sample_video_id();
        let initial = sample_summary(
            "Initial Title",
            "Initial Channel",
            Some("UC_initial_01"),
            "https://example.com/initial.jpg",
        );
        let details_summary = sample_summary(
            "Details Title",
            "Details Channel",
            Some("UC_details_99"),
            "https://example.com/details.jpg",
        );
        let mut session = WatchSession::new(vid, Some(initial), StreamQuality::P720);
        session.resolved = Some(sample_resolved(
            "Resolved Title",
            "Resolved Channel",
            Some("https://example.com/resolved.jpg"),
            Some(99.0),
        ));
        session.details = Some(sample_details(details_summary.clone()));

        assert_eq!(session.display_title(), "Details Title");
        assert_eq!(session.display_channel_name(), "Details Channel");
        assert_eq!(
            session.display_channel_id(),
            Some(sample_channel_id("UC_details_99"))
        );
        assert_eq!(session.display_thumbnail(), "https://example.com/details.jpg");
        assert_eq!(session.summary_for_storage(), details_summary);

        // If details has channel_id: None, display_channel_id falls back to initial_summary
        if let Some(d) = &mut session.details {
            d.summary.channel_id = None;
        }
        assert_eq!(
            session.display_channel_id(),
            Some(sample_channel_id("UC_initial_01"))
        );
    }
}
