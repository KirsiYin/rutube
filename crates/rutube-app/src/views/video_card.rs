use std::sync::Arc;

use gpui::{
    App, Context, Corners, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement, Styled, canvas, div, px, relative, rgb, rgba,
};
use gpui_component::theme::ActiveTheme;
use gpui_component::{Icon, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{VideoSummary, format_duration, format_views};

use super::common::{
    build_title_tooltip, render_channel_link, render_watch_later_button,
};
use crate::state::AppState;
use crate::video_viewport::{FitMode, compute_fitted_bounds};

pub const GRID_GAP_PX: f32 = 20.0;
pub const GRID_MIN_CARD_WIDTH_PX: f32 = 280.0;
pub const GRID_MAX_COLUMNS: usize = 6;

/// Computed responsive column count and fluid 16:9 card sizing for video grids.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResponsiveGridMetrics {
    pub columns: usize,
    pub card_width: f32,
    pub thumb_height: f32,
}

/// Computes the optimal column count and fluid 16:9 thumbnail height so cards smoothly scale
/// to fill 100% of `available_width` with zero dead right-side gutter.
pub fn compute_responsive_grid(available_width: f32) -> ResponsiveGridMetrics {
    let avail = available_width.max(GRID_MIN_CARD_WIDTH_PX);
    let cols = (((avail + GRID_GAP_PX) / (GRID_MIN_CARD_WIDTH_PX + GRID_GAP_PX)).floor() as usize)
        .clamp(1, GRID_MAX_COLUMNS);
    let total_gaps = GRID_GAP_PX * cols.saturating_sub(1) as f32;
    let card_width = ((avail - total_gaps) / cols as f32).max(200.0);
    let thumb_height = (card_width * 9.0 / 16.0).round();
    ResponsiveGridMetrics {
        columns: cols,
        card_width,
        thumb_height,
    }
}

/// Renders an image thumbnail box using the async `ImageLoader` cache.
pub fn render_thumbnail_box(
    state: &Entity<AppState>,
    url: &str,
    width: Pixels,
    height: Pixels,
    cx: &mut App,
) -> impl IntoElement + use<> {
    render_rounded_image_box(state, url, width, height, px(10.0), cx)
}

/// Renders a fluid full-width thumbnail box (`w_full` × `height`) for responsive video grids.
pub fn render_fluid_thumbnail_box(
    state: &Entity<AppState>,
    url: &str,
    height: Pixels,
    cx: &mut App,
) -> impl IntoElement + use<> {
    render_image_container(state, url, None, height, px(10.0), cx)
}

/// Renders an async-loaded image inside a rounded container of the given size and corner radius.
pub fn render_rounded_image_box(
    state: &Entity<AppState>,
    url: &str,
    width: Pixels,
    height: Pixels,
    radius: Pixels,
    cx: &mut App,
) -> impl IntoElement + use<> {
    render_image_container(state, url, Some(width), height, radius, cx)
}

fn render_image_container(
    state: &Entity<AppState>,
    url: &str,
    width: Option<Pixels>,
    height: Pixels,
    radius: Pixels,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let cached = if url.is_empty() {
        None
    } else {
        state.read(cx).images.get_cached(url)
    };

    if cached.is_none() && !url.is_empty() {
        state.update(cx, |s, cx| s.trigger_image_load(url, cx));
    }

    let theme = cx.theme();
    let placeholder_bg = theme.secondary;
    let placeholder_icon_color = theme.muted_foreground;

    let container = match width {
        Some(w) => div().w(w),
        None => div().w_full(),
    };
    let mut container = container
        .h(height)
        .flex_shrink_0()
        .rounded(radius)
        .overflow_hidden()
        .bg(placeholder_bg)
        .flex()
        .items_center()
        .justify_center();

    if let Some(img) = cached {
        container = container.child(
            canvas(
                move |bounds, _window, _cx| bounds,
                move |bounds, _, window, _cx| {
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
                        Corners::all(radius),
                        Arc::clone(&img),
                        0,
                        false,
                    );
                },
            )
            .size_full(),
        );
    } else {
        container = container.child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size_full()
                .bg(rgba(0x00_00_00_18))
                .child(
                    Icon::new(IconName::Play)
                        .size(px(22.0))
                        .text_color(placeholder_icon_color),
                ),
        );
    }

    container
}

/// Renders a YouTube-style video card with 16:9 thumbnail, duration/live/short
/// badge, optional resume progress bar, clickable title & channel, and Watch Later toggle.
pub fn render_video_card<V: 'static>(
    state: &Entity<AppState>,
    video: &VideoSummary,
    id_prefix: &str,
    idx: usize,
    resume_fraction: Option<f32>,
    thumb_height: Pixels,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let is_saved = state.read(cx).watch_later_ids.contains(video.id.as_str());
    let thumb_id = SharedString::from(format!("{id_prefix}-thumb-{idx}"));
    let thumb_box =
        render_video_card_thumbnail(state, video, thumb_id, resume_fraction, thumb_height, cx);

    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let title_el = render_video_card_title(state, video, id_prefix, idx, cx);
    let channel_el = render_channel_link(
        SharedString::from(format!("{id_prefix}-ch-{idx}")),
        video.channel_id.clone(),
        video.channel_name.clone(),
        state,
        cx,
    );
    let wl_btn = render_watch_later_button(
        SharedString::from(format!("{id_prefix}-wl-{idx}")),
        is_saved,
        video.clone(),
        state.clone(),
    );

    let card_sel = format!("{id_prefix}-card-{idx}");
    v_flex()
        .debug_selector(move || card_sel.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .overflow_hidden()
        .gap_2()
        .rounded_xl()
        .child(thumb_box)
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .px_0p5()
                .gap_1()
                .child(title_el)
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_start()
                        .justify_between()
                        .gap_2()
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(channel_el)
                                .child(
                                    div()
                                        .w_full()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(format_video_meta(video)),
                                ),
                        )
                        .child(div().flex_shrink_0().child(wl_btn)),
                ),
        )
}

fn render_video_card_title<V: 'static>(
    state: &Entity<AppState>,
    video: &VideoSummary,
    id_prefix: &str,
    idx: usize,
    cx: &Context<V>,
) -> impl IntoElement + use<V> {
    let theme = cx.theme();
    let fg = theme.foreground;
    let hover_bg = theme.secondary;
    let video_for_title = video.clone();
    let title_for_tooltip = SharedString::from(video.title.clone());
    let state_for_title = state.clone();

    div()
        .id(SharedString::from(format!("{id_prefix}-title-{idx}")))
        .w_full()
        .cursor_pointer()
        .rounded_sm()
        .hover(move |s| s.bg(hover_bg.opacity(0.35)))
        .line_clamp(2)
        .text_ellipsis()
        .overflow_hidden()
        .text_sm()
        .line_height(px(19.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .tooltip(move |window, cx| build_title_tooltip(title_for_tooltip.clone(), window, cx))
        .on_click(move |_, _, cx| {
            let vid = video_for_title.id.clone();
            let summary = video_for_title.clone();
            state_for_title.update(cx, |s, cx| s.open_video(vid, Some(summary), cx));
        })
        .child(video.title.clone())
}

fn render_video_card_thumbnail<V: 'static>(
    state: &Entity<AppState>,
    video: &VideoSummary,
    thumb_id: SharedString,
    resume_fraction: Option<f32>,
    thumb_height: Pixels,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let thumb_element = render_fluid_thumbnail_box(state, &video.thumbnail_url, thumb_height, cx);
    let video_for_thumb = video.clone();
    let state_for_thumb = state.clone();
    let badge = video_card_badge(video);
    let progress = resume_fraction.filter(|&f| f.is_finite() && f > 0.01);

    let thumb_sel = thumb_id.to_string();
    let mut thumb_box = div()
        .id(thumb_id)
        .debug_selector(move || thumb_sel.clone())
        .relative()
        .w_full()
        .h(thumb_height)
        .flex_shrink_0()
        .rounded_xl()
        .overflow_hidden()
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let vid = video_for_thumb.id.clone();
            let summary = video_for_thumb.clone();
            state_for_thumb.update(cx, |s, cx| s.open_video(vid, Some(summary), cx));
        })
        .child(thumb_element);

    if video.is_members_only {
        thumb_box = thumb_box.child(render_members_only_badge(px(8.0)));
    }

    if let Some((label, bg_color, is_accent)) = badge {
        thumb_box = thumb_box.child(
            div()
                .absolute()
                .bottom(px(8.0))
                .right(px(8.0))
                .px_1p5()
                .py(px(2.0))
                .rounded_sm()
                .bg(bg_color)
                .text_xs()
                .font_weight(if is_accent {
                    FontWeight::BOLD
                } else {
                    FontWeight::SEMIBOLD
                })
                .text_color(rgb(0xff_ff_ff))
                .child(label),
        );
    }

    if let Some(frac) = progress {
        thumb_box = thumb_box.child(render_resume_progress_bar(frac, px(3.5)));
    }
    thumb_box
}

/// Top-left emerald pill overlay identifying channel members-only videos on thumbnails.
pub fn render_members_only_badge(inset: Pixels) -> impl IntoElement {
    div()
        .absolute()
        .top(inset)
        .left(inset)
        .px_1p5()
        .py(px(2.0))
        .rounded_sm()
        .bg(rgba(0x15_80_3d_ee))
        .text_xs()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(0xff_ff_ff))
        .child("Members only")
}

/// Shared bottom progress bar overlay for video and history thumbnails.
pub fn render_resume_progress_bar(frac: f32, height: Pixels) -> impl IntoElement {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(height)
        .bg(rgba(0xff_ff_ff_38))
        .child(
            div()
                .h_full()
                .w(relative(frac.clamp(0.02, 1.0)))
                .bg(rgb(0xff_00_33)),
        )
}

fn video_card_badge(video: &VideoSummary) -> Option<(SharedString, gpui::Rgba, bool)> {
    if video.is_live {
        Some((SharedString::from("LIVE"), rgb(0xdc_26_26), true))
    } else if video.is_short {
        Some((SharedString::from("SHORT"), rgba(0x18_18_1b_e6), true))
    } else {
        video.duration_secs.map(|secs| {
            (
                SharedString::from(format_duration(secs)),
                rgba(0x09_09_0b_dd),
                false,
            )
        })
    }
}

/// Renders a muted skeleton placeholder card matching `render_video_card` dimensions.
pub fn render_skeleton_card<V: 'static>(
    thumb_height: Pixels,
    cx: &Context<V>,
) -> impl IntoElement + use<V> {
    let theme = cx.theme();
    let block = theme.secondary;

    v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_2p5()
        .child(
            div()
                .w_full()
                .h(thumb_height)
                .flex_shrink_0()
                .rounded_xl()
                .bg(block),
        )
        .child(
            v_flex()
                .w_full()
                .gap_1p5()
                .px_0p5()
                .child(div().w(relative(0.88)).h(px(14.0)).rounded_sm().bg(block))
                .child(
                    div()
                        .w(relative(0.62))
                        .h(px(12.0))
                        .rounded_sm()
                        .bg(block.opacity(0.75)),
                )
                .child(
                    div()
                        .w(relative(0.44))
                        .h(px(10.0))
                        .rounded_sm()
                        .bg(block.opacity(0.55)),
                ),
        )
}

fn format_video_meta(video: &VideoSummary) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(2);
    if let Some(views) = video.view_count {
        parts.push(format_views(views));
    } else if video.is_live {
        parts.push("Live now".to_owned());
    }
    if let Some(published) = &video.published_text
        && !published.trim().is_empty()
    {
        parts.push(published.clone());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_responsive_grid_scales_cards_to_fill_width_with_16_9_aspect() {
        let narrow = compute_responsive_grid(340.0);
        assert_eq!(narrow.columns, 1);
        assert!((narrow.card_width - 340.0).abs() < 0.01);
        assert!((narrow.thumb_height - 191.0).abs() <= 1.0);

        // Between 4-col (1180px) and 5-col (1480px), cards scale smoothly instead of leaving a gap.
        let wide_4col = compute_responsive_grid(1400.0);
        assert_eq!(wide_4col.columns, 4);
        let filled = wide_4col.card_width * 4.0 + GRID_GAP_PX * 3.0;
        assert!((filled - 1400.0).abs() < 0.5);
        assert!(wide_4col.card_width > 330.0);
        assert!((wide_4col.thumb_height - (wide_4col.card_width * 9.0 / 16.0).round()).abs() < 0.5);

        // At 1500px, transitions cleanly to 5 columns.
        let wide_5col = compute_responsive_grid(1500.0);
        assert_eq!(wide_5col.columns, 5);
        assert!(wide_5col.card_width >= GRID_MIN_CARD_WIDTH_PX);

        // Ultra-wide caps at GRID_MAX_COLUMNS.
        let ultra = compute_responsive_grid(3200.0);
        assert_eq!(ultra.columns, GRID_MAX_COLUMNS);
    }
}
