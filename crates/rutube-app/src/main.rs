use std::borrow::Cow;
use std::sync::Arc;

use gpui::{
    App, AppContext, AssetSource, Bounds, Entity, Result, SharedString, Size, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, px,
};
use gpui_component::Root;
use gpui_component::theme::{Theme, ThemeMode};
use gpui_kit_assets::{Assets as ComponentAssets, icon_assets};
use parking_lot::Mutex;
use rutube_app::actions;
use rutube_app::runtime::TokioBridge;
use rutube_app::state::{AppServices, AppState};
use rutube_app::views::RootAppView;
use rutube_app::views::pip::PipWindowView;
use rutube_core::VideoId;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Default)]
struct WindowHandles {
    main_window: Option<WindowHandle<Root>>,
    pip_window: Option<WindowHandle<Root>>,
    opening_main: bool,
    opening_pip: bool,
}

impl WindowHandles {
    const fn has_pending_window(&self) -> bool {
        self.opening_main || self.opening_pip
    }
}

type WindowRegistry = Arc<Mutex<WindowHandles>>;

fn save_resume_if_needed(app_state: &Entity<AppState>, cx: &mut App) {
    app_state.update(cx, |state, _| {
        state.flush_resume_position();
    });
}

fn spawn_root_window(
    window_options: WindowOptions,
    title: &'static str,
    build_content: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<Root> + 'static,
    on_result: impl FnOnce(Option<WindowHandle<Root>>, &mut gpui::AsyncApp) + 'static,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        match cx
            .open_window(window_options, move |window, cx| {
                window.set_window_title(title);
                build_content(window, cx)
            })
            .await
        {
            Ok(handle) => on_result(Some(handle), cx),
            Err(err) => {
                error!("Failed to open window `{title}`: {err}");
                on_result(None, cx);
            }
        }
    })
    .detach();
}

fn open_or_focus_main_window(
    app_state: Entity<AppState>,
    registry: WindowRegistry,
    cx: &mut App,
) {
    app_state.read(cx).player.set_video_output_enabled(true);
    let existing = registry.lock().main_window;
    if let Some(existing) = existing {
        cx.activate(true);
        if existing
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
        registry.lock().main_window = None;
    }

    {
        let mut handles = registry.lock();
        if handles.opening_main {
            return;
        }
        handles.opening_main = true;
    }

    let bounds = Bounds::centered(
        None,
        Size {
            width: px(1360.0),
            height: px(860.0),
        },
        cx,
    );

    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        focus: true,
        show: true,
        ..WindowOptions::default()
    };

    let state_for_open = app_state.clone();
    spawn_root_window(
        window_options,
        "RuTube — Ad-Free YouTube",
        move |window, cx| {
            let app_view = cx.new(|cx| RootAppView::new(app_state.clone(), window, cx));
            cx.new(|cx| Root::new(app_view, window, cx))
        },
        move |window_handle, cx| {
            {
                let mut handles = registry.lock();
                handles.opening_main = false;
                if let Some(handle) = window_handle {
                    handles.main_window = Some(handle);
                }
            }
            if let Some(window_handle) = window_handle {
                cx.update(|cx| {
                    state_for_open.read(cx).player.set_video_output_enabled(true);
                    cx.activate(true);
                });
                let _ = window_handle.update(cx, |_root, window, _cx| window.activate_window());
            }
        },
        cx,
    );
}

fn open_pip_window(app_state: Entity<AppState>, registry: WindowRegistry, cx: &mut App) {
    app_state.read(cx).player.set_video_output_enabled(true);
    let existing = registry.lock().pip_window;
    if let Some(existing) = existing {
        if existing
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
        registry.lock().pip_window = None;
    }

    {
        let mut handles = registry.lock();
        if handles.opening_pip {
            return;
        }
        handles.opening_pip = true;
    }

    let bounds = Bounds::centered(
        None,
        Size {
            width: px(460.0),
            height: px(300.0),
        },
        cx,
    );

    let window_options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        kind: WindowKind::Floating,
        window_min_size: Some(Size {
            width: px(320.0),
            height: px(220.0),
        }),
        is_resizable: true,
        is_minimizable: false,
        focus: true,
        show: true,
        ..WindowOptions::default()
    };

    let state_for_flag = app_state.clone();
    spawn_root_window(
        window_options,
        "RuTube PiP",
        move |window, cx| {
            rutube_app::platform_pip::configure_pip_window(window);
            let pip_view = cx.new(|cx| PipWindowView::new(app_state.clone(), window, cx));
            cx.new(|cx| Root::new(pip_view, window, cx))
        },
        move |pip_handle, cx| {
            {
                let mut handles = registry.lock();
                handles.opening_pip = false;
                if let Some(handle) = pip_handle {
                    handles.pip_window = Some(handle);
                }
            }
            if pip_handle.is_some() {
                state_for_flag.update(cx, |s, cx| {
                    s.player.set_video_output_enabled(true);
                    s.set_pip_window_open(true, cx);
                });
            }
        },
        cx,
    );
}

fn toggle_pip_window(app_state: Entity<AppState>, registry: WindowRegistry, cx: &mut App) {
    let existing = registry.lock().pip_window.take();
    if let Some(existing) = existing {
        app_state.update(cx, |s, cx| {
            s.set_pip_window_open(false, cx);
        });
        cx.defer(move |cx| {
            let _ = existing.update(cx, |_, window, _| {
                window.remove_window();
            });
        });
        return;
    }
    open_pip_window(app_state, registry, cx);
}

icon_assets!(
    RuTubeExtraIcons,
    [
        ArrowLeft,
        Bell,
        BellCheck,
        Bookmark,
        BookmarkCheck,
        Captions,
        CaptionsOff,
        Check,
        ChevronDown,
        ChevronUp,
        Clock,
        Download,
        FolderOpen,
        Gauge,
        House,
        Info,
        Keyboard,
        ListVideo,
        Maximize,
        Minimize,
        Moon,
        PanelLeft,
        Pause,
        PictureInPicture2,
        Play,
        Plus,
        RectangleHorizontal,
        RefreshCw,
        RotateCcw,
        RotateCw,
        Search,
        Settings,
        ShieldCheck,
        SlidersHorizontal,
        Sun,
        ThumbsUp,
        Trash,
        Tv,
        Upload,
        Users,
        Volume1,
        Volume2,
        VolumeX,
        X,
    ]
);

/// Minimal icon asset source combining only the icons `RuTube` uses plus
/// `gpui-component`'s default component bundle (avoiding the ~1,600-icon `AllAssets`).
#[derive(Default)]
struct RuTubeAssets;

impl AssetSource for RuTubeAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = RuTubeExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        ComponentAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = RuTubeExtraIcons.list(path)?;
        for item in ComponentAssets.list(path)? {
            if !items.contains(&item) {
                items.push(item);
            }
        }
        Ok(items)
    }
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new(
                "off,rutube_app=info,rutube_player=info,rutube_youtube=info,rutube_storage=info,libmpv=warn",
            )
        }))
        .init();
}

fn install_window_hooks(app_state: &Entity<AppState>, registry: &WindowRegistry, cx: &mut App) {
    let state_for_pip = app_state.clone();
    let reg_for_pip = Arc::clone(registry);
    let state_for_main = app_state.clone();
    let reg_for_main = Arc::clone(registry);
    app_state.update(cx, |s, _| {
        s.on_toggle_pip = Some(Arc::new(move |cx| {
            toggle_pip_window(state_for_pip.clone(), Arc::clone(&reg_for_pip), cx);
        }));
        s.on_focus_main = Some(Arc::new(move |cx| {
            open_or_focus_main_window(state_for_main.clone(), Arc::clone(&reg_for_main), cx);
        }));
    });
}

fn register_lifecycle_handlers(
    app_state: &Entity<AppState>,
    registry: &WindowRegistry,
    cx: &mut App,
) {
    let state_for_close = app_state.clone();
    let reg_for_close = Arc::clone(registry);
    cx.on_window_closed(move |cx, closed_id| {
        handle_window_closed(&state_for_close, &reg_for_close, closed_id, cx);
    })
    .detach();

    let state_for_quit = app_state.clone();
    cx.on_app_quit(move |cx| {
        save_resume_if_needed(&state_for_quit, cx);
        state_for_quit.update(cx, |s, _| s.abort_active_download());
        state_for_quit.read(cx).player.shutdown();
        async {}
    })
    .detach();
}

fn handle_window_closed(
    app_state: &Entity<AppState>,
    registry: &WindowRegistry,
    closed_id: gpui::WindowId,
    cx: &mut App,
) {
    let (closed_main, closed_pip, opening_pip, has_pending_window) = {
        let mut handles = registry.lock();
        let main_hit = handles.main_window.is_some_and(|h| h.window_id() == closed_id);
        let pip_hit = handles.pip_window.is_some_and(|h| h.window_id() == closed_id);
        if main_hit {
            handles.main_window = None;
        }
        if pip_hit {
            handles.pip_window = None;
        }
        (
            main_hit,
            pip_hit,
            handles.opening_pip,
            handles.has_pending_window(),
        )
    };

    if closed_pip {
        app_state.update(cx, |s, cx| {
            s.set_pip_window_open(false, cx);
        });
    }

    save_resume_if_needed(app_state, cx);

    let (run_in_bg, auto_pip, has_playback, pip_open) = {
        let s = app_state.read(cx);
        (
            s.settings.run_in_background,
            s.settings.auto_pip_on_close,
            s.has_active_playback(),
            s.pip_window_open,
        )
    };

    if closed_main && auto_pip && has_playback && !pip_open && !opening_pip {
        open_pip_window(app_state.clone(), Arc::clone(registry), cx);
        return;
    }

    if cx.windows().is_empty() && !has_pending_window {
        if run_in_bg && has_playback {
            app_state.read(cx).player.set_video_output_enabled(false);
            info!(
                "Main window closed; continuing background audio playback with video output paused (click RuTube Dock icon to reopen, or Cmd+Q to quit)"
            );
        } else {
            app_state.read(cx).player.shutdown();
            cx.quit();
        }
    }
}

fn parse_initial_video_arg() -> Option<VideoId> {
    std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .find_map(|arg| VideoId::parse(&arg).ok())
}

fn main() {
    init_tracing();
    info!("Starting RuTube (GPUI 0.3 + gpui-component 1.0 + libmpv)");

    let registry: WindowRegistry = Arc::new(Mutex::new(WindowHandles::default()));
    let shared_state: Arc<Mutex<Option<Entity<AppState>>>> = Arc::new(Mutex::new(None));
    let app = gpui_platform::application().with_assets(RuTubeAssets);

    {
        let state_slot = Arc::clone(&shared_state);
        let reg_for_reopen = Arc::clone(&registry);
        app.on_reopen(move |cx| {
            let app_state = state_slot.lock().clone();
            if let Some(app_state) = app_state {
                save_resume_if_needed(&app_state, cx);
                open_or_focus_main_window(app_state, Arc::clone(&reg_for_reopen), cx);
            }
        });
    }

    app.run(move |cx: &mut App| {
        gpui_component::init(cx);
        actions::bind_keys(cx);

        if let Err(err) = TokioBridge::init(cx) {
            error!("Failed to initialize Tokio runtime bridge: {err}");
            cx.quit();
            return;
        }

        let services = match AppServices::init() {
            Ok(s) => s,
            Err(err) => {
                error!("Failed to initialize RuTube services: {err}");
                cx.quit();
                return;
            }
        };

        let app_state = cx.new(|cx| AppState::new(services, cx));
        *shared_state.lock() = Some(app_state.clone());

        install_window_hooks(&app_state, &registry, cx);
        register_lifecycle_handlers(&app_state, &registry, cx);

        let dark_theme = app_state.read(cx).settings.dark_theme;
        Theme::change(
            if dark_theme {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            },
            None,
            cx,
        );

        if let Some(video_id) = parse_initial_video_arg() {
            app_state.update(cx, |s, cx| s.open_video(video_id, None, cx));
        }

        open_or_focus_main_window(app_state, registry, cx);
    });
}
