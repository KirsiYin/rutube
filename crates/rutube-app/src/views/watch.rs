use std::sync::Arc;

use gpui::{
    Anchor, AppContext, Context, Corners, Div, Entity, FontWeight, Hsla, InteractiveElement,
    IntoElement, MouseButton, ParentElement, PathPromptOptions, Render, SharedString,
    StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Window, canvas, div, px,
    relative, rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_component::theme::ActiveTheme;
use gpui_component::{Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{
    Chapter, DownloadMode, PlaybackStatus, PlayerSnapshot, SponsorSegment, StreamQuality,
    SubtitleTrack, VideoRating, VideoSummary, format_compact_count, format_duration,
    format_timecode, format_views,
};

use super::common::{
    ViewFluentExt, build_title_tooltip, render_pip_toggle_button, render_play_pause_button,
    reveal_in_file_manager, volume_icon_for,
};
use super::video_card::render_members_only_badge;
use crate::state::{
    ActiveDownload, AppState, DownloadStatus, PlaybackClock, Route, WatchSession,
};
use crate::video_viewport::{FitMode, SponsorSeekBar, VideoViewport, compute_fitted_bounds};

const PLAYBACK_SPEEDS: [f64; 7] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

pub struct WatchView {
    state: Entity<AppState>,
    viewport: Entity<VideoViewport>,
    seek_bar: Entity<SponsorSeekBar>,
    timecode_view: Entity<TimecodeView>,
    metadata_view: Entity<WatchMetadataView>,
    related_view: Entity<WatchRelatedView>,
    show_quality_menu: bool,
    show_speed_menu: bool,
    show_subtitle_menu: bool,
    _subscriptions: Vec<Subscription>,
}

/// Lightweight snapshot of the few `WatchSession` fields needed by `VideoStage`
/// and `ControlsBar`, avoiding deep-cloning `VideoDetails` / `ResolvedMedia` on every frame.
struct WatchStageMeta {
    video_id: rutube_core::VideoId,
    loading_stream: bool,
    stream_error: Option<String>,
    theater_mode: bool,
    selected_quality: StreamQuality,
    active_subtitle: Option<usize>,
    sponsor_count: usize,
    poster_url: Option<String>,
    retry_summary: Option<VideoSummary>,
    available_qualities: Vec<StreamQuality>,
    subtitles: Vec<SubtitleTrack>,
}

impl WatchView {
    pub fn new(
        state: Entity<AppState>,
        viewport: Entity<VideoViewport>,
        seek_bar: Entity<SponsorSeekBar>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let timecode_view = cx.new(|cx| TimecodeView::new(&state, cx));
        let metadata_view = cx.new(|cx| WatchMetadataView::new(state.clone(), cx));
        let related_view = cx.new(|cx| WatchRelatedView::new(state.clone(), cx));
        let state_sub = cx.observe(&state, |_, _, cx| {
            cx.notify();
        });

        Self {
            state,
            viewport,
            seek_bar,
            timecode_view,
            metadata_view,
            related_view,
            show_quality_menu: false,
            show_speed_menu: false,
            show_subtitle_menu: false,
            _subscriptions: vec![state_sub],
        }
    }

    fn collect_stage_meta(&self, watch: &WatchSession) -> WatchStageMeta {
        let poster_url = if watch.loading_stream && watch.stream_error.is_none() {
            Some(watch.display_thumbnail())
        } else {
            None
        };
        let retry_summary = if watch.stream_error.is_some() {
            watch.initial_summary.clone()
        } else {
            None
        };
        let available_qualities = if self.show_quality_menu {
            watch
                .resolved
                .as_ref()
                .map(rutube_core::ResolvedMedia::available_qualities)
                .filter(|q| !q.is_empty())
                .unwrap_or_else(|| StreamQuality::ALL.to_vec())
        } else {
            Vec::new()
        };
        let subtitles = if self.show_subtitle_menu {
            watch
                .resolved
                .as_ref()
                .map(|r| r.subtitles.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        WatchStageMeta {
            video_id: watch.video_id.clone(),
            loading_stream: watch.loading_stream,
            stream_error: watch.stream_error.clone(),
            theater_mode: watch.theater_mode,
            selected_quality: watch.selected_quality,
            active_subtitle: watch.active_subtitle,
            sponsor_count: watch.sponsor_segments.len(),
            poster_url,
            retry_summary,
            available_qualities,
            subtitles,
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let state = self.state.clone();

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .p_8()
            .child(
                div()
                    .w(px(64.0))
                    .h(px(64.0))
                    .rounded_full()
                    .bg(theme.secondary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted_foreground)
                    .child(IconName::Tv),
            )
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child("No video playing"),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Select a video from Home or paste a YouTube URL in the search bar."),
            )
            .child(
                Button::new("watch-empty-home")
                    .primary()
                    .icon(IconName::House)
                    .label("Back to Home")
                    .on_click(move |_, _, cx| {
                        state.update(cx, |s, cx| s.navigate(Route::Home, cx));
                    }),
            )
    }

    fn render_video_stage(
        &self,
        watch: &WatchStageMeta,
        height_px: Option<f32>,
        rounded_top: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state_click = self.state.clone();
        let state_retry = self.state.clone();
        let video_id = watch.video_id.clone();
        let initial_summary = watch.retry_summary.clone();
        let stream_error = watch.stream_error.clone();
        let loading_stream = watch.loading_stream;
        let poster_img = if let Some(thumb_url) = watch.poster_url.as_deref() {
            let cached = self.state.read(cx).images.get_cached(thumb_url);
            if cached.is_none() && !thumb_url.is_empty() {
                self.state
                    .update(cx, |s, cx| s.trigger_image_load(thumb_url, cx));
            }
            cached
        } else {
            None
        };

        let mut stage = div()
            .id("watch-video-stage")
            .relative()
            .w_full()
            .bg(rgb(0x00_00_00))
            .overflow_hidden()
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let _ = state_click.read(cx).player.toggle_pause();
            })
            .child(self.viewport.clone());

        stage = if let Some(h) = height_px {
            stage.h(px(h))
        } else {
            stage.flex_1().min_h_0()
        };

        if rounded_top {
            stage = stage.rounded_t_xl();
        }

        if loading_stream && stream_error.is_none() {
            stage = stage.child(render_loading_poster_overlay(poster_img));
        }

        if let Some(err_msg) = stream_error {
            stage = stage.child(
                div()
                    .id("watch-error-overlay")
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .p_6()
                    .bg(rgba(0x09_09_0b_e6))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xf8_71_71))
                            .child("Unable to load video stream"),
                    )
                    .child(
                        div()
                            .w_full()
                            .max_w(px(520.0))
                            .text_center()
                            .text_sm()
                            .text_color(rgb(0xd4_d4_d8))
                            .child(err_msg),
                    )
                    .child(
                        Button::new("watch-retry-stream")
                            .primary()
                            .icon(IconName::RefreshCw)
                            .label("Retry")
                            .on_click(move |_, _, cx| {
                                let vid = video_id.clone();
                                let summary = initial_summary.clone();
                                state_retry.update(cx, |s, cx| s.open_video(vid, summary, cx));
                            }),
                    ),
            );
        }

        stage
    }

    fn render_controls_bar(
        &self,
        watch: &WatchStageMeta,
        is_fullscreen: bool,
        rounded_bottom: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (snap, pip_open) = {
            let app = self.state.read(cx);
            (app.player_snapshot.clone(), app.pip_window_open)
        };

        let mut bar = v_flex()
            .debug_selector(|| "watch-controls".to_owned())
            .w_full()
            .min_w_0()
            .gap_2()
            .px_4()
            .py_2p5()
            .bg(rgb(0x11_11_14))
            .border_t_1()
            .border_color(rgba(0xff_ff_ff_14))
            .text_color(rgb(0xf4_f4_f5))
            .child(self.seek_bar.clone());

        if rounded_bottom {
            bar = bar.rounded_b_xl();
        }

        if self.show_speed_menu {
            bar = bar.child(Self::render_speed_strip(snap.speed, cx));
        } else if self.show_subtitle_menu {
            bar = bar.child(Self::render_subtitle_strip(
                watch.active_subtitle,
                &watch.subtitles,
                cx,
            ));
        } else if self.show_quality_menu {
            bar = bar.child(Self::render_quality_strip(
                watch.selected_quality,
                &watch.available_qualities,
                cx,
            ));
        }

        bar.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap_2()
                .child(self.render_left_transport_controls(&snap))
                .child(self.render_right_player_controls(watch, &snap, is_fullscreen, pip_open, cx)),
        )
    }

    fn render_left_transport_controls(&self, snap: &PlayerSnapshot) -> impl IntoElement {
        let is_playing = snap.status == PlaybackStatus::Playing;
        let state_back10 = self.state.clone();
        let state_fwd10 = self.state.clone();

        h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(render_play_pause_button(
                "ctrl-play-pause",
                is_playing,
                false,
                true,
                self.state.clone(),
            ))
            .child(
                Button::new("ctrl-seek-back")
                    .ghost()
                    .small()
                    .icon(IconName::RotateCcw)
                    .label("-10s")
                    .on_click(move |_, _, cx| {
                        let _ = state_back10.read(cx).player.seek_relative(-10.0);
                    }),
            )
            .child(
                Button::new("ctrl-seek-fwd")
                    .ghost()
                    .small()
                    .icon(IconName::RotateCw)
                    .label("+10s")
                    .on_click(move |_, _, cx| {
                        let _ = state_fwd10.read(cx).player.seek_relative(10.0);
                    }),
            )
            .child(div().w(px(1.0)).h(px(18.0)).mx_1().bg(rgba(0xff_ff_ff_22)))
            .child(self.render_volume_controls(snap))
            .child(self.timecode_view.clone())
    }

    fn render_volume_controls(&self, snap: &PlayerSnapshot) -> impl IntoElement {
        let is_muted = snap.muted || snap.volume <= 0.001;
        let volume_pct = (snap.volume * 100.0).round() as i32;
        let volume_icon = volume_icon_for(is_muted, snap.volume);

        let state_mute = self.state.clone();
        let state_vdown = self.state.clone();
        let state_vup = self.state.clone();

        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Button::new("ctrl-mute")
                    .ghost()
                    .small()
                    .icon(volume_icon)
                    .on_click(move |_, _, cx| {
                        state_mute.update(cx, AppState::toggle_mute);
                    }),
            )
            .child(
                Button::new("ctrl-vol-down")
                    .ghost()
                    .xsmall()
                    .label("-")
                    .on_click(move |_, _, cx| {
                        state_vdown.update(cx, |s, cx| {
                            let next = s.player_snapshot.volume - 0.1;
                            s.set_volume(next, cx);
                        });
                    }),
            )
            .child(
                div()
                    .px_2()
                    .py(px(2.0))
                    .rounded_md()
                    .bg(rgba(0xff_ff_ff_14))
                    .text_xs()
                    .text_color(rgb(0xe4_e4_e7))
                    .child(if is_muted {
                        "Muted".to_owned()
                    } else {
                        format!("{volume_pct}%")
                    }),
            )
            .child(
                Button::new("ctrl-vol-up")
                    .ghost()
                    .xsmall()
                    .label("+")
                    .on_click(move |_, _, cx| {
                        state_vup.update(cx, |s, cx| {
                            let next = s.player_snapshot.volume + 0.1;
                            s.set_volume(next, cx);
                        });
                    }),
            )
    }

    fn render_right_player_controls(
        &self,
        watch: &WatchStageMeta,
        snap: &PlayerSnapshot,
        is_fullscreen: bool,
        pip_open: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let sb_count = watch.sponsor_count;
        let active_subtitle = watch.active_subtitle;

        h_flex()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .when(sb_count > 0, |el| {
                el.child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .px_2()
                        .py(px(3.0))
                        .rounded_md()
                        .bg(rgba(0x00_d4_00_26))
                        .text_xs()
                        .text_color(rgb(0x4a_de_80))
                        .child(IconName::ShieldCheck)
                        .child(format!(
                            "{sb_count} segment{}",
                            if sb_count == 1 { "" } else { "s" }
                        )),
                )
            })
            .child(Self::render_menu_toggle_button(
                "ctrl-speed",
                IconName::Gauge,
                format_speed(snap.speed),
                self.show_speed_menu,
                MenuKind::Speed,
                cx,
            ))
            .child(Self::render_menu_toggle_button(
                "ctrl-subtitles",
                if active_subtitle.is_some() {
                    IconName::Captions
                } else {
                    IconName::CaptionsOff
                },
                "CC".to_owned(),
                self.show_subtitle_menu || active_subtitle.is_some(),
                MenuKind::Subtitle,
                cx,
            ))
            .child(Self::render_menu_toggle_button(
                "ctrl-quality",
                IconName::SlidersHorizontal,
                watch.selected_quality.label().to_owned(),
                self.show_quality_menu,
                MenuKind::Quality,
                cx,
            ))
            .child(self.render_window_mode_controls(is_fullscreen, watch.theater_mode, pip_open))
    }

    fn render_window_mode_controls(
        &self,
        is_fullscreen: bool,
        theater_mode: bool,
        pip_open: bool,
    ) -> impl IntoElement {
        let state_mini = self.state.clone();
        let state_theater = self.state.clone();
        let state_fs = self.state.clone();

        h_flex()
            .items_center()
            .gap_1p5()
            .child(render_pip_toggle_button(
                "ctrl-pip",
                Some("PiP"),
                self.state.clone(),
                pip_open,
            ))
            .child(
                Button::new("ctrl-mini-player")
                    .ghost()
                    .small()
                    .icon(IconName::Minimize)
                    .on_click(move |_, window, cx| {
                        state_mini.update(cx, |s, cx| {
                            if s.is_fullscreen {
                                s.toggle_fullscreen(window, cx);
                            }
                            s.navigate(Route::Home, cx);
                        });
                    }),
            )
            .when(!is_fullscreen, |el| {
                let btn = Button::new("ctrl-theater")
                    .small()
                    .icon(IconName::RectangleHorizontal)
                    .on_click(move |_, _, cx| {
                        state_theater.update(cx, |s, cx| {
                            if let Some(w) = &mut s.watch {
                                w.theater_mode = !w.theater_mode;
                                cx.notify();
                            }
                        });
                    });
                el.child(if theater_mode {
                    btn.secondary()
                } else {
                    btn.ghost()
                })
            })
            .child(
                Button::new("ctrl-fullscreen")
                    .ghost()
                    .small()
                    .icon(if is_fullscreen {
                        IconName::Minimize
                    } else {
                        IconName::Maximize
                    })
                    .on_click(move |_, window, cx| {
                        state_fs.update(cx, |s, cx| s.toggle_fullscreen(window, cx));
                    }),
            )
    }

    fn render_menu_toggle_button(
        id: &'static str,
        icon: IconName,
        label: String,
        highlighted: bool,
        kind: MenuKind,
        cx: &mut Context<Self>,
    ) -> Button {
        let btn = Button::new(id)
            .small()
            .icon(icon)
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle_menu(kind);
                cx.notify();
            }));
        if highlighted {
            btn.primary()
        } else {
            btn.ghost()
        }
    }

    fn toggle_menu(&mut self, kind: MenuKind) {
        let next = match kind {
            MenuKind::Speed => !self.show_speed_menu,
            MenuKind::Subtitle => !self.show_subtitle_menu,
            MenuKind::Quality => !self.show_quality_menu,
        };
        self.show_speed_menu = matches!(kind, MenuKind::Speed) && next;
        self.show_subtitle_menu = matches!(kind, MenuKind::Subtitle) && next;
        self.show_quality_menu = matches!(kind, MenuKind::Quality) && next;
    }

    fn render_strip_container(label: &'static str) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .flex_wrap()
            .gap_1p5()
            .px_2()
            .py_1p5()
            .rounded_lg()
            .bg(rgba(0xff_ff_ff_0e))
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xa1_a1_aa))
                    .mr_1()
                    .child(label),
            )
    }

    fn render_speed_strip(current_speed: f64, cx: &mut Context<Self>) -> impl IntoElement {
        Self::render_strip_container("Speed:").children(PLAYBACK_SPEEDS.iter().enumerate().map(
            |(idx, &speed)| {
                let is_active = (current_speed - speed).abs() < 0.01;
                let btn = Button::new(SharedString::from(format!("speed-opt-{idx}")))
                    .xsmall()
                    .label(format_speed(speed))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| s.set_speed(speed, cx));
                        this.show_speed_menu = false;
                        cx.notify();
                    }));
                if is_active { btn.primary() } else { btn.ghost() }
            },
        ))
    }

    fn render_subtitle_strip(
        active_subtitle: Option<usize>,
        subtitles: &[SubtitleTrack],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let off_btn = Button::new("sub-opt-off")
            .xsmall()
            .label("Off")
            .on_click(cx.listener(|this, _, _, cx| {
                this.state.update(cx, |s, cx| s.set_subtitle(None, cx));
                this.show_subtitle_menu = false;
                cx.notify();
            }));
        let off_btn = if active_subtitle.is_none() {
            off_btn.primary()
        } else {
            off_btn.ghost()
        };

        Self::render_strip_container("Subtitles:")
            .child(off_btn)
            .children(subtitles.iter().enumerate().map(|(idx, track)| {
                let is_active = active_subtitle == Some(idx);
                let label = if track.is_auto_generated {
                    format!("{} (auto)", track.label)
                } else {
                    track.label.clone()
                };
                let btn = Button::new(SharedString::from(format!("sub-opt-{idx}")))
                    .xsmall()
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.set_subtitle(Some(idx), cx));
                        this.show_subtitle_menu = false;
                        cx.notify();
                    }));
                if is_active { btn.primary() } else { btn.ghost() }
            }))
            .when(subtitles.is_empty(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(rgb(0x71_71_7a))
                        .ml_1()
                        .child("No subtitle tracks available for this video"),
                )
            })
    }

    fn render_quality_strip(
        selected_quality: StreamQuality,
        qualities: &[StreamQuality],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        Self::render_strip_container("Quality:").children(qualities.iter().enumerate().map(
            |(idx, &quality)| {
                let is_active = selected_quality == quality;
                let btn = Button::new(SharedString::from(format!("qual-opt-{idx}")))
                    .xsmall()
                    .label(quality.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.switch_quality(quality, cx));
                        this.show_quality_menu = false;
                        cx.notify();
                    }));
                if is_active { btn.primary() } else { btn.ghost() }
            },
        ))
    }

}

/// Lightweight 1Hz playback timecode (`01:23 / 10:45`) observing `PlaybackClock`
/// so second-by-second ticks never invalidate `.cached(...)` views.
struct TimecodeView {
    clock: Entity<PlaybackClock>,
    _subscription: Subscription,
}

impl TimecodeView {
    fn new(state: &Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let clock = state.read(cx).playback_clock.clone();
        let subscription = cx.observe(&clock, |_, _, cx| cx.notify());
        Self {
            clock,
            _subscription: subscription,
        }
    }
}

impl Render for TimecodeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let clock = *self.clock.read(cx);
        div()
            .ml_2()
            .text_xs()
            .text_color(rgb(0xd4_d4_d8))
            .child(format!(
                "{} / {}",
                format_timecode(clock.position_secs),
                format_timecode(clock.duration_secs)
            ))
    }
}

/// Isolated video metadata, description, chapters, and download panel so GPUI can
/// `.cached(...)` its entire layout & text shaping across 60fps video frames.
struct WatchMetadataView {
    state: Entity<AppState>,
    _subscription: Subscription,
}

impl WatchMetadataView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            _subscription: subscription,
        }
    }

    fn render_metadata_panel(
        &self,
        watch: &WatchSession,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fg = cx.theme().foreground;
        let (position_secs, active_download) = {
            let app = self.state.read(cx);
            (app.player_snapshot.position_secs, app.active_download.clone())
        };

        let view_count = watch
            .details
            .as_ref()
            .and_then(|d| d.summary.view_count)
            .or_else(|| watch.initial_summary.as_ref().and_then(|s| s.view_count));
        let published_text = watch
            .details
            .as_ref()
            .and_then(|d| d.summary.published_text.clone())
            .or_else(|| {
                watch
                    .initial_summary
                    .as_ref()
                    .and_then(|s| s.published_text.clone())
            });
        let chapters: Vec<Chapter> = watch
            .details
            .as_ref()
            .map(|d| d.chapters.clone())
            .filter(|c| !c.is_empty())
            .or_else(|| watch.resolved.as_ref().map(|r| r.chapters.clone()))
            .unwrap_or_default();
        let description = watch
            .details
            .as_ref()
            .map(|d| d.description.clone())
            .unwrap_or_default();

        let channel_row = self.render_channel_subscribe_row(watch, cx);
        let actions_row = self.render_video_stats_actions_row(
            watch,
            view_count,
            published_text.as_deref(),
            cx,
        );
        let download_status = active_download
            .as_ref()
            .map(|dl| render_download_status_bar(dl, self.state.clone(), cx));
        let chapters_strip = (!chapters.is_empty())
            .then(|| self.render_chapters_strip(&chapters, position_secs, cx));
        let sponsor_bar = (!watch.sponsor_segments.is_empty())
            .then(|| self.render_sponsor_segments_bar(&watch.sponsor_segments, cx));

        v_flex()
            .debug_selector(|| "watch-metadata".to_owned())
            .w_full()
            .min_w_0()
            .gap_4()
            .pt_4()
            .child(
                div()
                    .w_full()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(fg)
                    .child(watch.display_title()),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_3()
                    .child(channel_row)
                    .child(actions_row),
            )
            .when_some(download_status, ParentElement::child)
            .when_some(chapters_strip, ParentElement::child)
            .when_some(sponsor_bar, ParentElement::child)
            .child(render_description_box(
                &description,
                view_count,
                published_text.as_deref(),
                watch.description_expanded,
                self.state.clone(),
                cx,
            ))
    }

    fn render_channel_subscribe_row(
        &self,
        watch: &WatchSession,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let channel_name = watch.display_channel_name();
        let channel_id = watch.display_channel_id();
        let channel_avatar = watch
            .details
            .as_ref()
            .and_then(|d| d.summary.channel_avatar_url.clone())
            .or_else(|| {
                watch
                    .initial_summary
                    .as_ref()
                    .and_then(|s| s.channel_avatar_url.clone())
            });
        let subscriber_text = watch
            .details
            .as_ref()
            .and_then(|d| d.subscriber_count_text.clone());
        let is_subscribed = channel_id
            .as_ref()
            .is_some_and(|cid| self.state.read(cx).subscribed_ids.contains(cid.as_str()));

        let state_ch = self.state.clone();
        let state_sub = self.state.clone();
        let channel_id_for_open = channel_id.clone();
        let channel_name_for_sub = channel_name.clone();

        h_flex()
            .min_w_0()
            .items_center()
            .gap_3()
            .child(
                v_flex()
                    .id("watch-channel-link")
                    .min_w_0()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        if let Some(cid) = channel_id_for_open.clone() {
                            state_ch.update(cx, |s, cx| s.open_channel(cid, cx));
                        }
                    })
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .truncate()
                            .child(if channel_name.is_empty() {
                                "Unknown Channel".to_owned()
                            } else {
                                channel_name
                            }),
                    )
                    .when_some(subscriber_text, |el, sub_txt| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(sub_txt),
                        )
                    }),
            )
            .when_some(channel_id, |el, cid| {
                el.child(render_toggle_action_button(
                    ToggleButtonSpec {
                        id: "watch-subscribe-btn",
                        active: is_subscribed,
                        icons: (IconName::BellCheck, IconName::Bell),
                        labels: ("Subscribed", "Subscribe"),
                        primary_when_active: false,
                    },
                    move |cx| {
                        state_sub.update(cx, |s, cx| {
                            s.toggle_subscribe(
                                cid.clone(),
                                channel_name_for_sub.clone(),
                                channel_avatar.clone(),
                                cx,
                            );
                        });
                    },
                ))
            })
    }

    fn render_video_stats_actions_row(
        &self,
        watch: &WatchSession,
        view_count: Option<u64>,
        published_text: Option<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (secondary, fg, muted) = {
            let theme = cx.theme();
            (theme.secondary, theme.foreground, theme.muted_foreground)
        };
        let (is_watch_later, is_liked, signed_in, is_downloading_current) = {
            let app = self.state.read(cx);
            (
                app.watch_later_ids.contains(watch.video_id.as_str()),
                app.liked_video_ids.contains(watch.video_id.as_str()),
                app.is_tv_signed_in(),
                app.active_download.as_ref().is_some_and(|dl| {
                    dl.video_id == watch.video_id
                        && matches!(dl.status, DownloadStatus::Downloading)
                }),
            )
        };

        let like_btn = render_like_button(
            watch.details.as_ref().and_then(|d| d.like_count),
            is_liked,
            signed_in,
            self.state.clone(),
        );

        let summary_for_wl = watch.summary_for_storage();
        let state_wl = self.state.clone();
        let wl_btn = render_toggle_action_button(
            ToggleButtonSpec {
                id: "watch-later-btn",
                active: is_watch_later,
                icons: (IconName::BookmarkCheck, IconName::Bookmark),
                labels: ("Saved", "Watch Later"),
                primary_when_active: true,
            },
            move |cx| {
                state_wl.update(cx, |s, cx| {
                    s.toggle_watch_later(&summary_for_wl, cx);
                });
            },
        );

        let dl_btn = self.render_download_dropdown(watch, is_downloading_current, cx);

        h_flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .when_some(view_count, |el, views| {
                el.child(render_stat_pill(format_views(views), secondary, fg))
            })
            .child(like_btn)
            .when_some(published_text.map(str::to_owned), |el, pub_txt| {
                el.child(render_stat_pill(pub_txt, secondary, muted))
            })
            .child(wl_btn)
            .child(dl_btn)
    }

    fn render_download_dropdown(
        &self,
        watch: &WatchSession,
        is_downloading_current: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let max_height = watch
            .resolved
            .as_ref()
            .and_then(|r| r.video_streams.iter().map(|s| s.height).max());
        let video_modes = DownloadMode::video_modes_for_max_height(max_height);
        let folder_label = compact_folder_label(&self.state.read(cx).download_dir());
        let video_id = watch.video_id.clone();
        let title = watch.display_title();
        let state = self.state.clone();

        let trigger = Button::new("watch-download-btn")
            .small()
            .icon(IconName::Download)
            .label(if is_downloading_current {
                "Downloading..."
            } else {
                "Download"
            })
            .dropdown_caret(true);
        let trigger = if is_downloading_current {
            trigger.primary()
        } else {
            trigger.secondary()
        };

        trigger.dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _window, _cx| {
            build_download_popup_menu(
                menu,
                &video_id,
                &title,
                &video_modes,
                &folder_label,
                &state,
            )
        })
    }

    fn render_chapters_strip(
        &self,
        chapters: &[Chapter],
        position_secs: f64,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let active_idx = chapters
            .iter()
            .enumerate()
            .rev()
            .find(|(_, ch)| ch.start_secs <= position_secs + 0.25)
            .map(|(i, _)| i);

        v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child(IconName::ListVideo)
                    .child(format!("CHAPTERS ({})", chapters.len())),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_1p5()
                    .children(chapters.iter().enumerate().map(|(idx, ch)| {
                        let st = self.state.clone();
                        let start = ch.start_secs;
                        let is_active = active_idx == Some(idx);
                        let label = format!("{} {}", format_timecode(start), ch.title);
                        let btn = Button::new(SharedString::from(format!("chapter-chip-{idx}")))
                            .max_w_full()
                            .xsmall()
                            .label(label)
                            .on_click(move |_, _, cx| {
                                let _ = st.read(cx).player.seek_absolute(start);
                            });
                        if is_active {
                            btn.primary()
                        } else {
                            btn.secondary()
                        }
                    })),
            )
    }

    fn render_sponsor_segments_bar(
        &self,
        segments: &[SponsorSegment],
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let sb_enabled = self.state.read(cx).settings.sponsorblock_enabled;

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded_xl()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.muted_foreground)
                            .child(IconName::ShieldCheck)
                            .child(format!("SPONSORBLOCK SEGMENTS ({})", segments.len())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if sb_enabled {
                                Hsla::from(rgb(0x22_c5_5e))
                            } else {
                                theme.muted_foreground
                            })
                            .child(if sb_enabled {
                                "Auto-skip active"
                            } else {
                                "Auto-skip paused"
                            }),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .children(segments.iter().enumerate().map(|(idx, seg)| {
                        let st = self.state.clone();
                        let start = seg.start_secs;
                        let color = rgb(seg.category.color_hex());
                        let label = format!(
                            "{} {}–{}",
                            seg.category.label(),
                            format_timecode(seg.start_secs),
                            format_timecode(seg.end_secs)
                        );
                        h_flex()
                            .id(SharedString::from(format!("sb-seg-{idx}")))
                            .items_center()
                            .gap_1p5()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .bg(theme.secondary)
                            .border_1()
                            .border_color(theme.border)
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = st.read(cx).player.seek_absolute(start);
                            })
                            .child(div().w(px(8.0)).h(px(8.0)).rounded_full().bg(color))
                            .child(div().text_xs().text_color(theme.foreground).child(label))
                    })),
            )
    }

}

fn is_watch_stacked_layout(app: &AppState, watch: &WatchSession, window: &Window) -> bool {
    let viewport_w = f32::from(window.viewport_size().width);
    let sidebar_w = if app.sidebar_collapsed { 64.0 } else { 232.0 };
    let content_w = (viewport_w - sidebar_w - 48.0).max(320.0);
    watch.theater_mode || content_w < 880.0
}

impl Render for WatchMetadataView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (watch_opt, stacked) = {
            let app = self.state.read(cx);
            let Some(watch) = &app.watch else {
                return v_flex().into_any_element();
            };
            let stacked = is_watch_stacked_layout(app, watch, window);
            (Some(watch.clone()), stacked)
        };

        let Some(watch) = watch_opt else {
            return v_flex().into_any_element();
        };

        let panel = self.render_metadata_panel(&watch, cx);
        if stacked {
            panel.into_any_element()
        } else {
            div()
                .id("watch-metadata-scroll")
                .size_full()
                .overflow_y_scroll()
                .pb_6()
                .child(panel)
                .into_any_element()
        }
    }
}

/// Isolated related-videos sidebar view so GPUI can `.cached(...)` its layout & paint
/// across 60fps `VideoViewport` frames instead of rebuilding 20 cards every frame.
struct WatchRelatedView {
    state: Entity<AppState>,
    _subscription: Subscription,
}

impl WatchRelatedView {
    fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            _subscription: subscription,
        }
    }

    fn render_related_card(
        &self,
        idx: usize,
        video: VideoSummary,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let cached_thumb = self.state.read(cx).images.get_cached(&video.thumbnail_url);
        let state_open = self.state.clone();
        let video_for_click = video.clone();
        let title_for_tooltip = SharedString::from(video.title.clone());

        let meta_line = build_related_meta(&video);
        let badge_text = if video.is_live {
            Some(("LIVE".to_owned(), true))
        } else {
            video.duration_secs.map(|d| (format_duration(d), false))
        };

        h_flex()
            .id(SharedString::from(format!("related-card-{idx}")))
            .debug_selector(move || format!("related-card-{idx}"))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .items_center()
            .overflow_hidden()
            .gap_3()
            .p_2()
            .rounded_xl()
            .bg(theme.sidebar)
            .border_1()
            .border_color(theme.border)
            .hover(|s| s.bg(theme.secondary))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                let vid = video_for_click.id.clone();
                let summary = video_for_click.clone();
                state_open.update(cx, |s, cx| s.open_video(vid, Some(summary), cx));
            })
            .child(render_related_thumbnail(
                cached_thumb,
                badge_text,
                video.is_members_only,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .id(SharedString::from(format!("related-title-{idx}")))
                            .w_full()
                            .min_w_0()
                            .overflow_hidden()
                            .text_sm()
                            .line_height(px(19.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .line_clamp(2)
                            .text_ellipsis()
                            .tooltip(move |window, cx| {
                                build_title_tooltip(title_for_tooltip.clone(), window, cx)
                            })
                            .child(video.title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(video.channel_name),
                    )
                    .when(!meta_line.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(meta_line),
                        )
                    }),
            )
    }
    fn trigger_missing_thumbnails(&self, related: &[VideoSummary], cx: &mut Context<Self>) {
        let urls_to_load: Vec<String> = {
            let app = self.state.read(cx);
            app.images.ensure_min_capacity(related.len() + 16);
            related
                .iter()
                .filter(|v| {
                    !v.thumbnail_url.is_empty() && app.images.get_cached(&v.thumbnail_url).is_none()
                })
                .map(|v| v.thumbnail_url.clone())
                .collect()
        };
        if !urls_to_load.is_empty() {
            self.state.update(cx, |s, cx| {
                for url in &urls_to_load {
                    s.trigger_image_load(url, cx);
                }
            });
        }
    }
}

impl Render for WatchRelatedView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (related, loading_details, stacked) = {
            let app = self.state.read(cx);
            let Some(watch) = &app.watch else {
                return v_flex().into_any_element();
            };
            let stacked = is_watch_stacked_layout(app, watch, window);
            let related = watch
                .details
                .as_ref()
                .map(|d| d.related.clone())
                .unwrap_or_default();
            (related, watch.loading_details, stacked)
        };

        self.trigger_missing_thumbnails(&related, cx);

        let theme = cx.theme();
        let fg = theme.foreground;
        let muted = theme.muted_foreground;
        let sidebar = theme.sidebar;
        let border = theme.border;

        let related_cards: Vec<_> = related
            .iter()
            .enumerate()
            .map(|(idx, video)| self.render_related_card(idx, video.clone(), cx))
            .collect();

        let list = v_flex()
            .w_full()
            .min_w_0()
            .gap_3()
            .pb_4()
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::BOLD)
                            .text_color(fg)
                            .child("Up Next"),
                    )
                    .when(!related.is_empty(), |el| {
                        el.child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(format!("{} videos", related.len())),
                        )
                    }),
            )
            .when(related.is_empty(), |el| {
                el.child(
                    div()
                        .p_4()
                        .rounded_xl()
                        .bg(sidebar)
                        .border_1()
                        .border_color(border)
                        .text_sm()
                        .text_color(muted)
                        .child(if loading_details {
                            "Loading related videos..."
                        } else {
                            "No related videos available."
                        }),
                )
            })
            .children(related_cards);

        if stacked {
            list.debug_selector(|| "watch-related".to_owned())
                .into_any_element()
        } else {
            div()
                .id("watch-related-scroll")
                .debug_selector(|| "watch-related".to_owned())
                .size_full()
                .overflow_y_scroll()
                .child(list)
                .into_any_element()
        }
    }
}

#[derive(Clone, Copy)]
enum MenuKind {
    Speed,
    Subtitle,
    Quality,
}

#[derive(Clone, Copy)]
struct ToggleButtonSpec {
    id: &'static str,
    active: bool,
    icons: (IconName, IconName),
    labels: (&'static str, &'static str),
    primary_when_active: bool,
}

fn render_toggle_action_button(
    spec: ToggleButtonSpec,
    on_click: impl Fn(&mut gpui::App) + 'static,
) -> Button {
    let btn = Button::new(spec.id)
        .small()
        .icon(if spec.active {
            spec.icons.0
        } else {
            spec.icons.1
        })
        .label(if spec.active {
            spec.labels.0
        } else {
            spec.labels.1
        })
        .on_click(move |_, _, cx| on_click(cx));
    let use_primary = if spec.primary_when_active {
        spec.active
    } else {
        !spec.active
    };
    if use_primary {
        btn.primary()
    } else {
        btn.secondary()
    }
}

fn render_stat_pill(text: String, bg: Hsla, fg: Hsla) -> impl IntoElement {
    div()
        .px_2p5()
        .py_1()
        .rounded_md()
        .bg(bg)
        .text_xs()
        .text_color(fg)
        .child(text)
}

fn render_related_thumbnail(
    cached_thumb: Option<Arc<gpui::RenderImage>>,
    badge_text: Option<(String, bool)>,
    is_members_only: bool,
) -> impl IntoElement {
    div()
        .relative()
        .w(px(152.0))
        .h(px(86.0))
        .flex_shrink_0()
        .rounded_lg()
        .overflow_hidden()
        .bg(rgb(0x18_18_1b))
        .child(
            canvas(
                |bounds, _, _| bounds,
                move |bounds, _, window, _| {
                    if let Some(img) = &cached_thumb {
                        let frame_size = img.size(0);
                        let img_bounds = compute_fitted_bounds(
                            bounds,
                            frame_size.width.0.max(1) as f32,
                            frame_size.height.0.max(1) as f32,
                            FitMode::Cover,
                        );
                        let _ = window.paint_image(
                            bounds,
                            img_bounds,
                            Corners::all(px(6.0)),
                            Arc::clone(img),
                            0,
                            false,
                        );
                    }
                },
            )
            .size_full(),
        )
        .when(is_members_only, |el| {
            el.child(render_members_only_badge(px(4.0)))
        })
        .when_some(badge_text, |el, (label, is_live)| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(4.0))
                    .right(px(4.0))
                    .px_1p5()
                    .py(px(1.0))
                    .rounded_sm()
                    .bg(if is_live {
                        rgba(0xdc_26_26_ee)
                    } else {
                        rgba(0x09_09_0b_d9)
                    })
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xff_ff_ff))
                    .child(label),
            )
        })
}

impl WatchView {
    fn render_stacked_watch(&self, player_card: Div) -> gpui::AnyElement {
        let primary_column = v_flex()
            .debug_selector(|| "watch-primary".to_owned())
            .flex_1()
            .min_w_0()
            .child(player_card)
            .child(self.metadata_view.clone());

        div()
            .id("watch-main-scroll")
            .debug_selector(|| "watch-scroll".to_owned())
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_6()
                    .pb_8()
                    .child(primary_column)
                    .child(self.related_view.clone()),
            )
            .into_any_element()
    }

    fn render_wide_watch(&self, player_card: Div) -> gpui::AnyElement {
        let primary_column = v_flex()
            .debug_selector(|| "watch-primary".to_owned())
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(player_card)
            .child(
                self.metadata_view
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_h_0().w_full()),
            );

        div()
            .id("watch-main-scroll")
            .debug_selector(|| "watch-scroll".to_owned())
            .size_full()
            .p_6()
            .child(
                h_flex()
                    .size_full()
                    .min_w_0()
                    .gap_6()
                    .items_start()
                    .child(primary_column)
                    .child(
                        self.related_view.clone().cached(
                            StyleRefinement::default()
                                .w(px(340.0))
                                .h_full()
                                .flex_shrink_0(),
                        ),
                    ),
            )
            .into_any_element()
    }
}

impl Render for WatchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (watch_opt, is_fullscreen, sidebar_collapsed) = {
            let app = self.state.read(cx);
            (
                app.watch.as_ref().map(|w| self.collect_stage_meta(w)),
                app.is_fullscreen,
                app.sidebar_collapsed,
            )
        };

        let Some(watch) = watch_opt else {
            return self.render_empty_state(cx).into_any_element();
        };

        if is_fullscreen {
            return v_flex()
                .size_full()
                .bg(rgb(0x00_00_00))
                .child(self.render_video_stage(&watch, None, false, cx))
                .child(self.render_controls_bar(&watch, true, false, cx))
                .into_any_element();
        }

        let viewport_w = f32::from(window.viewport_size().width);
        let viewport_h = f32::from(window.viewport_size().height);
        let sidebar_w = if sidebar_collapsed { 64.0 } else { 232.0 };
        let content_w = (viewport_w - sidebar_w - 48.0).max(320.0);
        let stacked_layout = watch.theater_mode || content_w < 880.0;
        let primary_w = if stacked_layout {
            content_w
        } else {
            (content_w - 340.0 - 24.0).max(360.0)
        };
        let available_h = (viewport_h - 104.0).max(360.0);
        let max_wide_stage_h = (available_h - 190.0).clamp(240.0, 540.0);
        let stage_height = if stacked_layout {
            (primary_w * 9.0 / 16.0).clamp(320.0, 620.0)
        } else {
            (primary_w * 9.0 / 16.0).clamp(240.0, max_wide_stage_h)
        };

        let player_card = v_flex()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .rounded_xl()
            .overflow_hidden()
            .shadow_md()
            .child(self.render_video_stage(&watch, Some(stage_height), true, cx))
            .child(self.render_controls_bar(&watch, false, true, cx));

        if stacked_layout {
            self.render_stacked_watch(player_card)
        } else {
            self.render_wide_watch(player_card)
        }
    }
}

fn render_description_box(
    description: &str,
    view_count: Option<u64>,
    published_text: Option<&str>,
    expanded: bool,
    state: Entity<AppState>,
    cx: &Context<WatchMetadataView>,
) -> impl IntoElement {
    let theme = cx.theme();
    let trimmed = description.trim();
    let is_long = trimmed.chars().count() > 260 || trimmed.lines().count() > 4;
    let display_text = if trimmed.is_empty() {
        "No description available.".to_owned()
    } else if expanded || !is_long {
        trimmed.to_owned()
    } else {
        let mut snippet: String = trimmed.chars().take(260).collect();
        let lines: Vec<&str> = snippet.lines().take(4).collect();
        snippet = lines.join("\n");
        snippet.push_str("...");
        snippet
    };

    let mut header_parts = Vec::new();
    if let Some(views) = view_count {
        header_parts.push(format_views(views));
    }
    if let Some(pub_txt) = published_text
        && !pub_txt.is_empty()
    {
        header_parts.push(pub_txt.to_owned());
    }
    let header_line = header_parts.join(" · ");

    v_flex()
        .debug_selector(|| "watch-description".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_2()
        .p_4()
        .rounded_xl()
        .bg(theme.secondary)
        .border_1()
        .border_color(theme.border)
        .when(!header_line.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .child(header_line),
            )
        })
        .child(
            div()
                .w_full()
                .text_sm()
                .text_color(if trimmed.is_empty() {
                    theme.muted_foreground
                } else {
                    theme.foreground
                })
                .child(display_text),
        )
        .when(is_long, |el| {
            el.child(
                h_flex().pt_1().child(
                    Button::new("toggle-description")
                        .ghost()
                        .xsmall()
                        .icon(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .label(if expanded { "Show less" } else { "Show more" })
                        .on_click(move |_, _, cx| {
                            state.update(cx, |s, cx| {
                                if let Some(w) = &mut s.watch {
                                    w.description_expanded = !w.description_expanded;
                                    cx.notify();
                                }
                            });
                        }),
                ),
            )
        })
}

fn compact_folder_label(path: &std::path::Path) -> String {
    if let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
        && let Ok(rel) = path.strip_prefix(&home)
    {
        return if rel.as_os_str().is_empty() {
            "~".to_owned()
        } else {
            format!("~/{}", rel.display())
        };
    }
    path.display().to_string()
}

fn open_download_folder_picker(state: &Entity<AppState>, window: &mut Window, cx: &mut gpui::App) {
    let prompt_rx = cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose Download Folder".into()),
    });
    let state = state.clone();
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = prompt_rx.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            state.update(cx, |s, cx| s.set_download_dir(&dir, cx));
        })
        .detach();
}

fn build_download_popup_menu(
    mut menu: PopupMenu,
    video_id: &rutube_core::VideoId,
    title: &str,
    video_modes: &[DownloadMode],
    folder_label: &str,
    state: &Entity<AppState>,
) -> PopupMenu {
    menu = menu.min_w(px(250.0)).label("Video (no ffmpeg required)");
    for &mode in video_modes {
        let vid = video_id.clone();
        let ttl = title.to_owned();
        let st = state.clone();
        menu = menu.item(
            PopupMenuItem::new(mode.label())
                .icon(IconName::Download)
                .on_click(move |_, _, cx| {
                    let vid = vid.clone();
                    let ttl = ttl.clone();
                    st.update(cx, |s, cx| s.start_download(vid, ttl, mode, cx));
                }),
        );
    }

    let vid_audio = video_id.clone();
    let ttl_audio = title.to_owned();
    let st_audio = state.clone();
    let st_folder = state.clone();

    menu.separator()
        .item(
            PopupMenuItem::new(DownloadMode::AudioOnly.label())
                .icon(IconName::Volume2)
                .on_click(move |_, _, cx| {
                    let vid = vid_audio.clone();
                    let ttl = ttl_audio.clone();
                    st_audio.update(cx, |s, cx| {
                        s.start_download(vid, ttl, DownloadMode::AudioOnly, cx);
                    });
                }),
        )
        .separator()
        .label(format!("Save to: {folder_label}"))
        .item(
            PopupMenuItem::new("Change Folder...")
                .icon(IconName::FolderOpen)
                .on_click(move |_, window, cx| {
                    open_download_folder_picker(&st_folder, window, cx);
                }),
        )
        .separator()
        .label("Authorized content only")
}

fn render_like_button(
    like_count: Option<u64>,
    is_liked: bool,
    oauth_signed_in: bool,
    state: Entity<AppState>,
) -> Button {
    let like_label = like_count.map_or_else(
        || {
            if is_liked {
                "Liked".to_owned()
            } else {
                "Like".to_owned()
            }
        },
        format_compact_count,
    );
    let btn = Button::new("watch-like-btn")
        .small()
        .icon(IconName::ThumbsUp)
        .label(like_label)
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| {
                s.rate_current_video(VideoRating::Like, cx);
            });
        });
    if is_liked {
        btn.primary()
    } else if oauth_signed_in {
        btn.secondary()
    } else {
        btn.ghost()
    }
}

fn format_download_detail(download: &ActiveDownload) -> String {
    match &download.status {
        DownloadStatus::Downloading => {
            let mut parts = Vec::new();
            if let Some(pct) = download.percent {
                parts.push(format!("{pct:.0}%"));
            }
            if let Some(speed) = &download.speed {
                parts.push(speed.clone());
            }
            if let Some(eta) = &download.eta {
                parts.push(format!("ETA {eta}"));
            }
            if parts.is_empty() {
                "Preparing download...".to_owned()
            } else {
                parts.join(" · ")
            }
        }
        DownloadStatus::Completed(path) => path
            .file_name()
            .and_then(|n| n.to_str())
            .map_or_else(|| path.display().to_string(), ToOwned::to_owned),
        DownloadStatus::Failed(err) => err.clone(),
    }
}

fn render_download_status_actions(
    status: &DownloadStatus,
    state: Entity<AppState>,
) -> impl IntoElement {
    let mut row = h_flex().items_center().gap_1p5().flex_shrink_0();
    match status {
        DownloadStatus::Downloading => {
            row = row.child(
                Button::new("watch-dl-cancel")
                    .xsmall()
                    .ghost()
                    .icon(IconName::X)
                    .label("Cancel")
                    .on_click(move |_, _, cx| {
                        state.update(cx, AppState::cancel_download);
                    }),
            );
        }
        DownloadStatus::Completed(path) => {
            let path_for_reveal = path.clone();
            row = row
                .child(
                    Button::new("watch-dl-reveal")
                        .xsmall()
                        .primary()
                        .icon(IconName::FolderOpen)
                        .label("Open Folder")
                        .on_click(move |_, _, _| {
                            reveal_in_file_manager(&path_for_reveal);
                        }),
                )
                .child(
                    Button::new("watch-dl-dismiss")
                        .xsmall()
                        .ghost()
                        .icon(IconName::X)
                        .on_click(move |_, _, cx| {
                            state.update(cx, AppState::dismiss_download);
                        }),
                );
        }
        DownloadStatus::Failed(_) => {
            row = row.child(
                Button::new("watch-dl-dismiss")
                    .xsmall()
                    .ghost()
                    .icon(IconName::X)
                    .label("Dismiss")
                    .on_click(move |_, _, cx| {
                        state.update(cx, AppState::dismiss_download);
                    }),
            );
        }
    }
    row
}

fn render_download_status_bar(
    download: &ActiveDownload,
    state: Entity<AppState>,
    cx: &Context<WatchMetadataView>,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let headline = match &download.status {
        DownloadStatus::Downloading => format!("Downloading ({}) — {}", download.mode.short_label(), download.title),
        DownloadStatus::Completed(_) => format!("Downloaded ({}) — {}", download.mode.short_label(), download.title),
        DownloadStatus::Failed(_) => format!("Download failed — {}", download.title),
    };
    let headline_color = match &download.status {
        DownloadStatus::Downloading => theme.foreground,
        DownloadStatus::Completed(_) => Hsla::from(rgb(0x22_c5_5e)),
        DownloadStatus::Failed(_) => Hsla::from(rgb(0xf8_71_71)),
    };
    let detail = format_download_detail(download);
    let show_bar = !matches!(download.status, DownloadStatus::Failed(_));
    let pct_fraction = (download.percent.unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
    let bar_color = if matches!(download.status, DownloadStatus::Completed(_)) {
        Hsla::from(rgb(0x22_c5_5e))
    } else {
        Hsla::from(rgb(0xef_44_44))
    };

    v_flex()
        .debug_selector(|| "watch-download-status".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_2()
        .p_3()
        .rounded_xl()
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(headline_color)
                                .truncate()
                                .child(headline),
                        )
                        .child(
                            div()
                                .w_full()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(detail),
                        ),
                )
                .child(render_download_status_actions(&download.status, state)),
        )
        .when(show_bar, |el| {
            el.child(
                div()
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .bg(theme.secondary)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(relative(pct_fraction))
                            .rounded_full()
                            .bg(bar_color),
                    ),
            )
        })
}

fn format_speed(speed: f64) -> String {
    if (speed - speed.round()).abs() < 0.01 {
        format!("{}x", speed.round() as i32)
    } else {
        let s = format!("{speed:.2}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed}x")
    }
}

fn build_related_meta(video: &VideoSummary) -> String {
    let mut parts = Vec::new();
    if let Some(views) = video.view_count {
        parts.push(format_views(views));
    }
    if let Some(published) = &video.published_text
        && !published.is_empty()
    {
        parts.push(published.clone());
    }
    parts.join(" · ")
}

fn render_loading_poster_overlay(poster_img: Option<Arc<gpui::RenderImage>>) -> impl IntoElement {
    let mut overlay = div()
        .id("watch-loading-overlay")
        .absolute()
        .inset_0()
        .bg(rgb(0x00_00_00))
        .overflow_hidden();

    if let Some(img) = poster_img {
        overlay = overlay.child(
            canvas(
                |bounds, _window, _cx| bounds,
                move |bounds, _, window, _cx| {
                    let frame_size = img.size(0);
                    let target = compute_fitted_bounds(
                        bounds,
                        frame_size.width.0.max(1) as f32,
                        frame_size.height.0.max(1) as f32,
                        FitMode::Contain,
                    );
                    let _ = window.paint_image(
                        bounds,
                        target,
                        Corners::default(),
                        Arc::clone(&img),
                        0,
                        false,
                    );
                },
            )
            .size_full(),
        );
    }

    overlay.child(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x09_09_0b_99))
            .child(
                div()
                    .px_4()
                    .py_2()
                    .rounded_lg()
                    .bg(rgba(0x18_18_1b_e6))
                    .border_1()
                    .border_color(rgba(0xff_ff_ff_22))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xf4_f4_f5))
                    .child("Loading ad-free stream..."),
            ),
    )
}
