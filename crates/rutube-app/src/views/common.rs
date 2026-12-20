use std::path::Path;

use gpui::{
    AnyView, App, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::Sizable;
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::theme::ActiveTheme;
use gpui_component::tooltip::Tooltip;
use gpui_kit_assets::IconName;
use rutube_core::{ChannelId, VideoSummary};

use crate::state::AppState;

/// Shared fluent conditional helper for view builders.
pub trait ViewFluentExt: Sized {
    #[must_use]
    fn when(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }

    #[must_use]
    fn when_some<T>(self, opt: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        if let Some(val) = opt { f(self, val) } else { self }
    }
}

impl<T> ViewFluentExt for T {}

/// Shared Floating Picture-in-Picture toggle button used in Watch controls and Mini-Player.
pub fn render_pip_toggle_button(
    id: &'static str,
    label: Option<&'static str>,
    state: Entity<AppState>,
    pip_open: bool,
) -> Button {
    let mut btn = Button::new(id)
        .small()
        .icon(IconName::PictureInPicture2)
        .on_click(move |_, _, cx| {
            AppState::trigger_toggle_pip(&state, cx);
        });
    if let Some(text) = label {
        btn = btn.label(text);
    }
    if pip_open { btn.primary() } else { btn.ghost() }
}

/// Shared Play / Pause transport button used across Watch, Mini-Player, and `PiP`.
pub fn render_play_pause_button(
    id: &'static str,
    is_playing: bool,
    xsmall: bool,
    primary: bool,
    state: Entity<AppState>,
) -> Button {
    let btn = Button::new(id)
        .icon(if is_playing {
            IconName::Pause
        } else {
            IconName::Play
        })
        .on_click(move |_, _, cx| {
            let _ = state.read(cx).player.toggle_pause();
        });
    let btn = if xsmall { btn.xsmall() } else { btn.small() };
    if primary {
        btn.primary()
    } else {
        btn.secondary()
    }
}

/// Shared compact Watch Later bookmark toggle button for video and history cards.
pub fn render_watch_later_button(
    id: SharedString,
    is_saved: bool,
    video: VideoSummary,
    state: Entity<AppState>,
) -> Button {
    let btn = Button::new(id)
        .xsmall()
        .icon(IconName::Bookmark)
        .on_click(move |_, _, cx| {
            state.update(cx, |s, cx| s.toggle_watch_later(&video, cx));
        });
    if is_saved { btn.primary() } else { btn.ghost() }
}

/// Shared clickable channel name text element for video and history cards.
pub fn render_channel_link(
    id: SharedString,
    channel_id: Option<ChannelId>,
    channel_name: String,
    state: &Entity<AppState>,
    cx: &App,
) -> gpui::AnyElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    if let Some(cid) = channel_id {
        let st = state.clone();
        div()
            .id(id)
            .cursor_pointer()
            .text_xs()
            .text_color(muted)
            .hover(move |s| s.text_color(fg))
            .truncate()
            .on_click(move |_, _, cx| {
                let cid = cid.clone();
                st.update(cx, |s, cx| s.open_channel(cid, cx));
            })
            .child(channel_name)
            .into_any_element()
    } else {
        div()
            .text_xs()
            .text_color(muted)
            .truncate()
            .child(channel_name)
            .into_any_element()
    }
}

/// Builds a multi-line wrapped hover tooltip for truncated video titles.
pub fn build_title_tooltip(
    title: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    Tooltip::new(title.into())
        .max_w(px(360.0))
        .whitespace_normal()
        .build(window, cx)
}

/// Returns the appropriate volume icon for the current volume / mute state.
pub fn volume_icon_for(is_muted: bool, volume: f64) -> IconName {
    if is_muted {
        IconName::VolumeX
    } else if volume < 0.5 {
        IconName::Volume1
    } else {
        IconName::Volume2
    }
}

/// Reveals a downloaded file in the OS file manager, or opens the folder directly.
pub fn reveal_in_file_manager(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("/usr/bin/open");
        if path.is_file() {
            cmd.arg("-R").arg(path);
        } else {
            cmd.arg(path);
        }
        let _ = cmd.spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if path.is_file() {
            cmd.arg(format!("/select,{}", path.display()));
        } else {
            cmd.arg(path);
        }
        let _ = cmd.spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let target = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}
