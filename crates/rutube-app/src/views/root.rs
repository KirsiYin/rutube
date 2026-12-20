use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Window, deferred, div, px,
    rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::theme::ActiveTheme;
use gpui_component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{PlaybackStatus, Subscription as ChannelSub, format_timecode};

use super::browse;
use super::common::{ViewFluentExt, render_pip_toggle_button, render_play_pause_button};
use super::settings::SettingsView;
use super::watch::WatchView;
use crate::actions::{
    APP_KEY_CONTEXT, EscapeOverlay, FocusSearch, GoHome, NavigateBack, OpenSettings, QuitApp,
    SeekBackwardLong, SeekBackwardShort, SeekForwardLong, SeekForwardShort, ToggleFullscreen,
    ToggleMiniPlayer, ToggleMute, TogglePip, TogglePlayPause, VolumeDown, VolumeUp,
};
use crate::state::{AppState, PlaybackClock, Route, ToastMessage};
use crate::video_viewport::{SponsorSeekBar, VideoViewport};

pub struct RootAppView {
    pub state: Entity<AppState>,
    pub search_input: Entity<InputState>,
    pub video_viewport: Entity<VideoViewport>,
    pub watch_view: Entity<WatchView>,
    pub settings_view: Entity<SettingsView>,
    browse_view: Entity<BrowseView>,
    mini_time_view: Entity<MiniPlayerTimeView>,
    top_bar_view: Entity<TopBarView>,
    sidebar_view: Entity<SidebarView>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

struct NavItemSpec {
    id: &'static str,
    icon_sel: &'static str,
    label_sel: &'static str,
    label: &'static str,
    icon: IconName,
    badge: Option<String>,
    active: bool,
    target: Route,
}

impl RootAppView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search YouTube or paste a link... (/)")
        });

        let player = state.read(cx).player.clone();
        let video_viewport = cx.new(|cx| VideoViewport::new(player, cx));
        let seek_bar = cx.new(|cx| SponsorSeekBar::new(state.clone(), cx));
        let watch_view = cx.new(|cx| {
            WatchView::new(
                state.clone(),
                video_viewport.clone(),
                seek_bar.clone(),
                window,
                cx,
            )
        });
        let settings_view = cx.new(|cx| SettingsView::new(state.clone(), window, cx));
        let browse_view = cx.new(|cx| BrowseView::new(state.clone(), cx));
        let mini_time_view = cx.new(|cx| MiniPlayerTimeView::new(state.clone(), cx));
        let top_bar_view = cx.new(|cx| TopBarView::new(state.clone(), search_input.clone(), cx));
        let sidebar_view = cx.new(|cx| SidebarView::new(state.clone(), cx));

        let state_sub = cx.observe(&state, |_, _, cx| cx.notify());
        let search_sub = cx.subscribe_in(
            &search_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Focus | InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    this.state
                        .update(cx, |s, cx| s.request_search_suggestions(&query, cx));
                }
                InputEvent::Blur => {
                    this.state.update(cx, AppState::close_search_suggestions);
                }
                InputEvent::PressEnter { .. } => {
                    let chosen = this.state.read(cx).selected_suggestion();
                    let query = if let Some(suggestion) = chosen {
                        input.update(cx, |inp, cx| {
                            inp.set_value(suggestion.clone(), window, cx);
                        });
                        suggestion
                    } else {
                        input.read(cx).value().to_string()
                    };
                    this.state.update(cx, |s, cx| s.submit_search(&query, cx));
                    if matches!(this.state.read(cx).route, Route::Watch(_)) {
                        window.focus(&this.focus_handle, cx);
                    }
                }
            },
        );

        Self {
            state,
            search_input,
            video_viewport,
            watch_view,
            settings_view,
            browse_view,
            mini_time_view,
            top_bar_view,
            sidebar_view,
            focus_handle,
            _subscriptions: vec![state_sub, search_sub],
        }
    }
}

/// Cached Browse container so 60fps Mini-Player playback never re-renders or
/// re-layouts Home, Search, Subscriptions, Channel, Watch Later, or History grids.
struct BrowseView {
    state: Entity<AppState>,
    home_scroll_handle: ScrollHandle,
    _subscription: Subscription,
}

impl BrowseView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            home_scroll_handle: ScrollHandle::new(),
            _subscription: subscription,
        }
    }
}

impl Render for BrowseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.state.read(cx).route.clone() {
            Route::Home => {
                browse::render_home(&self.state, &self.home_scroll_handle, window, cx)
                    .into_any_element()
            }
            Route::Search => browse::render_search(&self.state, window, cx).into_any_element(),
            Route::Subscriptions => {
                browse::render_subscriptions(&self.state, window, cx).into_any_element()
            }
            Route::Channel(_) => {
                browse::render_channel(&self.state, window, cx).into_any_element()
            }
            Route::WatchLater => {
                browse::render_watch_later(&self.state, window, cx).into_any_element()
            }
            Route::History => browse::render_history(&self.state, window, cx).into_any_element(),
            Route::Watch(_) | Route::Settings => div().size_full().into_any_element(),
        }
    }
}

/// Lightweight 1Hz Mini-Player subtitle (`Channel · 01:23 / 10:45`) that observes
/// `PlaybackClock` so time ticks never invalidate cached `TopBarView`/`BrowseView`.
struct MiniPlayerTimeView {
    state: Entity<AppState>,
    clock: Entity<PlaybackClock>,
    _subscriptions: Vec<Subscription>,
}

impl MiniPlayerTimeView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let clock = state.read(cx).playback_clock.clone();
        let s1 = cx.observe(&clock, |_, _, cx| cx.notify());
        let s2 = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            clock,
            _subscriptions: vec![s1, s2],
        }
    }
}

impl Render for MiniPlayerTimeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let clock = *self.clock.read(cx);
        let channel = self
            .state
            .read(cx)
            .watch
            .as_ref()
            .map(crate::state::WatchSession::display_channel_name)
            .unwrap_or_default();
        let subtitle = format!(
            "{} · {} / {}",
            channel,
            format_timecode(clock.position_secs),
            format_timecode(clock.duration_secs)
        );
        div()
            .w_full()
            .text_xs()
            .text_color(theme.muted_foreground)
            .truncate()
            .child(subtitle)
    }
}

/// Cached Top Bar view so 60fps video playback never re-layouts or re-shapes top bar chrome.
struct TopBarView {
    state: Entity<AppState>,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl TopBarView {
    fn new(
        state: Entity<AppState>,
        search_input: Entity<InputState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let s1 = cx.observe(&state, |_, _, cx| cx.notify());
        let s2 = cx.observe(&search_input, |_, _, cx| cx.notify());
        Self {
            state,
            search_input,
            _subscriptions: vec![s1, s2],
        }
    }

    fn render_top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .debug_selector(|| "top-bar".to_owned())
            .w_full()
            .h(px(56.0))
            .px_4()
            .gap_3()
            .items_center()
            .justify_between()
            .bg(theme.sidebar)
            .border_b_1()
            .border_color(theme.border)
            .child(self.render_top_bar_left(cx))
            .child(self.render_top_bar_search(cx))
            .child(self.render_top_bar_right(cx))
    }

    fn render_top_bar_left(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let can_go_back = !self.state.read(cx).route_history.is_empty();
        let st_sidebar = self.state.clone();
        let st_back = self.state.clone();
        let st_home = self.state.clone();

        h_flex()
            .debug_selector(|| "top-bar-left".to_owned())
            .flex_shrink_0()
            .gap_2()
            .items_center()
            .child(
                Button::new("toggle-sidebar")
                    .ghost()
                    .small()
                    .icon(IconName::PanelLeft)
                    .on_click(move |_, _, cx| {
                        st_sidebar.update(cx, |s, cx| {
                            s.sidebar_collapsed = !s.sidebar_collapsed;
                            cx.notify();
                        });
                    }),
            )
            .child(
                Button::new("nav-back")
                    .ghost()
                    .small()
                    .icon(IconName::ArrowLeft)
                    .disabled(!can_go_back)
                    .on_click(move |_, _, cx| st_back.update(cx, AppState::navigate_back)),
            )
            .child(
                div()
                    .id("brand-home")
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .on_click(move |_, _, cx| {
                        st_home.update(cx, |s, cx| s.navigate(Route::Home, cx));
                    })
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_md()
                                    .bg(rgb(0xe5_09_14))
                                    .text_color(rgb(0xff_ff_ff))
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child("▶"),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child("RuTube"),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .py(px(1.0))
                                    .rounded_sm()
                                    .bg(rgba(0x00_d4_00_26))
                                    .text_xs()
                                    .text_color(rgb(0x22_c5_5e))
                                    .whitespace_nowrap()
                                    .child("AD-FREE"),
                            ),
                    ),
            )
    }

    fn render_top_bar_search(&self, cx: &Context<Self>) -> impl IntoElement {
        let app = self.state.read(cx);
        let show_suggestions = app.search_suggestions_open && !app.search_suggestions.is_empty();
        let suggestions = app.search_suggestions.clone();
        let selected_idx = app.selected_suggestion_idx;
        let recent_searches = app.recent_searches.clone();

        let st_search = self.state.clone();
        let st_keys = self.state.clone();
        let search_input = self.search_input.clone();

        let dropdown = show_suggestions.then(|| {
            deferred(render_search_suggestions_dropdown(
                &suggestions,
                selected_idx,
                &recent_searches,
                &self.search_input,
                &self.state,
                cx,
            ))
            .with_priority(5)
        });

        h_flex()
            .debug_selector(|| "top-bar-search".to_owned())
            .flex_1()
            .min_w_0()
            .max_w(px(620.0))
            .gap_2()
            .items_center()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                        handle_suggestion_keydown(ev, &st_keys, cx);
                    })
                    .child(Input::new(&self.search_input).cleanable(true))
                    .when_some(dropdown, ParentElement::child),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("submit-search")
                        .primary()
                        .icon(IconName::Search)
                        .label("Search")
                        .on_click(move |_, _, cx| {
                            let q = search_input.read(cx).value().to_string();
                            st_search.update(cx, |s, cx| s.submit_search(&q, cx));
                        }),
                ),
            )
    }

    fn render_top_bar_right(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let app = self.state.read(cx);
        let is_dark = app.settings.dark_theme;
        let sb_on = app.settings.sponsorblock_enabled;
        let auth_connected = app.is_tv_signed_in();
        let auth_label = app.auth_status_label();

        let st_account = self.state.clone();
        let st_theme = self.state.clone();
        let st_settings = self.state.clone();

        h_flex()
            .debug_selector(|| "top-bar-right".to_owned())
            .flex_shrink_0()
            .gap_2()
            .items_center()
            .child(
                div()
                    .id("top-bar-account")
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if auth_connected {
                        rgba(0x3b_82_f6_26)
                    } else {
                        rgba(0x88_88_88_22)
                    })
                    .text_xs()
                    .text_color(if auth_connected {
                        Hsla::from(rgb(0x60_a5_fa))
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .on_click(move |_, _, cx| {
                        st_account.update(cx, |s, cx| s.navigate(Route::Settings, cx));
                    })
                    .child(auth_label),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(if sb_on {
                        rgba(0x22_c5_5e_22)
                    } else {
                        rgba(0x88_88_88_22)
                    })
                    .text_xs()
                    .text_color(if sb_on {
                        Hsla::from(rgb(0x22_c5_5e))
                    } else {
                        theme.muted_foreground
                    })
                    .whitespace_nowrap()
                    .child("SponsorBlock"),
            )
            .child(
                Button::new("toggle-theme")
                    .ghost()
                    .small()
                    .icon(if is_dark { IconName::Sun } else { IconName::Moon })
                    .on_click(move |_, window, cx| {
                        st_theme.update(cx, |s, cx| s.toggle_theme(window, cx));
                    }),
            )
            .child(
                Button::new("open-settings")
                    .ghost()
                    .small()
                    .icon(IconName::Settings)
                    .on_click(move |_, _, cx| {
                        st_settings.update(cx, |s, cx| s.navigate(Route::Settings, cx));
                    }),
            )
    }
}

impl Render for TopBarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_top_bar(cx)
    }
}

/// Cached Sidebar view so 60fps video playback never re-renders nav items or subscriptions.
struct SidebarView {
    state: Entity<AppState>,
    _subscription: Subscription,
}

impl SidebarView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            _subscription: subscription,
        }
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let app = self.state.read(cx);
        let collapsed = app.sidebar_collapsed;
        let current_route = app.route.clone();
        let subs = app.subscriptions.clone();
        let wl_count = app.watch_later_videos.len();
        let hist_count = app.watch_history.len();

        let items = [
            NavItemSpec {
                id: "nav-home",
                icon_sel: "nav-home-icon",
                label_sel: "nav-home-label",
                label: "Home",
                icon: IconName::House,
                badge: None,
                active: current_route == Route::Home,
                target: Route::Home,
            },
            NavItemSpec {
                id: "nav-subs",
                icon_sel: "nav-subs-icon",
                label_sel: "nav-subs-label",
                label: "Subscriptions",
                icon: IconName::Users,
                badge: (!subs.is_empty()).then(|| subs.len().to_string()),
                active: current_route == Route::Subscriptions,
                target: Route::Subscriptions,
            },
            NavItemSpec {
                id: "nav-watch-later",
                icon_sel: "nav-watch-later-icon",
                label_sel: "nav-watch-later-label",
                label: "Watch Later",
                icon: IconName::Bookmark,
                badge: (wl_count > 0).then(|| wl_count.to_string()),
                active: current_route == Route::WatchLater,
                target: Route::WatchLater,
            },
            NavItemSpec {
                id: "nav-history",
                icon_sel: "nav-history-icon",
                label_sel: "nav-history-label",
                label: "History",
                icon: IconName::Clock,
                badge: (hist_count > 0).then(|| hist_count.to_string()),
                active: current_route == Route::History,
                target: Route::History,
            },
            NavItemSpec {
                id: "nav-settings",
                icon_sel: "nav-settings-icon",
                label_sel: "nav-settings-label",
                label: "Settings",
                icon: IconName::Settings,
                badge: None,
                active: current_route == Route::Settings,
                target: Route::Settings,
            },
        ];

        v_flex()
            .debug_selector(|| "sidebar".to_owned())
            .w(px(if collapsed { 64.0 } else { 232.0 }))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .p_2()
            .gap_1()
            .children(
                items
                    .into_iter()
                    .map(|spec| self.render_sidebar_nav_item(spec, collapsed, cx)),
            )
            .when(!collapsed && !subs.is_empty(), |el| {
                el.child(self.render_sidebar_subscriptions(subs, &current_route, cx))
            })
    }

    fn render_sidebar_nav_item(
        &self,
        spec: NavItemSpec,
        collapsed: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let st = self.state.clone();
        let item_fg = if spec.active {
            theme.primary_foreground
        } else {
            theme.foreground
        };
        let hover_bg = theme.secondary;
        let badge_surface = if spec.active {
            theme.primary_foreground.opacity(0.18)
        } else {
            theme.secondary
        };
        let badge_text = if spec.active {
            theme.primary_foreground
        } else {
            theme.muted_foreground
        };

        let target = spec.target;
        let mut row = h_flex()
            .id(spec.id)
            .debug_selector(move || spec.id.to_owned())
            .w_full()
            .h(px(36.0))
            .rounded_lg()
            .cursor_pointer()
            .items_center()
            .text_sm()
            .font_weight(if spec.active {
                gpui::FontWeight::SEMIBOLD
            } else {
                gpui::FontWeight::MEDIUM
            })
            .text_color(item_fg)
            .on_click(move |_, _, cx| {
                let route = target.clone();
                st.update(cx, |s, cx| {
                    if route == Route::Subscriptions {
                        s.open_subscriptions(cx);
                    } else {
                        s.navigate(route, cx);
                    }
                });
            });

        row = if spec.active {
            row.bg(theme.primary)
        } else {
            row.hover(move |s| s.bg(hover_bg))
        };

        let icon_el = div()
            .debug_selector(move || spec.icon_sel.to_owned())
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(
                Icon::new(spec.icon)
                    .size(px(if collapsed { 17.0 } else { 16.0 }))
                    .text_color(item_fg),
            );

        if collapsed {
            return row.justify_center().child(icon_el);
        }

        row.justify_start()
            .px_3()
            .gap_3()
            .child(icon_el)
            .child(
                div()
                    .debug_selector(move || spec.label_sel.to_owned())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(spec.label),
            )
            .when_some(spec.badge, |el, count| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(1.0))
                        .rounded_full()
                        .bg(badge_surface)
                        .text_xs()
                        .text_color(badge_text)
                        .child(count),
                )
            })
    }

    fn render_sidebar_subscriptions(
        &self,
        subs: Vec<ChannelSub>,
        current_route: &Route,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let secondary_bg = theme.secondary;
        let st_base = self.state.clone();
        let active_route = current_route.clone();

        v_flex()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .mt_3()
                    .mb_1()
                    .px_3()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child("SUBSCRIPTIONS"),
            )
            .child(
                v_flex()
                    .id("sidebar-subs-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_1()
                    .children(subs.into_iter().take(24).enumerate().map(|(idx, sub)| {
                        let st = st_base.clone();
                        let cid = sub.channel_id.clone();
                        let is_active = active_route == Route::Channel(cid.clone());
                        let mut row = h_flex()
                            .id(SharedString::from(format!("sub-ch-{idx}")))
                            .w_full()
                            .h(px(32.0))
                            .flex_shrink_0()
                            .px_3()
                            .rounded_lg()
                            .cursor_pointer()
                            .items_center()
                            .justify_start()
                            .text_xs()
                            .font_weight(if is_active {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(fg)
                            .on_click(move |_, _, cx| {
                                let cid = cid.clone();
                                st.update(cx, |s, cx| s.open_channel(cid, cx));
                            })
                            .child(div().flex_1().min_w_0().truncate().child(sub.channel_name));
                        row = if is_active {
                            row.bg(secondary_bg)
                        } else {
                            row.hover(move |s| s.bg(secondary_bg))
                        };
                        row
                    })),
            )
    }
}

impl Render for SidebarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_sidebar(cx)
    }
}

impl RootAppView {
    fn render_mini_player(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let app = self.state.read(cx);
        if matches!(app.route, Route::Watch(_)) {
            return None;
        }
        let watch = app.watch.as_ref()?;
        let theme = cx.theme();
        let is_playing = app.player_snapshot.status == PlaybackStatus::Playing;
        let pip_open = app.pip_window_open;
        let video_id = watch.video_id.clone();
        let title = watch.display_title();

        Some(
            h_flex()
                .debug_selector(|| "mini-player".to_owned())
                .w_full()
                .h(px(72.0))
                .px_4()
                .gap_4()
                .items_center()
                .justify_between()
                .bg(theme.sidebar)
                .border_t_1()
                .border_color(theme.border)
                .child(self.render_mini_player_info(video_id, title, cx))
                .child(self.render_mini_player_controls(is_playing, pip_open)),
        )
    }

    fn render_mini_player_info(
        &self,
        video_id: rutube_core::VideoId,
        title: String,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let st_open = self.state.clone();

        h_flex()
            .id("mini-player-open")
            .flex_1()
            .min_w_0()
            .gap_3()
            .items_center()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let vid = video_id.clone();
                st_open.update(cx, |s, cx| s.navigate(Route::Watch(vid), cx));
            })
            .child(
                div()
                    .w(px(104.0))
                    .h(px(58.0))
                    .flex_shrink_0()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(rgb(0x00_00_00))
                    .child(self.video_viewport.clone()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .w_full()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(title),
                    )
                    .child(self.mini_time_view.clone()),
            )
    }

    fn render_mini_player_controls(&self, is_playing: bool, pip_open: bool) -> impl IntoElement {
        let st_close = self.state.clone();
        h_flex()
            .debug_selector(|| "mini-player-actions".to_owned())
            .flex_shrink_0()
            .gap_2()
            .items_center()
            .child(render_play_pause_button(
                "mini-toggle-play",
                is_playing,
                false,
                false,
                self.state.clone(),
            ))
            .child(render_pip_toggle_button(
                "mini-toggle-pip",
                None,
                self.state.clone(),
                pip_open,
            ))
            .child(
                Button::new("mini-close")
                    .ghost()
                    .small()
                    .icon(IconName::X)
                    .on_click(move |_, _, cx| st_close.update(cx, AppState::close_player)),
            )
    }

    fn render_content(&self, cx: &Context<Self>) -> gpui::AnyElement {
        match self.state.read(cx).route {
            Route::Home
            | Route::Search
            | Route::Subscriptions
            | Route::Channel(_)
            | Route::WatchLater
            | Route::History => self
                .browse_view
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
            Route::Watch(_) => self.watch_view.clone().into_any_element(),
            Route::Settings => self
                .settings_view
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element(),
        }
    }

    fn attach_playback_actions(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_action(cx.listener(|this, _: &TogglePlayPause, _, cx| {
            let app = this.state.read(cx);
            if app.watch.is_some() {
                let _ = app.player.toggle_pause();
            }
        }))
        .on_action(cx.listener(|this, _: &SeekBackwardShort, _, cx| {
            let app = this.state.read(cx);
            if app.watch.is_some() {
                let _ = app.player.seek_relative(-5.0);
            }
        }))
        .on_action(cx.listener(|this, _: &SeekForwardShort, _, cx| {
            let app = this.state.read(cx);
            if app.watch.is_some() {
                let _ = app.player.seek_relative(5.0);
            }
        }))
        .on_action(cx.listener(|this, _: &SeekBackwardLong, _, cx| {
            let app = this.state.read(cx);
            if app.watch.is_some() {
                let _ = app.player.seek_relative(-10.0);
            }
        }))
        .on_action(cx.listener(|this, _: &SeekForwardLong, _, cx| {
            let app = this.state.read(cx);
            if app.watch.is_some() {
                let _ = app.player.seek_relative(10.0);
            }
        }))
        .on_action(cx.listener(|this, _: &VolumeUp, _, cx| {
            this.state.update(cx, |s, cx| {
                let next = s.player_snapshot.volume + 0.05;
                s.set_volume(next, cx);
            });
        }))
        .on_action(cx.listener(|this, _: &VolumeDown, _, cx| {
            this.state.update(cx, |s, cx| {
                let next = s.player_snapshot.volume - 0.05;
                s.set_volume(next, cx);
            });
        }))
        .on_action(cx.listener(|this, _: &ToggleMute, _, cx| {
            this.state.update(cx, AppState::toggle_mute);
        }))
    }

    fn attach_navigation_actions(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_action(cx.listener(|this, _: &ToggleFullscreen, window, cx| {
            this.state
                .update(cx, |s, cx| s.toggle_fullscreen(window, cx));
        }))
        .on_action(cx.listener(|this, _: &ToggleMiniPlayer, _, cx| {
            this.state.update(cx, |s, cx| {
                if matches!(s.route, Route::Watch(_)) {
                    s.navigate(Route::Home, cx);
                } else if let Some(w) = &s.watch {
                    let id = w.video_id.clone();
                    s.navigate(Route::Watch(id), cx);
                }
            });
        }))
        .on_action(cx.listener(|this, _: &TogglePip, _, cx| {
            if this.state.read(cx).watch.is_some() {
                AppState::trigger_toggle_pip(&this.state, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
            this.search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }))
        .on_action(cx.listener(|this, _: &GoHome, _, cx| {
            this.state.update(cx, |s, cx| s.navigate(Route::Home, cx));
        }))
        .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
            this.state
                .update(cx, |s, cx| s.navigate(Route::Settings, cx));
        }))
        .on_action(cx.listener(|this, _: &NavigateBack, _, cx| {
            this.state.update(cx, AppState::navigate_back);
        }))
        .on_action(cx.listener(|this, _: &EscapeOverlay, window, cx| {
            if this.state.read(cx).is_fullscreen {
                this.state
                    .update(cx, |s, cx| s.toggle_fullscreen(window, cx));
            }
        }))
        .on_action(cx.listener(|this, _: &QuitApp, _, cx| {
            this.state.update(cx, |s, _| {
                s.flush_resume_position();
                s.player.shutdown();
            });
            cx.quit();
        }))
    }
}

fn handle_suggestion_keydown(
    ev: &KeyDownEvent,
    state: &Entity<AppState>,
    cx: &mut App,
) {
    let is_open = {
        let app = state.read(cx);
        app.search_suggestions_open && !app.search_suggestions.is_empty()
    };
    if !is_open {
        return;
    }
    match ev.keystroke.key.as_str() {
        "down" => {
            cx.stop_propagation();
            state.update(cx, |s, cx| s.move_suggestion_selection(1, cx));
        }
        "up" => {
            cx.stop_propagation();
            state.update(cx, |s, cx| s.move_suggestion_selection(-1, cx));
        }
        "escape" => {
            cx.stop_propagation();
            state.update(cx, AppState::close_search_suggestions);
        }
        _ => {}
    }
}

fn render_search_suggestions_dropdown(
    suggestions: &[String],
    selected_idx: Option<usize>,
    recent_searches: &[String],
    search_input: &Entity<InputState>,
    state: &Entity<AppState>,
    cx: &Context<TopBarView>,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let bg = theme.popover;
    let border = theme.border;
    let fg = theme.foreground;
    let muted = theme.muted_foreground;
    let active_bg = theme.secondary;

    v_flex()
        .id("search-suggestions-dropdown")
        .debug_selector(|| "search-suggestions-dropdown".to_owned())
        .absolute()
        .top(px(40.0))
        .left_0()
        .right_0()
        .py_1()
        .rounded_xl()
        .bg(bg)
        .border_1()
        .border_color(border)
        .shadow_lg()
        .children(suggestions.iter().enumerate().map(|(idx, text)| {
            let is_selected = selected_idx == Some(idx);
            let is_recent = recent_searches
                .iter()
                .any(|r| r.eq_ignore_ascii_case(text));
            let text_click = text.clone();
            let input_click = search_input.clone();
            let state_click = state.clone();

            h_flex()
                .id(SharedString::from(format!("search-suggest-{idx}")))
                .w_full()
                .min_w_0()
                .px_3()
                .py_1p5()
                .gap_2p5()
                .items_center()
                .cursor_pointer()
                .bg(if is_selected {
                    active_bg
                } else {
                    bg.opacity(0.0)
                })
                .hover(move |s| s.bg(active_bg))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    cx.stop_propagation();
                    let chosen = text_click.clone();
                    input_click.update(cx, |inp, cx| inp.set_value(chosen.clone(), window, cx));
                    state_click.update(cx, |s, cx| s.submit_search(&chosen, cx));
                })
                .child(
                    Icon::new(if is_recent {
                        IconName::Clock
                    } else {
                        IconName::Search
                    })
                    .size(px(14.0))
                    .text_color(muted),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(fg)
                        .truncate()
                        .child(text.clone()),
                )
        }))
}

fn render_toast(msg: ToastMessage) -> impl IntoElement {
    div()
        .absolute()
        .bottom(px(24.0))
        .right(px(24.0))
        .max_w(px(460.0))
        .px_4()
        .py_2p5()
        .rounded_lg()
        .shadow_lg()
        .bg(if msg.is_error {
            rgb(0xdc_26_26)
        } else {
            rgb(0x18_18_1b)
        })
        .border_1()
        .border_color(if msg.is_error {
            rgb(0xef_44_44)
        } else {
            rgb(0x3f_3f_46)
        })
        .text_sm()
        .text_color(rgb(0xff_ff_ff))
        .child(msg.text)
}

impl Focusable for RootAppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RootAppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let evicted_thumbs = self.state.read(cx).images.drain_pending_drops();
        for img in evicted_thumbs {
            let _ = window.drop_image(img);
        }

        let theme = cx.theme();
        let app = self.state.read(cx);
        let is_fullscreen = app.is_fullscreen && matches!(app.route, Route::Watch(_));
        let sidebar_w = if app.sidebar_collapsed { 64.0 } else { 232.0 };
        let toast = app.toast.clone();

        let root = v_flex()
            .key_context(APP_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground);
        let root = Self::attach_playback_actions(root, cx);
        let root = Self::attach_navigation_actions(root, cx);

        root.when(!is_fullscreen, |el| {
            el.child(
                self.top_bar_view.clone().cached(
                    StyleRefinement::default()
                        .w_full()
                        .h(px(56.0))
                        .flex_shrink_0(),
                ),
            )
        })
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .when(!is_fullscreen, |el| {
                    el.child(
                        self.sidebar_view.clone().cached(
                            StyleRefinement::default()
                                .w(px(sidebar_w))
                                .h_full()
                                .flex_shrink_0(),
                        ),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .overflow_hidden()
                        .child(self.render_content(cx)),
                ),
        )
            .when_some(
                (!is_fullscreen)
                    .then(|| self.render_mini_player(cx))
                    .flatten(),
                ParentElement::child,
            )
            .when_some(toast, |el, msg| el.child(render_toast(msg)))
    }
}
