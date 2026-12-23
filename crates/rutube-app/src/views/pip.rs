use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window,
    div, px, rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{PlaybackStatus, format_timecode};

use super::common::{render_play_pause_button, volume_icon_for};
use crate::actions::{
    APP_KEY_CONTEXT, EscapeOverlay, QuitApp, SeekBackwardLong, SeekBackwardShort, SeekForwardLong,
    SeekForwardShort, ToggleMute, TogglePip, TogglePlayPause, VolumeDown, VolumeUp,
};
use crate::state::AppState;
use crate::video_viewport::VideoViewport;

/// Floating always-on-top Picture-in-Picture window sharing the live `MpvPlayer` instance.
pub struct PipWindowView {
    state: Entity<AppState>,
    viewport: Entity<VideoViewport>,
    focus_handle: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl PipWindowView {
    pub fn new(state: Entity<AppState>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let player = state.read(cx).player.clone();
        let viewport = cx.new(|cx| VideoViewport::new(player, cx));
        let focus_handle = cx.focus_handle();
        let state_sub = cx.observe(&state, |_, _, cx| cx.notify());

        Self {
            state,
            viewport,
            focus_handle,
            _subscriptions: vec![state_sub],
        }
    }

    fn attach_actions(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_action(cx.listener(|this, _: &TogglePlayPause, _, cx| {
            let _ = this.state.read(cx).player.toggle_pause();
        }))
        .on_action(cx.listener(|this, _: &SeekBackwardShort, _, cx| {
            let _ = this.state.read(cx).player.seek_relative(-5.0);
        }))
        .on_action(cx.listener(|this, _: &SeekForwardShort, _, cx| {
            let _ = this.state.read(cx).player.seek_relative(5.0);
        }))
        .on_action(cx.listener(|this, _: &SeekBackwardLong, _, cx| {
            let _ = this.state.read(cx).player.seek_relative(-10.0);
        }))
        .on_action(cx.listener(|this, _: &SeekForwardLong, _, cx| {
            let _ = this.state.read(cx).player.seek_relative(10.0);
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
        .on_action(cx.listener(|_, _: &TogglePip, window, _| window.remove_window()))
        .on_action(cx.listener(|_, _: &EscapeOverlay, window, _| window.remove_window()))
        .on_action(cx.listener(|this, _: &QuitApp, _, cx| {
            this.state.read(cx).player.shutdown();
            cx.quit();
        }))
    }

    fn render_controls_bar(&self, cx: &Context<Self>) -> impl IntoElement {
        let app = self.state.read(cx);
        let snap = app.player_snapshot.clone();
        let is_playing = snap.status == PlaybackStatus::Playing;
        let is_muted = snap.muted || snap.volume <= 0.001;
        let title = app.watch.as_ref().map_or_else(
            || "RuTube PiP".to_owned(),
            crate::state::WatchSession::display_title,
        );
        let timecode = format!(
            "{} / {}",
            format_timecode(snap.position_secs),
            format_timecode(snap.duration_secs)
        );
        let st_restore = self.state.clone();

        h_flex()
            .debug_selector(|| "pip-controls".to_owned())
            .w_full()
            .min_w_0()
            .h(px(40.0))
            .px_2p5()
            .gap_1p5()
            .items_center()
            .justify_between()
            .bg(rgb(0x11_11_14))
            .border_t_1()
            .border_color(rgba(0xff_ff_ff_18))
            .child(self.render_transport_buttons(is_playing, is_muted, snap.volume))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .px_1()
                    .child(
                        div()
                            .w_full()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0xf4_f4_f5))
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_xs()
                            .text_color(rgb(0xa1_a1_aa))
                            .truncate()
                            .child(timecode),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("pip-restore-main")
                            .secondary()
                            .xsmall()
                            .icon(IconName::Maximize)
                            .on_click(move |_, window, cx| {
                                // Mark main window as opening before closing PiP so
                                // `on_window_closed` does not pause video output or quit.
                                AppState::trigger_focus_main(&st_restore, cx);
                                window.remove_window();
                            }),
                    )
                    .child(
                        Button::new("pip-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
    }

    fn render_transport_buttons(
        &self,
        is_playing: bool,
        is_muted: bool,
        volume: f64,
    ) -> impl IntoElement {
        let st_back = self.state.clone();
        let st_fwd = self.state.clone();
        let st_mute = self.state.clone();

        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_1()
            .child(render_play_pause_button(
                "pip-play-pause",
                is_playing,
                true,
                true,
                self.state.clone(),
            ))
            .child(
                Button::new("pip-back-10")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RotateCcw)
                    .on_click(move |_, _, cx| {
                        let _ = st_back.read(cx).player.seek_relative(-10.0);
                    }),
            )
            .child(
                Button::new("pip-fwd-10")
                    .ghost()
                    .xsmall()
                    .icon(IconName::RotateCw)
                    .on_click(move |_, _, cx| {
                        let _ = st_fwd.read(cx).player.seek_relative(10.0);
                    }),
            )
            .child(
                Button::new("pip-mute")
                    .ghost()
                    .xsmall()
                    .icon(volume_icon_for(is_muted, volume))
                    .on_click(move |_, _, cx| st_mute.update(cx, AppState::toggle_mute)),
            )
    }
}

impl Focusable for PipWindowView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PipWindowView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let st_stage = self.state.clone();
        let root = v_flex()
            .debug_selector(|| "pip-window".to_owned())
            .key_context(APP_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(rgb(0x09_09_0b))
            .text_color(rgb(0xf4_f4_f5));

        Self::attach_actions(root, cx)
            .child(
                div()
                    .id("pip-video-stage")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(rgb(0x00_00_00))
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let _ = st_stage.read(cx).player.toggle_pause();
                    })
                    .child(self.viewport.clone()),
            )
            .child(self.render_controls_bar(cx))
    }
}
