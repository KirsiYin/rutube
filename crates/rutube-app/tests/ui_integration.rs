use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use gpui_component::Root;
use parking_lot::RwLock;
use rutube_app::actions;
use rutube_app::runtime::{ImageLoader, TokioBridge};
use rutube_app::state::{AppServices, AppState, DownloadStatus, Route};
use rutube_app::views::RootAppView;
use rutube_app::views::pip::PipWindowView;
use rutube_core::{
    AppSettings, AudioStream, ChannelDetails, ChannelId, ChannelSummary, Chapter, CookieBrowser,
    CoreError, DeviceLoginChallenge, DownloadMode, DownloadProgress, DownloadProgressCallback,
    HomeFeedChip, HomeFeedPage, ResolvedMedia, Result, SearchFilter, SearchResultPage,
    SponsorBlockProvider, SponsorCategory, SponsorSegment, StreamQuality, StreamResolver,
    Subscription, SubtitleTrack, TvOAuthSession, VideoDetails, VideoId, VideoRating, VideoStream,
    VideoSummary, YouTubeAccountProfile, YouTubeCatalog,
};
use rutube_player::MpvPlayer;
use rutube_storage::{Storage, ThumbnailCache};
use rutube_youtube::CookieSource;
use tempfile::TempDir;

struct MockCatalog {
    search_calls: AtomicUsize,
    fail_next_search: AtomicBool,
    last_search_filter: RwLock<SearchFilter>,
    tv_ratings: AtomicUsize,
    tv_subscribes: AtomicUsize,
    tv_unsubscribes: AtomicUsize,
}

impl MockCatalog {
    fn new() -> Self {
        Self {
            search_calls: AtomicUsize::new(0),
            fail_next_search: AtomicBool::new(false),
            last_search_filter: RwLock::new(SearchFilter::All),
            tv_ratings: AtomicUsize::new(0),
            tv_subscribes: AtomicUsize::new(0),
            tv_unsubscribes: AtomicUsize::new(0),
        }
    }

    fn sample_video(id: &str, title: &str, channel: &str) -> VideoSummary {
        VideoSummary {
            id: VideoId::parse(id).unwrap_or_else(|e| panic!("{e}")),
            title: title.to_owned(),
            channel_name: channel.to_owned(),
            channel_id: Some(
                ChannelId::new("UC_test_channel_001").unwrap_or_else(|e| panic!("{e}")),
            ),
            channel_avatar_url: None,
            thumbnail_url: String::new(),
            duration_secs: Some(615),
            view_count: Some(125_000),
            published_text: Some("2 days ago".to_owned()),
            is_live: false,
            is_short: false,
            is_members_only: false,
        }
    }
}

#[async_trait]
impl YouTubeCatalog for MockCatalog {
    async fn trending(&self) -> Result<Vec<VideoSummary>> {
        Ok(vec![
            Self::sample_video("dQw4w9WgXcQ", "Rust 2024 Deep Dive", "Rustacean"),
            Self::sample_video("jNQXAC9IVRw", "GPUI 0.3 Architecture", "Zed Dev"),
        ])
    }

    async fn home_feed(&self, continuation: Option<&str>) -> Result<HomeFeedPage> {
        match continuation {
            None => Ok(HomeFeedPage {
                items: self.trending().await?,
                continuation: Some("home-page-2".to_owned()),
                chips: vec![
                    HomeFeedChip {
                        label: "All".to_owned(),
                        continuation: None,
                        selected: true,
                    },
                    HomeFeedChip {
                        label: "Rust".to_owned(),
                        continuation: Some("chip-rust".to_owned()),
                        selected: false,
                    },
                ],
            }),
            Some("home-page-2") => Ok(HomeFeedPage {
                items: vec![
                    Self::sample_video("dQw4w9WgXcQ", "Duplicate Home Page 1", "Rustacean"),
                    Self::sample_video("M7lc1UVf-VE", "Home Page 2 Personalized", "Systems Lab"),
                ],
                continuation: None,
                chips: Vec::new(),
            }),
            Some("chip-rust") => Ok(HomeFeedPage {
                items: vec![Self::sample_video(
                    "M7lc1UVf-VE",
                    "Rust Async Internals",
                    "Systems Lab",
                )],
                continuation: None,
                chips: Vec::new(),
            }),
            Some(_) => Ok(HomeFeedPage::default()),
        }
    }

    async fn search_suggestions(&self, query: &str) -> Result<Vec<String>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![
            format!("{trimmed} tutorial"),
            format!("{trimmed} 2026"),
            format!("{trimmed} live"),
        ])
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
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_search_filter.write() = filter;
        if self.fail_next_search.swap(false, Ordering::SeqCst) {
            return Err(CoreError::Network("simulated search failure".to_owned()));
        }
        if continuation.is_some() {
            return Ok(SearchResultPage {
                query: query.to_owned(),
                channels: Vec::new(),
                items: vec![
                    // Deliberate duplicate of page-1 item to verify deduplication.
                    Self::sample_video(
                        "dQw4w9WgXcQ",
                        &format!("{query} — Duplicate Page 1 Item"),
                        "Rustacean",
                    ),
                    Self::sample_video(
                        "M7lc1UVf-VE",
                        &format!("{query} — Page 2 Result"),
                        "Second Page Channel",
                    ),
                ],
                continuation: None,
            });
        }
        if filter == SearchFilter::Live {
            let mut live_vid = Self::sample_video(
                "myQmj1_s_tM",
                &format!("{query} — Live Stream Now"),
                "DrNho",
            );
            live_vid.is_live = true;
            live_vid.duration_secs = None;
            return Ok(SearchResultPage {
                query: query.to_owned(),
                channels: Vec::new(),
                items: vec![live_vid],
                continuation: None,
            });
        }
        Ok(SearchResultPage {
            query: query.to_owned(),
            channels: vec![ChannelSummary {
                id: ChannelId::new("UC_search_channel_01").unwrap_or_else(|e| panic!("{e}")),
                name: "Rustacean Official".to_owned(),
                handle: Some("@rustacean".to_owned()),
                avatar_url: None,
                subscriber_count_text: Some("120K subscribers".to_owned()),
                description: Some("Rust & GPUI deep dives and livestreams".to_owned()),
            }],
            items: vec![
                Self::sample_video(
                    "dQw4w9WgXcQ",
                    &format!("{query} — First Result"),
                    "Rustacean",
                ),
                Self::sample_video(
                    "jNQXAC9IVRw",
                    &format!("{query} — Second Result"),
                    "Zed Dev",
                ),
            ],
            continuation: Some("next-token-123".to_owned()),
        })
    }

    async fn video_details(&self, id: &VideoId) -> Result<VideoDetails> {
        Ok(VideoDetails {
            summary: Self::sample_video(id.as_str(), "Detailed Test Video", "Rustacean"),
            description: "Line 1 description\n0:00 Intro\n1:00 Main Topic\n3:30 Outro".to_owned(),
            like_count: Some(4200),
            subscriber_count_text: Some("120K subscribers".to_owned()),
            chapters: vec![
                Chapter {
                    title: "Intro".to_owned(),
                    start_secs: 0.0,
                    end_secs: Some(60.0),
                },
                Chapter {
                    title: "Main Topic".to_owned(),
                    start_secs: 60.0,
                    end_secs: Some(210.0),
                },
            ],
            related: vec![Self::sample_video(
                "M7lc1UVf-VE",
                "Related Next Video",
                "Next Creator",
            )],
            keywords: vec!["rust".to_owned(), "gpui".to_owned()],
        })
    }

    async fn channel_details(&self, id: &ChannelId) -> Result<ChannelDetails> {
        Ok(ChannelDetails {
            id: id.clone(),
            name: "Rustacean".to_owned(),
            handle: Some("@rustacean".to_owned()),
            avatar_url: None,
            banner_url: None,
            subscriber_count_text: Some("120K subscribers".to_owned()),
            description: "All about Rust 2024 and GPUI".to_owned(),
            videos: vec![Self::sample_video(
                "dQw4w9WgXcQ",
                "Channel Video 1",
                "Rustacean",
            )],
        })
    }

    async fn authenticated_subscriptions_list(&self) -> Result<Vec<Subscription>> {
        Ok(vec![Subscription {
            channel_id: ChannelId::new("UC_synced_ch_01").unwrap_or_else(|e| panic!("{e}")),
            channel_name: "Synced Rust Channel".to_owned(),
            avatar_url: None,
            subscribed_at: 1_700_000_000,
        }])
    }

    async fn authenticated_account_profile(&self) -> Result<Option<YouTubeAccountProfile>> {
        Ok(Some(YouTubeAccountProfile {
            channel_id: None,
            display_name: "TV User".to_owned(),
            handle: Some("@tvuser".to_owned()),
            avatar_url: None,
        }))
    }

    async fn authenticated_rate_video(&self, _id: &VideoId, _rating: VideoRating) -> Result<()> {
        self.tv_ratings.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn authenticated_subscribe(&self, _id: &ChannelId, subscribe: bool) -> Result<()> {
        if subscribe {
            self.tv_subscribes.fetch_add(1, Ordering::SeqCst);
        } else {
            self.tv_unsubscribes.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

struct MockResolver;

#[async_trait]
impl StreamResolver for MockResolver {
    async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia> {
        Ok(ResolvedMedia {
            video_id: id.clone(),
            title: "Synthetic Test Stream".to_owned(),
            channel_name: "Rustacean".to_owned(),
            duration_secs: Some(120.0),
            thumbnail_url: None,
            video_streams: vec![
                VideoStream {
                    url: "av://lavfi:testsrc=duration=10:size=320x180:rate=15".to_owned(),
                    height: 1080,
                    width: Some(1920),
                    fps: Some(60),
                    codec: "avc1.64002a".to_owned(),
                    bitrate_kbps: Some(4500),
                    has_audio: true,
                    ext: "mp4".to_owned(),
                    format_id: "137".to_owned(),
                },
                VideoStream {
                    url: "av://lavfi:testsrc=duration=10:size=320x180:rate=15".to_owned(),
                    height: 720,
                    width: Some(1280),
                    fps: Some(30),
                    codec: "avc1.64001f".to_owned(),
                    bitrate_kbps: Some(2000),
                    has_audio: true,
                    ext: "mp4".to_owned(),
                    format_id: "22".to_owned(),
                },
            ],
            audio_streams: vec![AudioStream {
                url: "av://lavfi:anullsrc=r=44100:cl=stereo".to_owned(),
                codec: "opus".to_owned(),
                bitrate_kbps: Some(160),
                language: Some("en".to_owned()),
                ext: "webm".to_owned(),
                format_id: "251".to_owned(),
            }],
            subtitles: vec![SubtitleTrack {
                language_code: "en".to_owned(),
                label: "English".to_owned(),
                url: "https://example.com/en.vtt".to_owned(),
                is_auto_generated: false,
                ext: "vtt".to_owned(),
            }],
            chapters: vec![],
            http_headers: vec![],
        })
    }

    async fn download(
        &self,
        id: &VideoId,
        mode: DownloadMode,
        output_dir: &Path,
        on_progress: DownloadProgressCallback,
    ) -> Result<PathBuf> {
        on_progress(DownloadProgress {
            percent: Some(50.0),
            speed: Some("4.5MiB/s".to_owned()),
            eta: Some("00:05".to_owned()),
        });
        let ext = match mode {
            DownloadMode::Video1080p
            | DownloadMode::Video720p
            | DownloadMode::Video480p
            | DownloadMode::Video360p => "mp4",
            DownloadMode::AudioOnly => "m4a",
        };
        let path = output_dir.join(format!("test_{}.{ext}", id.as_str()));
        std::fs::write(&path, b"mock-media-bytes")?;
        on_progress(DownloadProgress {
            percent: Some(100.0),
            speed: None,
            eta: Some("00:00".to_owned()),
        });
        Ok(path)
    }
}

struct MockSponsorBlock;

#[async_trait]
impl SponsorBlockProvider for MockSponsorBlock {
    async fn fetch_segments(
        &self,
        _id: &VideoId,
        categories: &[SponsorCategory],
    ) -> Result<Vec<SponsorSegment>> {
        if categories.contains(&SponsorCategory::Sponsor) {
            Ok(vec![SponsorSegment {
                uuid: "seg-sponsor-1".to_owned(),
                category: SponsorCategory::Sponsor,
                start_secs: 10.0,
                end_secs: 25.0,
                video_duration_secs: Some(120.0),
            }])
        } else {
            Ok(Vec::new())
        }
    }
}

struct MountedTestApp<'a> {
    root_view: Entity<RootAppView>,
    app_state: Entity<AppState>,
    cx: &'a mut VisualTestContext,
    catalog: Arc<MockCatalog>,
    _tmp_dir: TempDir,
}

fn mount_test_app(cx: &mut TestAppContext) -> MountedTestApp<'_> {
    let catalog = Arc::new(MockCatalog::new());
    let catalog_dyn: Arc<dyn YouTubeCatalog> = catalog.clone();

    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        actions::bind_keys(cx);
        TokioBridge::init(cx).unwrap_or_else(|e| panic!("{e}"));
    });

    let tmp_dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let thumb_cache =
        ThumbnailCache::new(tmp_dir.path().join("thumbs")).unwrap_or_else(|e| panic!("{e}"));
    let storage = Storage::open_in_memory().unwrap_or_else(|e| panic!("{e}"));
    let player = MpvPlayer::new().unwrap_or_else(|e| panic!("{e}"));

    let services = AppServices {
        catalog: catalog_dyn,
        resolver: Arc::new(MockResolver),
        sponsorblock: Arc::new(MockSponsorBlock),
        cookie_jar: Arc::new(RwLock::new(None)),
        cookie_source: Arc::new(RwLock::new(CookieSource::None)),
        tv_bearer_token: Arc::new(RwLock::new(None)),
        storage,
        player,
        images: ImageLoader::new(thumb_cache),
        settings: AppSettings::default(),
        frame_dirty_flag: Arc::new(AtomicBool::new(false)),
        sync_notify: Arc::new(tokio::sync::Notify::new()),
        auto_load_home: false,
        start_sync_loop: false,
        load_keychain_on_start: false,
    };

    let app_state = cx.new(|cx| AppState::new(services, cx));
    let app_state_for_view = app_state.clone();
    let mut root_app_view_slot: Option<Entity<RootAppView>> = None;

    let (_, visual_cx) = cx.add_window_view(|window, cx| {
        let app_view = cx.new(|cx| RootAppView::new(app_state_for_view, window, cx));
        root_app_view_slot = Some(app_view.clone());
        Root::new(app_view, window, cx)
    });

    visual_cx.update(|window, _| window.activate_window());
    redraw(visual_cx);

    let root_view = root_app_view_slot.unwrap_or_else(|| panic!("root_app_view not created"));
    MountedTestApp {
        root_view,
        app_state,
        cx: visual_cx,
        catalog,
        _tmp_dir: tmp_dir,
    }
}

fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
}

fn wait_for(
    cx: &mut VisualTestContext,
    timeout: Duration,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        redraw(cx);
        if condition(cx) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn focus_root(root_view: &Entity<RootAppView>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let handle = root_view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    redraw(cx);
}

fn focus_input(
    input: &Entity<gpui_component::input::InputState>,
    cx: &mut VisualTestContext,
) {
    cx.update(|window, cx| {
        let handle = input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    });
    redraw(cx);
}

#[gpui::test]
fn repro_search_input_accepts_all_characters_including_shortcuts(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());
    focus_input(&search_input, cx);

    assert!(
        cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)),
        "search input should be focused"
    );

    cx.simulate_keystrokes("r u s t space f i l m space j k l m /");
    cx.run_until_parked();

    let value = search_input.read_with(&*cx, |s, _| s.value().to_string());
    assert_eq!(
        value, "rust film jklm/",
        "Search input MUST receive all typed characters including shortcut keys, got: {value:?}"
    );

    cx.simulate_keystrokes("enter");
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| !s.search_loading)
        }),
        "search should settle"
    );

    let route = app_state.read_with(&*cx, |s, _| s.route.clone());
    assert_eq!(route, Route::Search);
    let query = app_state.read_with(&*cx, |s, _| s.search_query.clone());
    assert_eq!(query, "rust film jklm/");
}

#[gpui::test]
fn repro_clicking_search_input_focuses_and_accepts_text(cx: &mut TestAppContext) {
    let MountedTestApp { root_view, cx, .. } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    let bounds = search_input.read_with(&*cx, |s, _| s.input_bounds());
    assert!(
        bounds.size.width > gpui::px(10.0) && bounds.size.height > gpui::px(10.0),
        "search input must have non-zero clickable bounds, got: {bounds:?}"
    );

    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    redraw(cx);

    let is_focused =
        cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window));
    assert!(
        is_focused,
        "clicking inside search input bounds ({bounds:?}) MUST focus search_input"
    );

    cx.simulate_keystrokes("a b c");
    cx.run_until_parked();
    let val = search_input.read_with(&*cx, |s, _| s.value().to_string());
    assert_eq!(val, "abc");
}

#[gpui::test]
fn search_clicking_input_focuses_and_accepts_ascii_shortcuts_and_vietnamese(
    cx: &mut TestAppContext,
) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    let bounds = search_input.read_with(&*cx, |s, _| s.input_bounds());
    assert!(bounds.size.width > gpui::px(10.0) && bounds.size.height > gpui::px(10.0));

    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    redraw(cx);
    assert!(cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)));

    // Type ASCII including all single-key playback shortcut characters, then Vietnamese UTF-8
    cx.simulate_keystrokes("r u s t space f i l m space j k l m /");
    cx.simulate_input(" nhạc không quảng cáo");
    cx.run_until_parked();
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "rust film jklm/ nhạc không quảng cáo"
    );

    // Backspace deletes the final character
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    let expected_query = "rust film jklm/ nhạc không quảng cá";
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        expected_query
    );

    // Press Enter and wait for Tokio search task to settle
    cx.simulate_keystrokes("enter");
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                !s.search_loading && s.search_page.as_ref().is_some_and(|p| p.items.len() == 2)
            })
        }),
        "search results should load within timeout"
    );

    let (route, query, item_count, recent_in_state, recent_in_db) =
        app_state.read_with(&*cx, |s, _| {
            (
                s.route.clone(),
                s.search_query.clone(),
                s.search_page.as_ref().map_or(0, |p| p.items.len()),
                s.recent_searches.clone(),
                s.storage
                    .recent_searches(12)
                    .unwrap_or_else(|e| panic!("recent_searches failed: {e}")),
            )
        });

    assert_eq!(route, Route::Search);
    assert_eq!(query, expected_query);
    assert_eq!(item_count, 2);
    assert_eq!(recent_in_state.first().map(String::as_str), Some(expected_query));
    assert_eq!(recent_in_db.first().map(String::as_str), Some(expected_query));
}

#[gpui::test]
fn search_shortcuts_slash_and_cmd_k_focus_input(cx: &mut TestAppContext) {
    let MountedTestApp { root_view, cx, .. } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    // Focus RootAppView and press '/'
    focus_root(&root_view, cx);
    assert!(cx.update(|window, cx| root_view.read(cx).focus_handle(cx).is_focused(window)));

    cx.simulate_keystrokes("/");
    cx.run_until_parked();
    redraw(cx);

    assert!(
        cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)),
        "pressing '/' outside input must focus search_input"
    );
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "",
        "pressing '/' to focus search must NOT insert '/' into search_input"
    );

    // Return focus to RootAppView and press cmd-k
    focus_root(&root_view, cx);
    assert!(!cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)));

    cx.simulate_keystrokes("cmd-k");
    cx.run_until_parked();
    redraw(cx);

    assert!(
        cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)),
        "pressing 'cmd-k' must focus search_input"
    );
}

#[gpui::test]
fn search_typing_survives_periodic_state_notify_rerenders(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    focus_input(&search_input, cx);
    cx.simulate_keystrokes("r u s t");
    cx.run_until_parked();
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "rust"
    );

    // Simulate multiple 60Hz AppState notifications and full window redraws
    for _ in 0..8 {
        app_state.update(cx, |_, cx| cx.notify());
        redraw(cx);
        cx.run_until_parked();
    }

    assert!(
        cx.update(|window, cx| search_input.read(cx).focus_handle(cx).is_focused(window)),
        "search_input focus must survive periodic AppState::notify() rerenders"
    );

    cx.simulate_keystrokes("space t u t o r i a l");
    cx.run_until_parked();
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "rust tutorial"
    );
}

#[gpui::test]
fn search_pasting_youtube_url_opens_watch_directly(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    focus_input(&search_input, cx);
    cx.simulate_input("https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    redraw(cx);

    let expected_vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Watch(expected_vid.clone())
    );
    assert!(
        cx.update(|window, cx| root_view.read(cx).focus_handle(cx).is_focused(window)),
        "opening Watch directly from search URL should return focus to RootAppView"
    );

    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.watch.as_ref().is_some_and(|w| {
                    !w.loading_stream
                        && !w.loading_details
                        && w.resolved.is_some()
                        && w.details.is_some()
                        && !w.sponsor_segments.is_empty()
                })
            })
        }),
        "stream, VideoDetails, and SponsorBlock segments should load"
    );

    let (history_state, history_db, seg_count) = app_state.read_with(&*cx, |s, _| {
        (
            s.watch_history.clone(),
            s.storage
                .list_watch_history(10)
                .unwrap_or_else(|e| panic!("{e}")),
            s.watch
                .as_ref()
                .map_or(0, |w| w.sponsor_segments.len()),
        )
    });

    assert_eq!(seg_count, 1);
    assert_eq!(history_state.len(), 1);
    assert_eq!(history_state[0].video_id, expected_vid);
    assert_eq!(history_db.len(), 1);
    assert_eq!(history_db[0].video_id, expected_vid);
}

#[gpui::test]
fn search_load_more_appends_deduplicated_results(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);

    app_state.update(cx, |s, cx| s.submit_search("rust gpui", cx));
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                !s.search_loading && s.search_page.as_ref().is_some_and(|p| p.items.len() == 2)
            })
        }),
        "page 1 should finish loading"
    );

    let cont = app_state.read_with(&*cx, |s, _| {
        s.search_page.as_ref().and_then(|p| p.continuation.clone())
    });
    assert_eq!(cont.as_deref(), Some("next-token-123"));

    app_state.update(cx, AppState::load_more_search);
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                !s.search_loading_more
                    && s.search_page
                        .as_ref()
                        .is_some_and(|p| p.continuation.is_none())
            })
        }),
        "page 2 should finish loading and clear continuation"
    );

    let (ids, continuation) = app_state.read_with(&*cx, |s, _| {
        let page = s
            .search_page
            .as_ref()
            .unwrap_or_else(|| panic!("search_page should be Some"));
        let ids: Vec<String> = page.items.iter().map(|v| v.id.as_str().to_owned()).collect();
        (ids, page.continuation.clone())
    });

    assert_eq!(continuation, None);
    assert_eq!(ids.len(), 3, "duplicate from page 2 must be deduplicated");
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(unique.len(), 3);
    assert_eq!(ids, vec!["dQw4w9WgXcQ", "jNQXAC9IVRw", "M7lc1UVf-VE"]);
}

#[gpui::test]
fn home_feed_load_render_and_navigation_history(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);

    app_state.update(cx, AppState::load_home);
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| !s.home_loading && s.home_videos.len() == 2)
        }),
        "home feed trending videos should load"
    );
    redraw(cx);

    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);

    app_state.update(cx, |s, cx| s.navigate(Route::WatchLater, cx));
    redraw(cx);
    app_state.update(cx, |s, cx| s.navigate(Route::History, cx));
    redraw(cx);
    app_state.update(cx, |s, cx| s.navigate(Route::Settings, cx));
    redraw(cx);

    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Settings
    );
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route_history.clone()),
        vec![Route::Home, Route::WatchLater, Route::History]
    );

    app_state.update(cx, AppState::navigate_back);
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::History
    );

    app_state.update(cx, AppState::navigate_back);
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::WatchLater
    );

    app_state.update(cx, AppState::navigate_back);
    redraw(cx);
    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);
    assert!(app_state.read_with(&*cx, |s, _| s.route_history.is_empty()));
}

#[gpui::test]
fn subscriptions_lifecycle_feed_channel_and_import(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let cid = ChannelId::new("UC_test_channel_001").unwrap_or_else(|e| panic!("{e}"));

    // Subscribe to channel
    app_state.update(cx, |s, cx| {
        s.toggle_subscribe(cid.clone(), "Rustacean".to_owned(), None, cx);
    });
    redraw(cx);

    assert!(app_state.read_with(&*cx, |s, _| {
        s.subscribed_ids.contains(cid.as_str())
            && s.subscriptions.len() == 1
            && s.storage.is_subscribed(&cid).unwrap_or(false)
    }));

    // Open Subscriptions feed and verify aggregated videos render
    app_state.update(cx, AppState::open_subscriptions);
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.route == Route::Subscriptions
                    && !s.subscriptions_loading
                    && !s.subscriptions_feed.is_empty()
            })
        }),
        "subscriptions feed should aggregate channel videos"
    );
    redraw(cx);

    // Open Channel page and verify details render
    app_state.update(cx, |s, cx| s.open_channel(cid.clone(), cx));
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.route == Route::Channel(cid.clone())
                    && !s.channel_loading
                    && s.channel_details.is_some()
            })
        }),
        "channel details should load"
    );
    redraw(cx);

    // Unsubscribe
    app_state.update(cx, |s, cx| {
        s.toggle_subscribe(cid.clone(), "Rustacean".to_owned(), None, cx);
    });
    assert!(app_state.read_with(&*cx, |s, _| {
        !s.subscribed_ids.contains(cid.as_str())
            && s.subscriptions.is_empty()
            && !s.storage.is_subscribed(&cid).unwrap_or(true)
    }));

    // Import via Takeout CSV
    let csv = "Channel Id,Channel Url,Channel Title\n\
               UC_csv_channel_000001,https://www.youtube.com/channel/UC_csv_channel_000001,CSV Channel One\n\
               UC_csv_channel_000002,https://www.youtube.com/channel/UC_csv_channel_000002,CSV Channel Two\n";
    app_state.update(cx, |s, cx| s.import_subscriptions_text(csv, cx));
    assert!(app_state.read_with(&*cx, |s, _| {
        s.subscribed_ids.contains("UC_csv_channel_000001")
            && s.subscribed_ids.contains("UC_csv_channel_000002")
    }));

    // Import via NewPipe JSON
    let json = r#"{
        "subscriptions": [
            {"url": "https://www.youtube.com/channel/UC_json_channel_00001", "name": "JSON Chan"},
            {"url": "https://www.youtube.com/@NoBoilerplate", "name": "No Boilerplate"}
        ]
    }"#;
    app_state.update(cx, |s, cx| s.import_subscriptions_text(json, cx));
    assert!(app_state.read_with(&*cx, |s, _| {
        s.subscribed_ids.contains("UC_json_channel_00001")
            && s.subscribed_ids.contains("@NoBoilerplate")
    }));

    // Import via OPML XML
    let opml = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="1.1">
  <body>
    <outline text="YouTube">
      <outline text="OPML Dev" title="OPML Dev" type="rss"
               xmlUrl="https://www.youtube.com/feeds/videos.xml?channel_id=UC_opml_channel_00001" />
    </outline>
  </body>
</opml>"#;
    app_state.update(cx, |s, cx| s.import_subscriptions_text(opml, cx));
    assert!(app_state.read_with(&*cx, |s, _| {
        s.subscribed_ids.contains("UC_opml_channel_00001")
            && s.subscriptions.len() == 5
            && s.storage.list_subscriptions().map_or(0, |v| v.len()) == 5
    }));

    app_state.update(cx, |s, cx| s.navigate(Route::Subscriptions, cx));
    redraw(cx);
}

#[gpui::test]
fn watch_later_and_history_full_lifecycle(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let sample = MockCatalog::sample_video("dQw4w9WgXcQ", "Saved Video", "Rustacean");
    let vid1 = sample.id.clone();
    let vid2 = VideoId::parse("jNQXAC9IVRw").unwrap_or_else(|e| panic!("{e}"));

    // Watch Later: add -> render -> remove -> render
    app_state.update(cx, |s, cx| s.toggle_watch_later(&sample, cx));
    assert!(app_state.read_with(&*cx, |s, _| {
        s.watch_later_ids.contains(vid1.as_str())
            && s.watch_later_videos.len() == 1
            && s.storage.is_in_watch_later(&vid1).unwrap_or(false)
    }));
    app_state.update(cx, |s, cx| s.navigate(Route::WatchLater, cx));
    redraw(cx);

    app_state.update(cx, |s, cx| s.toggle_watch_later(&sample, cx));
    assert!(app_state.read_with(&*cx, |s, _| {
        !s.watch_later_ids.contains(vid1.as_str())
            && s.watch_later_videos.is_empty()
            && !s.storage.is_in_watch_later(&vid1).unwrap_or(true)
    }));
    redraw(cx);

    // History: open video -> verify recorded -> render History -> remove single -> record another -> clear all
    app_state.update(cx, |s, cx| s.open_video(vid1.clone(), Some(sample.clone()), cx));
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.watch_history.iter().any(|h| h.video_id == vid1)
            })
        }),
        "first video should be recorded in watch history"
    );

    app_state.update(cx, |s, cx| s.navigate(Route::History, cx));
    redraw(cx);

    app_state.update(cx, |s, cx| s.remove_history_item(&vid1, cx));
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| {
        s.watch_history.is_empty()
            && s.storage.list_watch_history(10).map_or(1, |v| v.len()) == 0
    }));

    app_state.update(cx, |s, cx| s.open_video(vid2.clone(), None, cx));
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.watch_history.iter().any(|h| h.video_id == vid2)
            })
        }),
        "second video should be recorded in watch history"
    );

    app_state.update(cx, AppState::clear_history);
    app_state.update(cx, |s, cx| s.navigate(Route::History, cx));
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| {
        s.watch_history.is_empty()
            && s.storage.list_watch_history(10).map_or(1, |v| v.len()) == 0
    }));
}

#[gpui::test]
fn watch_view_playback_controls_modes_quality_speed_subtitles_and_mini_player(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));

    app_state.update(cx, |s, cx| s.open_video(vid.clone(), None, cx));

    // Wait for resolved streams, details, SponsorBlock segments, and real libmpv BGRA frame
    assert!(
        wait_for(cx, Duration::from_secs(5), |cx| {
            app_state.read_with(&*cx, |s, _| {
                let watch_ready = s.watch.as_ref().is_some_and(|w| {
                    w.resolved.is_some()
                        && w.details.is_some()
                        && !w.sponsor_segments.is_empty()
                });
                let frame_ready =
                    s.player.frame_generation() > 0 || s.player.latest_frame().is_some();
                watch_ready && frame_ready
            })
        }),
        "watch session and real libmpv testsrc video frame should render"
    );

    // 1. Normal mode render (pulls real BGRA frame into VideoViewport)
    redraw(cx);

    // 2. Theater mode render
    app_state.update(cx, |s, cx| {
        if let Some(w) = &mut s.watch {
            w.theater_mode = true;
        }
        cx.notify();
    });
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| s.watch.as_ref().is_some_and(|w| w.theater_mode)));

    // 3. Fullscreen mode render
    cx.update(|window, cx| {
        app_state.update(cx, |s, cx| s.toggle_fullscreen(window, cx));
    });
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| s.is_fullscreen));

    cx.update(|window, cx| {
        app_state.update(cx, |s, cx| s.toggle_fullscreen(window, cx));
    });
    redraw(cx);
    assert!(!app_state.read_with(&*cx, |s, _| s.is_fullscreen));

    // 4. Mini-player mode (navigate Home while watch session is active)
    app_state.update(cx, |s, cx| s.navigate(Route::Home, cx));
    redraw(cx);
    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);
    assert!(app_state.read_with(&*cx, |s, _| s.watch.is_some()));

    // Return to WatchView for playback control assertions
    app_state.update(cx, |s, cx| s.navigate(Route::Watch(vid.clone()), cx));
    redraw(cx);

    // Quality switching
    app_state.update(cx, |s, cx| s.switch_quality(StreamQuality::P720, cx));
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.watch.as_ref().map(|w| w.selected_quality)),
        Some(StreamQuality::P720)
    );

    app_state.update(cx, |s, cx| s.switch_quality(StreamQuality::AudioOnly, cx));
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.watch.as_ref().map(|w| w.selected_quality)),
        Some(StreamQuality::AudioOnly)
    );

    // Speed, volume, mute
    app_state.update(cx, |s, cx| s.set_speed(1.5, cx));
    assert!((app_state.read_with(&*cx, |s, _| s.player_snapshot.speed) - 1.5).abs() < 0.001);

    app_state.update(cx, |s, cx| s.set_volume(0.5, cx));
    assert!((app_state.read_with(&*cx, |s, _| s.player_snapshot.volume) - 0.5).abs() < 0.001);

    app_state.update(cx, AppState::toggle_mute);
    assert!(app_state.read_with(&*cx, |s, _| s.player_snapshot.muted));
    app_state.update(cx, AppState::toggle_mute);
    assert!(!app_state.read_with(&*cx, |s, _| s.player_snapshot.muted));

    // Subtitles
    app_state.update(cx, |s, cx| s.set_subtitle(Some(0), cx));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.watch.as_ref().and_then(|w| w.active_subtitle)),
        Some(0)
    );
    app_state.update(cx, |s, cx| s.set_subtitle(None, cx));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.watch.as_ref().and_then(|w| w.active_subtitle)),
        None
    );

    // Close player returns to Home and clears watch session
    app_state.update(cx, AppState::close_player);
    redraw(cx);
    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);
    assert!(app_state.read_with(&*cx, |s, _| s.watch.is_none()));
}

#[gpui::test]
fn keyboard_shortcuts_work_outside_input_and_never_hijack_any_input(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));

    app_state.update(cx, |s, cx| {
        s.open_video(vid.clone(), None, cx);
        s.set_volume(0.5, cx);
    });
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.watch.as_ref().is_some_and(|w| w.resolved.is_some())
            })
        }),
        "watch session should resolve before testing shortcuts"
    );

    focus_root(&root_view, cx);

    // 'm' toggles mute
    cx.simulate_keystrokes("m");
    cx.run_until_parked();
    assert!(app_state.read_with(&*cx, |s, _| s.player_snapshot.muted));
    cx.simulate_keystrokes("m");
    cx.run_until_parked();
    assert!(!app_state.read_with(&*cx, |s, _| s.player_snapshot.muted));

    // 'up' raises volume, 'down' lowers volume
    let vol_before = app_state.read_with(&*cx, |s, _| s.player_snapshot.volume);
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    let vol_after_up = app_state.read_with(&*cx, |s, _| s.player_snapshot.volume);
    assert!(vol_after_up > vol_before, "up arrow should increase volume");

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let vol_after_down = app_state.read_with(&*cx, |s, _| s.player_snapshot.volume);
    assert!(
        vol_after_down < vol_after_up,
        "down arrow should decrease volume"
    );

    // 'f' enters fullscreen, 'escape' exits fullscreen
    cx.simulate_keystrokes("f");
    cx.run_until_parked();
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| s.is_fullscreen));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    redraw(cx);
    assert!(!app_state.read_with(&*cx, |s, _| s.is_fullscreen));

    // 'i' toggles Watch <-> Home mini-player
    cx.simulate_keystrokes("i");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);

    cx.simulate_keystrokes("i");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Watch(vid)
    );

    // Modifier navigation shortcuts: cmd-, -> Settings, cmd-1 -> Home, cmd-[ -> Back (Settings)
    cx.simulate_keystrokes("cmd-,");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Settings
    );

    cx.simulate_keystrokes("cmd-1");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(app_state.read_with(&*cx, |s, _| s.route.clone()), Route::Home);

    cx.simulate_keystrokes("cmd-[");
    cx.run_until_parked();
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Settings
    );

    // Now focus search_input and press EVERY single-key/arrow shortcut -> NONE may hijack input!
    focus_input(&search_input, cx);
    let (muted_before, fs_before, route_before, vol_locked) =
        app_state.read_with(&*cx, |s, _| {
            (
                s.player_snapshot.muted,
                s.is_fullscreen,
                s.route.clone(),
                s.player_snapshot.volume,
            )
        });

    cx.simulate_keystrokes("m f i j k l space / left right up down");
    cx.run_until_parked();

    let (muted_after, fs_after, route_after, vol_after) = app_state.read_with(&*cx, |s, _| {
        (
            s.player_snapshot.muted,
            s.is_fullscreen,
            s.route.clone(),
            s.player_snapshot.volume,
        )
    });

    assert_eq!(muted_after, muted_before, "m must not toggle mute while typing");
    assert_eq!(fs_after, fs_before, "f must not toggle fullscreen while typing");
    assert_eq!(route_after, route_before, "i must not switch route while typing");
    assert!(
        (vol_after - vol_locked).abs() < 0.001,
        "up/down must not alter volume while typing"
    );
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "mfijkl /"
    );
}

#[gpui::test]
fn settings_view_inputs_switches_theme_sponsorblock_and_persistence(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    app_state.update(cx, |s, cx| s.navigate(Route::Settings, cx));
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.route.clone()),
        Route::Settings
    );

    let custom = AppSettings {
        default_quality: StreamQuality::P720,
        default_volume: 0.75,
        default_speed: 1.5,
        sponsorblock_enabled: false,
        sponsorblock_categories: vec![SponsorCategory::Sponsor, SponsorCategory::Outro],
        auto_play_next: false,
        save_watch_history: true,
        subtitles_enabled: true,
        preferred_subtitle_lang: "en".to_owned(),
        dark_theme: false,
        yt_dlp_path: Some("/opt/homebrew/bin/yt-dlp".to_owned()),
        ..AppSettings::default()
    };

    cx.update(|window, cx| {
        app_state.update(cx, |s, cx| s.apply_settings(custom.clone(), window, cx));
    });
    redraw(cx);

    let (in_memory, persisted) = app_state.read_with(&*cx, |s, _| {
        (
            s.settings.clone(),
            s.storage
                .load_settings()
                .unwrap_or_else(|e| panic!("load_settings failed: {e}")),
        )
    });
    assert_eq!(in_memory, custom);
    assert_eq!(persisted, custom);

    // Toggle theme back to dark via toggle_theme and verify SQLite persistence
    cx.update(|window, cx| {
        app_state.update(cx, |s, cx| s.toggle_theme(window, cx));
    });
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| {
        s.settings.dark_theme
            && s.storage
                .load_settings()
                .is_ok_and(|st| st.dark_theme)
    }));

    // Verify typing shortcut letters inside SettingsView inputs is never hijacked
    let settings_view = root_view.read_with(&*cx, |v, _| v.settings_view.clone());
    let (yt_dlp_input, cookies_input) = settings_view.read_with(&*cx, |v, _| {
        (v.yt_dlp_input.clone(), v.cookies_file_input.clone())
    });

    focus_input(&yt_dlp_input, cx);
    cx.simulate_keystrokes("f i l m j k l m /");
    cx.run_until_parked();
    assert_eq!(
        yt_dlp_input.read_with(&*cx, |s, _| s.value().to_string()),
        "filmjklm/"
    );

    focus_input(&cookies_input, cx);
    cx.simulate_keystrokes("f i l m j k l m /");
    cx.run_until_parked();
    assert_eq!(
        cookies_input.read_with(&*cx, |s, _| s.value().to_string()),
        "filmjklm/"
    );

    // Confirm no shortcut leaked out of Settings inputs
    assert_eq!(
        app_state.read_with(&*cx, |s, _| (s.route.clone(), s.is_fullscreen, s.player_snapshot.muted)),
        (Route::Settings, false, false)
    );
}

fn require_bounds(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Bounds<gpui::Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("expected debug bounds for selector `{selector}`"))
}

fn assert_contained_horizontally(
    child_name: &str,
    child: gpui::Bounds<gpui::Pixels>,
    parent_name: &str,
    parent: gpui::Bounds<gpui::Pixels>,
) {
    let c_left = f32::from(child.left());
    let c_right = f32::from(child.right());
    let p_left = f32::from(parent.left());
    let p_right = f32::from(parent.right());
    assert!(
        c_left >= p_left - 1.0 && c_right <= p_right + 1.0,
        "`{child_name}` [{c_left:.1}..{c_right:.1}] overflows `{parent_name}` [{p_left:.1}..{p_right:.1}]"
    );
}

#[gpui::test]
fn layout_sidebar_items_are_strictly_left_aligned_and_centered_when_collapsed(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    cx.simulate_resize(gpui::size(gpui::px(1280.0), gpui::px(820.0)));

    // Populate badges on Subscriptions, Watch Later, and History so items have varying lengths + badges.
    let sample = MockCatalog::sample_video("dQw4w9WgXcQ", "Layout Test Video", "Channel One");
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.toggle_watch_later(&sample, cx);
            s.toggle_subscribe(
                ChannelId::new("UC_layout_001").unwrap_or_else(|e| panic!("{e}")),
                "Very Long Subscribed Channel Name That Should Truncate Cleanly".to_owned(),
                None,
                cx,
            );
            s.watch_history.push(rutube_core::WatchHistoryEntry {
                video_id: sample.id.clone(),
                title: sample.title.clone(),
                channel_name: sample.channel_name.clone(),
                channel_id: sample.channel_id.clone(),
                thumbnail_url: sample.thumbnail_url.clone(),
                duration_secs: sample.duration_secs,
                resume_secs: 42.0,
                watched_at: 1_700_000_000,
            });
            cx.notify();
        });
    });
    redraw(cx);

    let sidebar = require_bounds(cx, "sidebar");
    let icon_selectors = [
        "nav-home-icon",
        "nav-subs-icon",
        "nav-watch-later-icon",
        "nav-history-icon",
        "nav-settings-icon",
    ];
    let label_selectors = [
        "nav-home-label",
        "nav-subs-label",
        "nav-watch-later-label",
        "nav-history-label",
        "nav-settings-label",
    ];

    let first_icon = require_bounds(cx, icon_selectors[0]);
    let first_label = require_bounds(cx, label_selectors[0]);
    assert!(
        f32::from(first_icon.left()) < f32::from(sidebar.left()) + 32.0,
        "expanded sidebar icons should sit near the left edge, got x={}",
        f32::from(first_icon.left())
    );

    for (icon_sel, label_sel) in icon_selectors.iter().zip(label_selectors.iter()) {
        let icon_b = require_bounds(cx, icon_sel);
        let label_b = require_bounds(cx, label_sel);
        assert_contained_horizontally(icon_sel, icon_b, "sidebar", sidebar);
        assert_contained_horizontally(label_sel, label_b, "sidebar", sidebar);
        assert!(
            (f32::from(icon_b.left()) - f32::from(first_icon.left())).abs() < 0.5,
            "`{icon_sel}` left x={} misaligned with `{}` left x={}",
            f32::from(icon_b.left()),
            icon_selectors[0],
            f32::from(first_icon.left())
        );
        assert!(
            (f32::from(label_b.left()) - f32::from(first_label.left())).abs() < 0.5,
            "`{label_sel}` left x={} misaligned with `{}` left x={}",
            f32::from(label_b.left()),
            label_selectors[0],
            f32::from(first_label.left())
        );
    }

    // Collapse sidebar and verify icons are centered within the 64px rail.
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.sidebar_collapsed = true;
            cx.notify();
        });
    });
    redraw(cx);

    let collapsed_sidebar = require_bounds(cx, "sidebar");
    let expected_center_x = f32::from(collapsed_sidebar.center().x);
    for icon_sel in icon_selectors {
        let icon_b = require_bounds(cx, icon_sel);
        let icon_center_x = f32::from(icon_b.center().x);
        assert!(
            (icon_center_x - expected_center_x).abs() < 1.5,
            "collapsed `{icon_sel}` center x={icon_center_x:.1} not centered in sidebar center x={expected_center_x:.1}"
        );
    }
}

#[gpui::test]
fn layout_settings_screen_has_zero_horizontal_overflow_across_window_sizes(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| s.navigate(Route::Settings, cx));
    });

    for (w, h) in [(900.0_f32, 700.0_f32), (1280.0, 820.0), (1600.0, 1000.0)] {
        cx.simulate_resize(gpui::size(gpui::px(w), gpui::px(h)));
        redraw(cx);

        let scroll = require_bounds(cx, "settings-scroll");
        let container = require_bounds(cx, "settings-container");
        let account_card = require_bounds(cx, "settings-account-card");
        let window_card = require_bounds(cx, "settings-window-card");
        let sb_card = require_bounds(cx, "settings-sb-card");
        let banner = require_bounds(cx, "settings-adfree-banner");
        let banner_text = require_bounds(cx, "settings-adfree-text");
        let banner_desc = require_bounds(cx, "settings-adfree-desc");
        let shortcuts_card = require_bounds(cx, "settings-shortcuts-card");

        assert_contained_horizontally("settings-container", container, "settings-scroll", scroll);
        assert_contained_horizontally(
            "settings-account-card",
            account_card,
            "settings-container",
            container,
        );
        assert_contained_horizontally(
            "settings-window-card",
            window_card,
            "settings-container",
            container,
        );
        assert_contained_horizontally("settings-sb-card", sb_card, "settings-container", container);
        assert_contained_horizontally(
            "settings-adfree-banner",
            banner,
            "settings-sb-card",
            sb_card,
        );
        assert_contained_horizontally(
            "settings-adfree-text",
            banner_text,
            "settings-adfree-banner",
            banner,
        );
        assert_contained_horizontally(
            "settings-adfree-desc",
            banner_desc,
            "settings-adfree-banner",
            banner,
        );
        if w <= 950.0 {
            assert!(
                f32::from(banner_desc.size.height) >= 30.0,
                "expected long ad-free banner description to wrap onto multiple lines at width {w}, got height={}",
                f32::from(banner_desc.size.height)
            );
        }
        assert_contained_horizontally(
            "settings-shortcuts-card",
            shortcuts_card,
            "settings-container",
            container,
        );
    }
}

#[gpui::test]
fn layout_top_bar_mini_player_and_browse_screens_never_overflow(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let long_video = MockCatalog::sample_video(
        "dQw4w9WgXcQ",
        "An Extraordinarily Long YouTube Video Title Designed To Stress Test Line Clamping Truncation And Mini Player Flex Containment Across Every Screen",
        "Extremely Long Channel Name For Truncation Testing",
    );

    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.home_error = Some(
                "Very long diagnostic error message from InnerTube / yt-dlp explaining connection retry details that must wrap cleanly inside the error banner without pushing the retry button off screen."
                    .to_owned(),
            );
            s.toggle_watch_later(&long_video, cx);
            s.watch_history.push(rutube_core::WatchHistoryEntry {
                video_id: long_video.id.clone(),
                title: long_video.title.clone(),
                channel_name: long_video.channel_name.clone(),
                channel_id: long_video.channel_id.clone(),
                thumbnail_url: long_video.thumbnail_url.clone(),
                duration_secs: long_video.duration_secs,
                resume_secs: 120.0,
                watched_at: 1_700_000_000,
            });
            s.open_video(long_video.id.clone(), Some(long_video.clone()), cx);
        });
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| w.resolved.is_some())
        })
    }));

    let routes = [
        (Route::Home, "home-scroll"),
        (Route::Search, "search-scroll"),
        (Route::Subscriptions, "subscriptions-scroll"),
        (
            Route::Channel(ChannelId::new("UC_test_channel_001").unwrap_or_else(|e| panic!("{e}"))),
            "channel-scroll",
        ),
        (Route::WatchLater, "watch-later-scroll"),
        (Route::History, "history-scroll"),
    ];

    for (w, h) in [(900.0_f32, 700.0_f32), (1280.0, 820.0)] {
        cx.simulate_resize(gpui::size(gpui::px(w), gpui::px(h)));
        for (route, scroll_sel) in &routes {
            cx.update(|_, cx| {
                app_state.update(cx, |s, cx| {
                    if let Route::Channel(cid) = route {
                        s.open_channel(cid.clone(), cx);
                    } else {
                        s.navigate(route.clone(), cx);
                    }
                });
            });
            redraw(cx);

            let top_bar = require_bounds(cx, "top-bar");
            let top_left = require_bounds(cx, "top-bar-left");
            let top_search = require_bounds(cx, "top-bar-search");
            let top_right = require_bounds(cx, "top-bar-right");
            assert_contained_horizontally("top-bar-left", top_left, "top-bar", top_bar);
            assert_contained_horizontally("top-bar-search", top_search, "top-bar", top_bar);
            assert_contained_horizontally("top-bar-right", top_right, "top-bar", top_bar);
            assert!(
                f32::from(top_left.right()) <= f32::from(top_search.left()) + 1.0,
                "top-bar-left overlaps top-bar-search at width {w}"
            );
            assert!(
                f32::from(top_search.right()) <= f32::from(top_right.left()) + 1.0,
                "top-bar-search overlaps top-bar-right at width {w}"
            );

            let mini = require_bounds(cx, "mini-player");
            let mini_actions = require_bounds(cx, "mini-player-actions");
            assert_contained_horizontally("mini-player-actions", mini_actions, "mini-player", mini);

            let scroll = require_bounds(cx, scroll_sel);
            if *route == Route::Home {
                let err_banner = require_bounds(cx, "browse-error-banner");
                let err_msg = require_bounds(cx, "browse-error-message");
                assert_contained_horizontally("browse-error-banner", err_banner, scroll_sel, scroll);
                assert_contained_horizontally(
                    "browse-error-message",
                    err_msg,
                    "browse-error-banner",
                    err_banner,
                );
            }
        }
    }
}

#[gpui::test]
fn layout_watch_screen_responsive_bounds_across_normal_theater_and_narrow(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| s.open_video(vid.clone(), None, cx));
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| w.details.is_some())
        })
    }));

    // 1. Default wide desktop (1400x860): side-by-side layout with zero horizontal overflow.
    cx.simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(860.0)));
    redraw(cx);
    let scroll = require_bounds(cx, "watch-scroll");
    let primary = require_bounds(cx, "watch-primary");
    let controls = require_bounds(cx, "watch-controls");
    let metadata = require_bounds(cx, "watch-metadata");
    let description = require_bounds(cx, "watch-description");
    let related = require_bounds(cx, "watch-related");

    assert_contained_horizontally("watch-primary", primary, "watch-scroll", scroll);
    assert_contained_horizontally("watch-controls", controls, "watch-primary", primary);
    assert_contained_horizontally("watch-metadata", metadata, "watch-primary", primary);
    assert_contained_horizontally("watch-description", description, "watch-primary", primary);
    assert_contained_horizontally("watch-related", related, "watch-scroll", scroll);
    assert!(
        f32::from(related.left()) >= f32::from(primary.right()) - 1.0,
        "wide Watch screen should place Up Next beside primary column"
    );
    let first_related_card = require_bounds(cx, "related-card-0");
    assert!(
        f32::from(first_related_card.size.height) >= 84.0,
        "Up Next cards must never squish vertically inside scrollable sidebar (got {:.1}px)",
        f32::from(first_related_card.size.height)
    );

    // 2. Narrow window (900x700): responsive stacking places Up Next below primary column.
    cx.simulate_resize(gpui::size(gpui::px(900.0), gpui::px(700.0)));
    redraw(cx);
    let narrow_scroll = require_bounds(cx, "watch-scroll");
    let narrow_primary = require_bounds(cx, "watch-primary");
    let narrow_controls = require_bounds(cx, "watch-controls");
    let narrow_related = require_bounds(cx, "watch-related");
    assert_contained_horizontally("watch-primary", narrow_primary, "watch-scroll", narrow_scroll);
    assert_contained_horizontally(
        "watch-controls",
        narrow_controls,
        "watch-primary",
        narrow_primary,
    );
    assert_contained_horizontally("watch-related", narrow_related, "watch-scroll", narrow_scroll);
    assert!(
        f32::from(narrow_related.top()) >= f32::from(narrow_primary.bottom()) - 1.0,
        "narrow Watch screen should stack Up Next below primary column"
    );

    // 3. Theater mode at 1400x860: stacks Up Next below full-width primary column.
    cx.simulate_resize(gpui::size(gpui::px(1400.0), gpui::px(860.0)));
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            if let Some(w) = &mut s.watch {
                w.theater_mode = true;
            }
            cx.notify();
        });
    });
    redraw(cx);
    let theater_primary = require_bounds(cx, "watch-primary");
    let theater_related = require_bounds(cx, "watch-related");
    assert!(
        f32::from(theater_related.top()) >= f32::from(theater_primary.bottom()) - 1.0,
        "theater mode should stack Up Next below primary column"
    );
}

#[gpui::test]
fn tv_youtube_sync_and_optional_cookies_lifecycle(cx: &mut TestAppContext) {
    let MountedTestApp {
        app_state,
        catalog,
        cx,
        ..
    } = mount_test_app(cx);

    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.auth_status_label()),
        "Sign in"
    );

    // 1. Activate TV OAuth session and optional cookies.txt for age-restricted playback.
    let tmp_cookie = tempfile::NamedTempFile::new().unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        tmp_cookie.path(),
        ".youtube.com\tTRUE\t/\tTRUE\t2147483647\tSAPISID\thybrid_sapisid_val\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let cookie_path_str = tmp_cookie.path().to_string_lossy().into_owned();

    // Pre-add a local-only subscription while signed out to verify Sign Out preserves it.
    let local_cid = ChannelId::new("UC_local_anonymous_01").unwrap_or_else(|e| panic!("{e}"));
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.toggle_subscribe(local_cid.clone(), "Local Anonymous".to_owned(), None, cx);
        });
    });

    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            *s.tv_bearer_token.write() = Some("ya29.test_tv_token".to_owned());
            s.tv_oauth_session = Some(TvOAuthSession {
                access_token: "ya29.test_tv_token".to_owned(),
                refresh_token: Some("1//test_tv_refresh".to_owned()),
                expires_at_unix: i64::MAX / 2,
                client_id: "mock-cid".to_owned(),
                client_secret: "mock-csec".to_owned(),
            });
            s.apply_cookies_file(&cookie_path_str, cx);
            s.sync_youtube_account(cx);
        });
    });

    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.account_profile.is_some()
                && s.subscribed_ids.contains("UC_synced_ch_01")
                && s.cookies_file_loaded
        })
    }));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.auth_status_label()),
        "TV User"
    );

    // 2. Verify 2-way subscription mirroring and video liking hit authenticated InnerTube catalog.
    let new_cid = ChannelId::new("UC_new_2way_sub01").unwrap_or_else(|e| panic!("{e}"));
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.toggle_subscribe(new_cid.clone(), "New Channel".to_owned(), None, cx);
            s.open_video(vid.clone(), None, cx);
            s.rate_current_video(VideoRating::Like, cx);
        });
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        catalog.tv_subscribes.load(Ordering::SeqCst) == 1
            && catalog.tv_ratings.load(Ordering::SeqCst) == 1
            && app_state.read_with(&*cx, |s, _| s.liked_video_ids.contains("dQw4w9WgXcQ"))
    }));

    // Unsubscribe mirrors back to YouTube too.
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.toggle_subscribe(new_cid.clone(), "New Channel".to_owned(), None, cx);
        });
    });
    assert!(wait_for(cx, Duration::from_secs(3), |_| {
        catalog.tv_unsubscribes.load(Ordering::SeqCst) == 1
    }));

    // 3. Clear optional cookies.txt and sign out -> returns cleanly to signed-out state,
    // clearing YouTube-synced subscriptions/feed while preserving local-only subscriptions.
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.clear_cookies_file(cx);
            s.disconnect_tv_login(cx);
        });
    });
    redraw(cx);
    assert_eq!(
        app_state.read_with(&*cx, |s, _| (
            s.is_tv_signed_in(),
            s.cookies_file_loaded,
            s.auth_status_label(),
            s.subscribed_ids.contains("UC_synced_ch_01"),
            s.subscribed_ids.contains("UC_local_anonymous_01"),
            s.subscriptions_feed.is_empty(),
        )),
        (false, false, "Sign in".to_owned(), false, true, true)
    );
}

#[gpui::test]
fn floating_pip_view_layout_shortcut_and_background_settings(cx: &mut TestAppContext) {
    let pip_toggles = Arc::new(AtomicUsize::new(0));
    let pip_toggles_hook = Arc::clone(&pip_toggles);

    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    // Register PiP toggle hook and open a video so `p` shortcut triggers PiP.
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    cx.update(|_, cx| {
        app_state.update(cx, |s, cx| {
            s.on_toggle_pip = Some(Arc::new(move |_| {
                pip_toggles_hook.fetch_add(1, Ordering::SeqCst);
            }));
            s.open_video(vid.clone(), None, cx);
        });
    });
    redraw(cx);

    // Focus root view (non-input) and press `p` -> triggers TogglePip.
    cx.update(|window, cx| {
        let fh = root_view.read(cx).focus_handle(cx);
        window.focus(&fh, cx);
    });
    cx.simulate_keystrokes("p");
    cx.run_until_parked();
    assert_eq!(pip_toggles.load(Ordering::SeqCst), 1);

    // Focusing search input and typing `p` must NEVER trigger PiP.
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());
    focus_input(&search_input, cx);
    cx.simulate_keystrokes("p i p");
    cx.run_until_parked();
    assert_eq!(pip_toggles.load(Ordering::SeqCst), 1);
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "pip"
    );

    // Verify Run in Background and Auto-PiP settings persist cleanly to SQLite.
    cx.update(|window, cx| {
        app_state.update(cx, |s, cx| {
            let mut updated = s.settings.clone();
            updated.run_in_background = true;
            updated.auto_pip_on_close = true;
            s.apply_settings(updated, window, cx);
        });
    });
    let persisted = app_state.read_with(&*cx, |s, _| {
        s.storage
            .load_settings()
            .unwrap_or_else(|e| panic!("load_settings failed: {e}"))
    });
    assert!(persisted.run_in_background);
    assert!(persisted.auto_pip_on_close);

    // Verify PipWindowView renders cleanly with zero overflow at compact 360x240 PiP size.
    let state_for_pip = app_state.clone();
    let (_, pip_cx) = cx.add_window_view(|window, cx| {
        let pip_view = cx.new(|cx| PipWindowView::new(state_for_pip, window, cx));
        Root::new(pip_view, window, cx)
    });
    pip_cx.simulate_resize(gpui::size(gpui::px(360.0), gpui::px(240.0)));
    redraw(pip_cx);
    let pip_win = require_bounds(pip_cx, "pip-window");
    let pip_ctrl = require_bounds(pip_cx, "pip-controls");
    assert_contained_horizontally("pip-controls", pip_ctrl, "pip-window", pip_win);
}

#[gpui::test]
fn video_frames_resume_when_reopening_window_after_pip_or_background_audio(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));

    app_state.update(cx, |s, cx| s.open_video(vid, None, cx));
    assert!(
        wait_for(cx, Duration::from_secs(5), |cx| {
            app_state.read_with(&*cx, |s, _| s.player.frame_generation() > 0)
        }),
        "expected initial video frames before entering background mode"
    );

    // Pause video output (simulating closing all windows to background audio).
    app_state.read_with(&*cx, |s, _| {
        s.player.set_video_output_enabled(false);
    });
    std::thread::sleep(Duration::from_millis(80));
    let paused_gen = app_state.read_with(&*cx, |s, _| s.player.frame_generation());

    // Mounting a fresh PipWindowView / VideoViewport must re-enable video output and
    // resume live frames immediately rather than staying audio-only.
    let state_for_pip = app_state.clone();
    let (_, pip_cx) = cx.add_window_view(|window, cx| {
        let pip_view = cx.new(|cx| PipWindowView::new(state_for_pip, window, cx));
        Root::new(pip_view, window, cx)
    });
    redraw(pip_cx);

    assert!(
        wait_for(pip_cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| s.player.frame_generation() > paused_gen)
        }),
        "expected video frames to resume immediately when reopening a window viewport"
    );
}

#[gpui::test]
fn watch_history_pause_resume_and_preserves_resume_position(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);
    let vid1 = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    let vid2 = VideoId::parse("jNQXAC9IVRw").unwrap_or_else(|e| panic!("{e}"));

    // 1. Pause watch history, open a video -> nothing recorded while paused.
    app_state.update(cx, |s, cx| s.set_save_watch_history(false, cx));
    app_state.update(cx, |s, cx| s.open_video(vid1.clone(), None, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| !w.loading_details)
        })
    }));
    assert!(app_state.read_with(&*cx, |s, _| s.watch_history.is_empty()));

    // History view renders cleanly in paused empty state.
    app_state.update(cx, |s, cx| s.navigate(Route::History, cx));
    redraw(cx);

    // 2. Re-enable watch history -> active video is immediately recorded & persisted.
    app_state.update(cx, |s, cx| s.set_save_watch_history(true, cx));
    redraw(cx);
    let history_ids: Vec<String> = app_state.read_with(&*cx, |s, _| {
        s.watch_history
            .iter()
            .map(|e| e.video_id.as_str().to_owned())
            .collect()
    });
    assert_eq!(history_ids, vec!["dQw4w9WgXcQ"]);

    // 3. Reopening a video with saved resume progress must not overwrite it with 0.0.
    app_state.read_with(&*cx, |s, _| {
        s.storage
            .update_resume_position(&vid1, 145.0)
            .unwrap_or_else(|e| panic!("update_resume_position failed: {e}"));
    });
    app_state.update(cx, |s, cx| s.open_video(vid1.clone(), None, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| !w.loading_details)
        })
    }));
    let saved_resume = app_state.read_with(&*cx, |s, _| {
        s.storage
            .get_resume_position(&vid1)
            .unwrap_or_else(|e| panic!("get_resume_position failed: {e}"))
            .unwrap_or(0.0)
    });
    assert!((saved_resume - 145.0).abs() < 0.01);

    // 4. Opening a second video flushes vid1's resume position and resets vid2 (no cross-video leak).
    app_state.update(cx, |s, _| s.player_snapshot.position_secs = 220.0);
    app_state.update(cx, |s, cx| s.open_video(vid2.clone(), None, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| !w.loading_details)
        })
    }));
    let vid1_flushed_resume = app_state.read_with(&*cx, |s, _| {
        s.storage
            .get_resume_position(&vid1)
            .unwrap_or_else(|e| panic!("get_resume_position failed: {e}"))
            .unwrap_or(0.0)
    });
    assert!((vid1_flushed_resume - 220.0).abs() < 0.01);
    let vid2_resume = app_state.read_with(&*cx, |s, _| {
        s.storage
            .get_resume_position(&vid2)
            .unwrap_or_else(|e| panic!("get_resume_position failed: {e}"))
            .unwrap_or(-1.0)
    });
    assert!(vid2_resume.abs() < 0.01);

    // 4b. Closing the player flushes the active video's resume position immediately.
    app_state.update(cx, |s, _| s.player_snapshot.position_secs = 64.0);
    app_state.update(cx, AppState::close_player);
    let vid2_closed_resume = app_state.read_with(&*cx, |s, _| {
        s.storage
            .get_resume_position(&vid2)
            .unwrap_or_else(|e| panic!("get_resume_position failed: {e}"))
            .unwrap_or(0.0)
    });
    assert!((vid2_closed_resume - 64.0).abs() < 0.01);

    // 5. Pausing history while entries exist displays the paused banner on History page.
    app_state.update(cx, |s, cx| {
        s.set_save_watch_history(false, cx);
        s.navigate(Route::History, cx);
    });
    redraw(cx);
    let banner = require_bounds(cx, "history-paused-banner");
    assert!(f32::from(banner.size.height) >= 40.0);
}

#[gpui::test]
fn settings_cookies_file_picker_updates_input_and_connects_session(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let cookie_path = dir.path().join("youtube_cookies.txt");
    let netscape = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t2147483647\tSAPISID\ttest_sapisid_value/abc
.youtube.com\tTRUE\t/\tTRUE\t2147483647\tSID\ttest_sid_value
";
    std::fs::write(&cookie_path, netscape).unwrap_or_else(|e| panic!("write cookies: {e}"));

    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    let settings_view = root_view.read_with(&*cx, |v, _| v.settings_view.clone());
    app_state.update(cx, |s, cx| s.navigate(Route::Settings, cx));
    redraw(cx);

    let expected_path = cookie_path.clone();
    cx.update(|window, cx| {
        settings_view.update(cx, |v, cx| v.browse_cookies_file(window, cx));
    });
    cx.simulate_path_prompt_response(move |opts| {
        assert!(opts.files && !opts.directories && !opts.multiple);
        Some(vec![expected_path])
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| s.cookies_file_loaded)
    }));

    let adv_cookies = require_bounds(cx, "settings-advanced-cookies");
    assert!(f32::from(adv_cookies.size.height) >= 60.0);

    let expected_str = cookie_path.to_string_lossy().into_owned();
    let input_val = settings_view.read_with(&*cx, |v, cx| {
        v.cookies_file_input.read(cx).value().to_string()
    });
    assert_eq!(input_val, expected_str);
    let persisted = app_state.read_with(&*cx, |s, _| {
        s.storage
            .load_settings()
            .unwrap_or_else(|e| panic!("load_settings: {e}"))
    });
    assert_eq!(persisted.cookie_browser, CookieBrowser::CustomFile);
    assert_eq!(persisted.cookies_file_path.as_deref(), Some(expected_str.as_str()));
}

#[gpui::test]
fn watch_download_flow_updates_progress_completes_and_persists_folder(cx: &mut TestAppContext) {
    let dl_dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    let MountedTestApp {
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    let target_dir = dl_dir.path().to_path_buf();
    app_state.update(cx, |s, cx| {
        s.set_download_dir(&target_dir, cx);
        s.open_video(vid.clone(), None, cx);
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            s.watch.as_ref().is_some_and(|w| !w.loading_details)
        })
    }));

    // Verify custom folder persisted in SQLite settings.
    let persisted_dir = app_state.read_with(&*cx, |s, _| {
        s.storage
            .load_settings()
            .unwrap_or_else(|e| panic!("load_settings: {e}"))
            .download_dir
    });
    assert_eq!(
        persisted_dir.as_deref(),
        Some(target_dir.to_string_lossy().as_ref())
    );

    // Trigger 720p download and wait for completion.
    app_state.update(cx, |s, cx| {
        s.start_download(
            vid.clone(),
            "Detailed Test Video".to_owned(),
            DownloadMode::Video720p,
            cx,
        );
    });
    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.active_download
                    .as_ref()
                    .is_some_and(|d| matches!(d.status, DownloadStatus::Completed(_)))
            })
        }),
        "download should complete cleanly"
    );

    let saved_path = app_state
        .read_with(&*cx, |s, _| match s.active_download.as_ref().map(|d| &d.status) {
            Some(DownloadStatus::Completed(p)) => Some(p.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected completed path"));
    assert!(saved_path.starts_with(&target_dir));
    assert!(saved_path.is_file());

    // Render WatchView with completed download status bar and verify bounds stay inside viewport.
    redraw(cx);
    let status_bounds = require_bounds(cx, "watch-download-status");
    let primary_bounds = require_bounds(cx, "watch-primary");
    assert!(
        f32::from(status_bounds.right()) <= f32::from(primary_bounds.right()) + 1.0,
        "download status bar must not overflow watch primary column"
    );

    // Dismissing clears the status bar.
    app_state.update(cx, AppState::dismiss_download);
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| s.active_download.is_none()));
}

#[gpui::test]
fn home_shows_personalized_status_when_tv_signed_in(cx: &mut TestAppContext) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);

    assert!(!app_state.read_with(&*cx, |s, _| s.is_personalized_home_active()));

    app_state.update(cx, |s, cx| {
        s.tv_oauth_session = Some(TvOAuthSession {
            access_token: "ya29.home-test".to_owned(),
            refresh_token: Some("1//home-test".to_owned()),
            expires_at_unix: i64::MAX / 2,
            client_id: "cid".to_owned(),
            client_secret: "csec".to_owned(),
        });
        s.account_profile = Some(YouTubeAccountProfile {
            channel_id: None,
            display_name: "Amber".to_owned(),
            handle: Some("@amber".to_owned()),
            avatar_url: None,
        });
        s.navigate(Route::Home, cx);
    });
    redraw(cx);

    assert!(app_state.read_with(&*cx, |s, _| {
        s.is_personalized_home_active() && s.auth_status_label() == "Amber"
    }));
}

#[gpui::test]
fn home_pagination_topic_chips_and_fluid_grid_scale_cleanly(cx: &mut TestAppContext) {
    let MountedTestApp {
        app_state,
        cx,
        ..
    } = mount_test_app(cx);

    app_state.update(cx, AppState::load_home);
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.home_loading && s.home_videos.len() == 2 && !s.home_chips.is_empty()
        })
    }));
    redraw(cx);

    let chips_bounds = require_bounds(cx, "home-topic-chips");
    assert!(f32::from(chips_bounds.size.height) >= 18.0);
    let grid_bounds = require_bounds(cx, "home-video-grid");
    let header_bounds = require_bounds(cx, "home-header");
    assert!(
        (f32::from(grid_bounds.size.width) - f32::from(header_bounds.size.width)).abs() <= 2.0,
        "fluid video grid must span full available width with no right-side gap"
    );

    // Populate 6 videos (2 full rows at default window width) and verify full card height,
    // 16:9 thumbnail height, edge-to-edge width, and strictly non-overlapping rows!
    app_state.update(cx, |s, cx| {
        s.home_videos = (0..6)
            .map(|i| {
                MockCatalog::sample_video(
                    &format!("vidRowTest{i}"),
                    &format!("Fluid Grid Multi-Row Test Video #{i} With Long Title"),
                    "Test Creator",
                )
            })
            .collect();
        cx.notify();
    });
    redraw(cx);

    let thumb0 = require_bounds(cx, "home-thumb-0");
    let card0 = require_bounds(cx, "home-card-0");
    let card1 = require_bounds(cx, "home-card-1");
    assert!(
        f32::from(thumb0.size.width) >= 260.0 && f32::from(thumb0.size.height) >= 145.0,
        "thumbnail must have full 16:9 height, got {:?}",
        thumb0.size
    );
    assert!(
        f32::from(card0.size.height) >= f32::from(thumb0.size.height) + 50.0,
        "video card must never collapse vertically: card={:?} thumb={:?}",
        card0.size,
        thumb0.size
    );
    assert!(
        (f32::from(card0.origin.y) - f32::from(card1.origin.y)).abs() <= 1.0,
        "cards in row 0 must align on the same top baseline"
    );
    // Find first card wrapped to row 1 and verify it sits strictly below row 0 without overlap.
    let card_sels = [
        "home-card-0",
        "home-card-1",
        "home-card-2",
        "home-card-3",
        "home-card-4",
        "home-card-5",
    ];
    let all_cards: Vec<_> = card_sels.iter().map(|sel| require_bounds(cx, sel)).collect();
    let row1_card = all_cards
        .iter()
        .skip(1)
        .copied()
        .find(|b| f32::from(b.origin.y) > f32::from(card0.origin.y) + 10.0)
        .unwrap_or_else(|| panic!("expected at least 2 rows for 6 videos"));
    assert!(
        f32::from(row1_card.origin.y) >= f32::from(card0.bottom()) + 16.0,
        "row 1 (y={}) must sit cleanly below row 0 (bottom={}) with zero overlap!",
        f32::from(row1_card.origin.y),
        f32::from(card0.bottom())
    );
    // Rightmost card in row 0 must reach the right edge of the header (zero dead right gutter).
    let row0_right = all_cards
        .iter()
        .filter(|b| (f32::from(b.origin.y) - f32::from(card0.origin.y)).abs() <= 1.0)
        .map(|b| f32::from(b.right()))
        .fold(0.0_f32, f32::max);
    assert!(
        (row0_right - f32::from(header_bounds.right())).abs() <= 3.0,
        "row 0 right edge ({row0_right}) must align with header right edge ({})",
        f32::from(header_bounds.right())
    );

    // Reload initial Home and test page 2 continuation + topic chips.
    app_state.update(cx, AppState::load_home);
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| !s.home_loading && s.home_videos.len() == 2)
    }));

    // Load page 2 of Home feed and verify deduplication + cleared continuation.
    app_state.update(cx, AppState::load_more_home);
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| !s.home_loading_more && s.home_videos.len() == 3)
    }));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.home_continuation.clone()),
        None
    );

    // Selecting a personalized topic chip filters Home feed to that topic.
    app_state.update(cx, |s, cx| {
        s.select_home_chip("Rust".to_owned(), Some("chip-rust".to_owned()), cx);
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.home_loading
                && s.home_videos.len() == 1
                && s.home_videos[0].title == "Rust Async Internals"
        })
    }));
    redraw(cx);
}

#[gpui::test]
fn search_suggestions_appear_navigate_with_keys_and_submit(cx: &mut TestAppContext) {
    let MountedTestApp {
        root_view,
        app_state,
        cx,
        ..
    } = mount_test_app(cx);
    let search_input = root_view.read_with(&*cx, |v, _| v.search_input.clone());

    focus_input(&search_input, cx);
    cx.simulate_keystrokes("r u s t");
    cx.run_until_parked();

    assert!(
        wait_for(cx, Duration::from_secs(3), |cx| {
            app_state.read_with(&*cx, |s, _| {
                s.search_suggestions_open && s.search_suggestions.len() == 3
            })
        }),
        "debounced search suggestions should populate after typing"
    );
    redraw(cx);
    let dropdown = require_bounds(cx, "search-suggestions-dropdown");
    assert!(f32::from(dropdown.size.height) >= 60.0);

    // Navigate to first suggestion and submit with Enter.
    app_state.update(cx, |s, cx| s.move_suggestion_selection(1, cx));
    assert_eq!(
        app_state.read_with(&*cx, |s, _| s.selected_suggestion().as_deref().map(str::to_owned)),
        Some("rust tutorial".to_owned())
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.search_suggestions_open
                && s.route == Route::Search
                && s.search_query == "rust tutorial"
        })
    }));
    assert_eq!(
        search_input.read_with(&*cx, |s, _| s.value().to_string()),
        "rust tutorial"
    );
}

#[gpui::test]
fn tv_device_code_login_ui_and_authenticated_actions(cx: &mut TestAppContext) {
    let MountedTestApp {
        app_state,
        cx,
        catalog,
        ..
    } = mount_test_app(cx);

    app_state.update(cx, |s, cx| s.navigate(Route::Settings, cx));
    redraw(cx);

    let tv_card = require_bounds(cx, "settings-tv-card");
    assert!(f32::from(tv_card.size.height) >= 80.0);

    // Simulate an active device code challenge and verify the code box renders cleanly inside the card.
    app_state.update(cx, |s, cx| {
        s.tv_login_in_progress = true;
        s.tv_device_challenge = Some(DeviceLoginChallenge {
            user_code: "ABCD-EFGH".to_owned(),
            verification_url: "https://www.google.com/device".to_owned(),
            device_code: "mock-device-code".to_owned(),
            expires_in_secs: 1800,
            interval_secs: 5,
            client_id: "mock-cid".to_owned(),
            client_secret: "mock-csec".to_owned(),
        });
        cx.notify();
    });
    redraw(cx);

    let code_box = require_bounds(cx, "settings-tv-code-box");
    let qr_box = require_bounds(cx, "settings-tv-qr");
    let code_text = require_bounds(cx, "settings-tv-user-code");
    assert!(f32::from(code_box.size.height) >= 148.0);
    assert!((f32::from(qr_box.size.width) - 148.0).abs() <= 1.0);
    assert!((f32::from(qr_box.size.height) - 148.0).abs() <= 1.0);
    assert_contained_horizontally("settings-tv-qr", qr_box, "settings-tv-code-box", code_box);
    assert!(f32::from(code_text.size.width) >= 60.0);

    // Cancelling clears challenge and busy state.
    app_state.update(cx, AppState::cancel_tv_device_login);
    redraw(cx);
    assert!(app_state.read_with(&*cx, |s, _| {
        !s.tv_login_in_progress && s.tv_device_challenge.is_none()
    }));

    // Simulate completed TV OAuth sign-in and verify personalized Home, profile sync, like, and subscribe.
    app_state.update(cx, |s, cx| {
        *s.tv_bearer_token.write() = Some("ya29.mock-tv".to_owned());
        s.tv_oauth_session = Some(TvOAuthSession {
            access_token: "ya29.mock-tv".to_owned(),
            refresh_token: Some("1//mock-tv-refresh".to_owned()),
            expires_at_unix: i64::MAX / 2,
            client_id: "mock-cid".to_owned(),
            client_secret: "mock-csec".to_owned(),
        });
        s.sync_youtube_account(cx);
    });
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.sync_in_progress
                && s.account_profile
                    .as_ref()
                    .is_some_and(|p| p.display_name == "TV User")
        })
    }));
    assert!(app_state.read_with(&*cx, |s, _| {
        s.is_tv_signed_in()
            && s.is_personalized_home_active()
            && s.auth_status_label() == "TV User"
    }));

    // Like & subscribe should route through authenticated InnerTube catalog when TV signed in.
    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    app_state.update(cx, |s, cx| s.open_video(vid, None, cx));
    app_state.update(cx, |s, cx| s.rate_current_video(VideoRating::Like, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |_| {
        catalog.tv_ratings.load(Ordering::SeqCst) == 1
    }));

    let cid = ChannelId::new("UC_tv_sub_test_01").unwrap_or_else(|e| panic!("{e}"));
    app_state.update(cx, |s, cx| {
        s.toggle_subscribe(cid, "TV Channel".to_owned(), None, cx);
    });
    assert!(wait_for(cx, Duration::from_secs(3), |_| {
        catalog.tv_subscribes.load(Ordering::SeqCst) == 1
    }));
}

#[gpui::test]
fn subscriptions_reserves_image_cache_for_both_avatars_and_feed_thumbnails(
    cx: &mut TestAppContext,
) {
    let MountedTestApp { app_state, cx, .. } = mount_test_app(cx);

    let subs: Vec<rutube_core::Subscription> = (0..50)
        .map(|i| rutube_core::Subscription {
            channel_id: ChannelId::new(format!("UC_sub_flicker_{i:02}"))
                .unwrap_or_else(|e| panic!("{e}")),
            channel_name: format!("Channel {i}"),
            avatar_url: Some(format!("https://example.com/avatar-{i}.jpg")),
            subscribed_at: 1_700_000_000 + i64::from(i),
        })
        .collect();

    let feed: Vec<VideoSummary> = (0..72)
        .map(|i| {
            let mut v = MockCatalog::sample_video(
                &format!("subvid{i:05}"),
                &format!("Subscribed Upload #{i}"),
                &format!("Channel {}", i % 50),
            );
            v.thumbnail_url = format!("https://example.com/sub-thumb-{i}.jpg");
            v
        })
        .collect();

    app_state.update(cx, |s, cx| {
        s.subscriptions = subs;
        s.subscriptions_feed = feed;
        s.navigate(Route::Subscriptions, cx);
    });
    redraw(cx);

    let capacity = app_state.read_with(&*cx, |s, _| s.images.cache_capacity());
    assert!(
        capacity >= 50 + 72,
        "Subscriptions must reserve cache capacity for all 50 channel avatars + 72 thumbnails, got {capacity}"
    );
}

#[gpui::test]
fn search_filters_and_channel_cards_render_and_requery_live(cx: &mut TestAppContext) {
    let MountedTestApp {
        app_state,
        catalog,
        cx,
        ..
    } = mount_test_app(cx);

    app_state.update(cx, |s, cx| s.submit_search("dr nho", cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.search_loading
                && s.search_page
                    .as_ref()
                    .is_some_and(|p| p.channels.len() == 1 && p.items.len() == 2)
        })
    }));
    redraw(cx);

    let scroll_bounds = require_bounds(cx, "search-scroll");
    let chips_bounds = require_bounds(cx, "search-filter-chips");
    let channel_cards_bounds = require_bounds(cx, "search-channel-cards");
    assert_contained_horizontally(
        "search-filter-chips",
        chips_bounds,
        "search-scroll",
        scroll_bounds,
    );
    assert_contained_horizontally(
        "search-channel-cards",
        channel_cards_bounds,
        "search-scroll",
        scroll_bounds,
    );

    // Switching to the Live filter re-queries with SearchFilter::Live and shows live results.
    app_state.update(cx, |s, cx| s.set_search_filter(SearchFilter::Live, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.search_loading
                && s.search_filter == SearchFilter::Live
                && s.search_page
                    .as_ref()
                    .is_some_and(|p| p.items.len() == 1 && p.items[0].is_live)
        })
    }));
    assert_eq!(*catalog.last_search_filter.read(), SearchFilter::Live);
}

#[gpui::test]
fn search_filter_error_clears_stale_page_and_retry_preserves_filter(cx: &mut TestAppContext) {
    let MountedTestApp {
        app_state,
        catalog,
        cx,
        ..
    } = mount_test_app(cx);

    app_state.update(cx, |s, cx| s.submit_search("dr nho", cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.search_loading && s.search_page.as_ref().is_some_and(|p| p.items.len() == 2)
        })
    }));

    // Fail the Live filter request: stale `All` results must be cleared, filter stays `Live`.
    catalog.fail_next_search.store(true, Ordering::SeqCst);
    app_state.update(cx, |s, cx| s.set_search_filter(SearchFilter::Live, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| !s.search_loading && s.search_error.is_some())
    }));
    app_state.read_with(&*cx, |s, _| {
        assert_eq!(s.search_filter, SearchFilter::Live);
        assert!(s.search_page.is_none(), "stale All results must not remain on Live error");
    });

    // Retrying via `retry_search` preserves the active `Live` filter and loads live results.
    app_state.update(cx, AppState::retry_search);
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| {
            !s.search_loading
                && s.search_error.is_none()
                && s.search_page
                    .as_ref()
                    .is_some_and(|p| p.items.len() == 1 && p.items[0].is_live)
        })
    }));
    assert_eq!(*catalog.last_search_filter.read(), SearchFilter::Live);

    // Clicking the already-loaded Live chip again must not trigger a duplicate search.
    let calls_before = catalog.search_calls.load(Ordering::SeqCst);
    app_state.update(cx, |s, cx| s.set_search_filter(SearchFilter::Live, cx));
    assert_eq!(catalog.search_calls.load(Ordering::SeqCst), calls_before);

    // Clicking the active chip after an error retries that same filter.
    catalog.fail_next_search.store(true, Ordering::SeqCst);
    app_state.update(cx, |s, cx| s.set_search_filter(SearchFilter::Today, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| !s.search_loading && s.search_error.is_some())
    }));
    app_state.update(cx, |s, cx| s.set_search_filter(SearchFilter::Today, cx));
    assert!(wait_for(cx, Duration::from_secs(3), |cx| {
        app_state.read_with(&*cx, |s, _| !s.search_loading && s.search_error.is_none())
    }));
    assert_eq!(*catalog.last_search_filter.read(), SearchFilter::Today);
}
