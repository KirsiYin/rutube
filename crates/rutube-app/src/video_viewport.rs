use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Anchor, App, Bounds, Context, Corners, ElementId, Entity, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render,
    RenderImage, StatefulInteractiveElement, Styled, Subscription, Window, anchored, canvas,
    deferred, div, hsla, point, px, rgb, rgba, size,
};
use image::{Frame, RgbaImage};
#[cfg(target_os = "macos")]
use rutube_core::VideoPixelFormat;
use rutube_core::{Chapter, SponsorSegment, format_timecode};
use rutube_player::MpvPlayer;
use smallvec::SmallVec;
use tokio::sync::{Notify, watch};

#[cfg(target_os = "macos")]
use crate::nv12_surface::{Nv12SurfacePool, SendPixelBuffer};
use crate::runtime::TokioBridge;
use crate::state::AppState;

#[derive(Clone)]
enum PreparedFrame {
    #[cfg(target_os = "macos")]
    Nv12 {
        surface: SendPixelBuffer,
        width: u32,
        height: u32,
        generation: u64,
    },
    Bgra {
        image: Arc<RenderImage>,
        generation: u64,
    },
}

/// GPUI View that renders live `libmpv` video frames onto macOS zero-copy NV12
/// `CVPixelBuffer` Metal surfaces (falling back to BGRA `RenderImage` when needed).
///
/// Frame upload (`IOSurface` NV12 copy / BGRA wrap) runs on a background Tokio worker
/// driven strictly by `MpvPlayer` frame events — zero fixed polling and zero pixel copies
/// on the GPUI Main Thread.
pub struct VideoViewport {
    player: MpvPlayer,
    listener_id: u64,
    uploader_abort: tokio::task::AbortHandle,
    frame_rx: watch::Receiver<Option<PreparedFrame>>,
    current_image: Option<Arc<RenderImage>>,
    #[cfg(target_os = "macos")]
    current_surface: Option<(SendPixelBuffer, u32, u32)>,
    current_generation: u64,
}

impl VideoViewport {
    pub fn new(player: MpvPlayer, cx: &mut Context<Self>) -> Self {
        #[cfg(target_os = "macos")]
        player.set_prefer_nv12(true);

        let frame_notify = Arc::new(Notify::new());
        let notify_for_cb = Arc::clone(&frame_notify);
        let listener_id = player.add_frame_listener(Arc::new(move || {
            notify_for_cb.notify_one();
        }));
        // Ensure video output is active and register the viewport after attaching the
        // listener so any immediate redraw wakes this uploader reliably.
        player.set_video_output_enabled(true);
        player.register_viewport();
        // Seed an immediate check in case a frame was already produced before mount.
        frame_notify.notify_one();

        let (frame_tx, frame_rx) = watch::channel::<Option<PreparedFrame>>(None);
        let uploader_player = player.clone();
        let tokio_handle = TokioBridge::handle(cx);
        let uploader_abort = tokio_handle
            .spawn(run_frame_uploader(uploader_player, frame_notify, frame_tx))
            .abort_handle();

        let mut ui_rx = frame_rx.clone();
        cx.spawn(async move |this, cx| {
            while ui_rx.changed().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            player,
            listener_id,
            uploader_abort,
            frame_rx,
            current_image: None,
            #[cfg(target_os = "macos")]
            current_surface: None,
            current_generation: 0,
        }
    }

    fn pull_prepared_frame(&mut self, window: &mut Window) {
        let prepared = self.frame_rx.borrow().clone();
        let Some(frame) = prepared else {
            if let Some(old) = self.current_image.take() {
                let _ = window.drop_image(old);
            }
            #[cfg(target_os = "macos")]
            {
                self.current_surface = None;
            }
            self.current_generation = 0;
            return;
        };

        match frame {
            #[cfg(target_os = "macos")]
            PreparedFrame::Nv12 {
                surface,
                width,
                height,
                generation,
            } => {
                if generation == self.current_generation {
                    return;
                }
                if let Some(old) = self.current_image.take() {
                    let _ = window.drop_image(old);
                }
                self.current_surface = Some((surface, width, height));
                self.current_generation = generation;
            }
            PreparedFrame::Bgra { image, generation } => {
                if generation == self.current_generation {
                    return;
                }
                if let Some(old) = self.current_image.replace(image) {
                    let _ = window.drop_image(old);
                }
                #[cfg(target_os = "macos")]
                {
                    self.current_surface = None;
                }
                self.current_generation = generation;
            }
        }
    }
}

async fn run_frame_uploader(
    player: MpvPlayer,
    frame_notify: Arc<Notify>,
    frame_tx: watch::Sender<Option<PreparedFrame>>,
) {
    #[cfg(target_os = "macos")]
    let mut nv12_pool = Nv12SurfacePool::new();
    let mut last_gen: u64 = 0;

    loop {
        frame_notify.notified().await;
        if player.is_idle() {
            #[cfg(target_os = "macos")]
            nv12_pool.clear();
            last_gen = 0;
            frame_tx.send_replace(None);
            continue;
        }
        let Some(frame) = player.take_latest_frame_if_newer(last_gen) else {
            continue;
        };

        #[cfg(target_os = "macos")]
        if frame.format == VideoPixelFormat::Nv12 {
            let uploaded = nv12_pool.upload_nv12(frame.width, frame.height, &frame.pixels);
            player.recycle_frame_buffer(frame.pixels);
            if let Some(surface) = uploaded {
                last_gen = frame.generation;
                frame_tx.send_replace(Some(PreparedFrame::Nv12 {
                    surface,
                    width: frame.width,
                    height: frame.height,
                    generation: frame.generation,
                }));
            }
            continue;
        }

        let expected = (frame.width as usize)
            .saturating_mul(frame.height as usize)
            .saturating_mul(4);
        if frame.pixels.len() == expected {
            let raw_pixels = Arc::try_unwrap(frame.pixels).unwrap_or_else(|arc| (*arc).clone());
            if let Some(buffer) = RgbaImage::from_raw(frame.width, frame.height, raw_pixels) {
                let image = Arc::new(RenderImage::new(SmallVec::from_const([Frame::new(buffer)])));
                last_gen = frame.generation;
                frame_tx.send_replace(Some(PreparedFrame::Bgra {
                    image,
                    generation: frame.generation,
                }));
            }
        }
    }
}

impl Drop for VideoViewport {
    fn drop(&mut self) {
        self.uploader_abort.abort();
        self.player.remove_frame_listener(self.listener_id);
        self.player.unregister_viewport();
    }
}

impl Render for VideoViewport {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if self.player.is_idle() {
            if let Some(old) = self.current_image.take() {
                let _ = window.drop_image(old);
            }
            #[cfg(target_os = "macos")]
            {
                self.current_surface = None;
            }
        } else {
            self.pull_prepared_frame(window);
        }
        let image = self.current_image.clone();
        #[cfg(target_os = "macos")]
        let surface = self.current_surface.clone();
        let overlay_label = if self.player.is_playing() {
            None
        } else {
            self.player.loading_overlay_label()
        };

        div()
            .relative()
            .size_full()
            .bg(rgb(0x00_00_00))
            .overflow_hidden()
            .child(
                canvas(
                    |bounds, _window, _cx| bounds,
                    move |bounds, _, window, _cx| {
                        #[cfg(target_os = "macos")]
                        if let Some((ref cv_buf, w, h)) = surface {
                            let image_bounds = compute_letterboxed_bounds(
                                bounds,
                                w.max(1) as f32,
                                h.max(1) as f32,
                            );
                            window.paint_surface(image_bounds, cv_buf.clone_inner());
                            return;
                        }
                        if let Some(img) = &image {
                            let frame_size = img.size(0);
                            let image_bounds = compute_letterboxed_bounds(
                                bounds,
                                frame_size.width.0.max(1) as f32,
                                frame_size.height.0.max(1) as f32,
                            );
                            let _ = window.paint_image(
                                bounds,
                                image_bounds,
                                Corners::default(),
                                Arc::clone(img),
                                0,
                                false,
                            );
                        }
                    },
                )
                .size_full(),
            )
            .when(overlay_label.is_some(), |this| {
                let label = overlay_label.unwrap_or_default();
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(rgba(0x00_00_00_66))
                        .child(
                            div()
                                .px_4()
                                .py_2()
                                .rounded_lg()
                                .bg(rgba(0x14_14_14_dd))
                                .text_sm()
                                .text_color(rgb(0xf5_f5_f5))
                                .child(label),
                        ),
                )
            })
    }
}

trait WhenExt: Sized {
    fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }
}

impl<T> WhenExt for T {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitMode {
    Contain,
    Cover,
}

pub fn compute_fitted_bounds(
    container: Bounds<Pixels>,
    frame_w: f32,
    frame_h: f32,
    mode: FitMode,
) -> Bounds<Pixels> {
    let cw = f32::from(container.size.width).max(1.0);
    let ch = f32::from(container.size.height).max(1.0);
    let container_aspect = cw / ch;
    let video_aspect = (frame_w / frame_h).max(0.1);

    let fit_by_width = match mode {
        FitMode::Contain => video_aspect > container_aspect,
        FitMode::Cover => video_aspect <= container_aspect,
    };
    let (draw_w, draw_h) = if fit_by_width {
        (cw, cw / video_aspect)
    } else {
        (ch * video_aspect, ch)
    };

    let offset_x = (cw - draw_w) * 0.5;
    let offset_y = (ch - draw_h) * 0.5;

    Bounds {
        origin: point(
            container.origin.x + px(offset_x),
            container.origin.y + px(offset_y),
        ),
        size: size(px(draw_w), px(draw_h)),
    }
}

fn compute_letterboxed_bounds(
    container: Bounds<Pixels>,
    frame_w: f32,
    frame_h: f32,
) -> Bounds<Pixels> {
    compute_fitted_bounds(container, frame_w, frame_h, FitMode::Contain)
}

/// Interactive progress/seek bar supporting `SponsorBlock` colored segments,
/// chapter tick marks, buffered indicator, hover timestamp, and drag scrubbing.
pub struct SponsorSeekBar {
    state: Entity<AppState>,
    dragging: bool,
    hover_fraction: Option<f32>,
    last_bounds: Bounds<Pixels>,
    _subscriptions: Vec<Subscription>,
}

impl SponsorSeekBar {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let (poll_player, playback_clock) = {
            let app = state.read(cx);
            (app.player.clone(), app.playback_clock.clone())
        };
        let wake = Arc::new(Notify::new());
        let wake_state = Arc::clone(&wake);
        let sub_state = cx.observe(&state, move |_, _, cx| {
            wake_state.notify_one();
            cx.notify();
        });
        let wake_clock = Arc::clone(&wake);
        let sub_clock = cx.observe(&playback_clock, move |_, _, cx| {
            wake_clock.notify_one();
            cx.notify();
        });

        cx.spawn(async move |this, cx| {
            loop {
                if poll_player.is_playing() {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    if !poll_player.is_playing() {
                        continue;
                    }
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                } else {
                    wake.notified().await;
                }
            }
        })
        .detach();

        Self {
            state,
            dragging: false,
            hover_fraction: None,
            last_bounds: Bounds::default(),
            _subscriptions: vec![sub_state, sub_clock],
        }
    }

    fn fraction_from_x(&self, x: Pixels) -> f32 {
        let width = f32::from(self.last_bounds.size.width);
        if width <= 1.0 {
            return 0.0;
        }
        ((f32::from(x) - f32::from(self.last_bounds.origin.x)) / width).clamp(0.0, 1.0)
    }

    fn seek_to_fraction(&self, frac: f32, cx: &mut App) {
        let app_state = self.state.read(cx);
        let duration = app_state.player_snapshot.duration_secs;
        if duration > 0.0 {
            let target = f64::from(frac) * duration;
            let _ = app_state.player.seek_absolute(target);
        }
    }
}

struct SeekBarPaintData {
    duration: f64,
    played_frac: f32,
    buffered_frac: f32,
    is_hovering: bool,
    sb_enabled: bool,
    segments: Vec<SponsorSegment>,
    chapters: Vec<Chapter>,
}

impl SponsorSeekBar {
    fn collect_paint_data(&self, cx: &Context<Self>) -> (SeekBarPaintData, Option<String>) {
        let app = self.state.read(cx);
        let snapshot = app.player.snapshot();
        let duration = snapshot.duration_secs.max(0.0);
        let position = snapshot.position_secs.clamp(0.0, duration.max(1.0));
        let buffered = snapshot.buffered_secs.clamp(0.0, duration.max(1.0));
        let segments = app
            .watch
            .as_ref()
            .map(|w| w.sponsor_segments.clone())
            .unwrap_or_default();
        let chapters = app
            .watch
            .as_ref()
            .and_then(|w| w.details.as_ref())
            .map(|d| d.chapters.clone())
            .filter(|c| !c.is_empty())
            .or_else(|| {
                app.watch
                    .as_ref()
                    .and_then(|w| w.resolved.as_ref())
                    .map(|r| r.chapters.clone())
            })
            .unwrap_or_default();

        let played_frac = if duration > 0.0 {
            (position / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let buffered_frac = if duration > 0.0 {
            (buffered / duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        let hover_label = self.hover_fraction.and_then(|f| {
            (duration > 0.0).then(|| {
                let target_secs = f64::from(f) * duration;
                let chapter_name = chapters
                    .iter()
                    .rev()
                    .find(|c| c.start_secs <= target_secs)
                    .map(|c| format!(" · {}", c.title))
                    .unwrap_or_default();
                format!("{}{}", format_timecode(target_secs), chapter_name)
            })
        });

        let data = SeekBarPaintData {
            duration,
            played_frac,
            buffered_frac,
            is_hovering: self.hover_fraction.is_some() || self.dragging,
            sb_enabled: app.settings.sponsorblock_enabled,
            segments,
            chapters,
        };
        (data, hover_label)
    }
}

fn paint_seek_bar_track(bounds: Bounds<Pixels>, data: &SeekBarPaintData, window: &mut Window) {
    let track_h = if data.is_hovering { 7.0 } else { 4.5 };
    let track_y =
        f32::from(bounds.origin.y) + (f32::from(bounds.size.height) - track_h) * 0.5;
    let track_x = f32::from(bounds.origin.x);
    let track_w = f32::from(bounds.size.width).max(1.0);
    let radius = Corners::all(px(track_h * 0.5));

    let paint_bar = |window: &mut Window, w: f32, color: gpui::Hsla| {
        window.paint_quad(
            gpui::fill(
                Bounds {
                    origin: point(px(track_x), px(track_y)),
                    size: size(px(w), px(track_h)),
                },
                color,
            )
            .corner_radii(radius),
        );
    };

    paint_bar(window, track_w, rgba(0xff_ff_ff_38).into());
    if data.buffered_frac > 0.0 {
        paint_bar(window, track_w * data.buffered_frac, rgba(0xff_ff_ff_66).into());
    }
    if data.played_frac > 0.0 {
        paint_bar(window, track_w * data.played_frac, rgb(0xff_00_33).into());
    }

    paint_seek_overlays(track_x, track_y, track_w, track_h, data, window);

    if data.is_hovering {
        let thumb_d = 13.0;
        let thumb_x = track_x + data.played_frac * track_w - thumb_d * 0.5;
        let thumb_y =
            f32::from(bounds.origin.y) + (f32::from(bounds.size.height) - thumb_d) * 0.5;
        window.paint_quad(
            gpui::fill(
                Bounds {
                    origin: point(px(thumb_x), px(thumb_y)),
                    size: size(px(thumb_d), px(thumb_d)),
                },
                hsla(0.97, 1.0, 0.50, 1.0),
            )
            .corner_radii(Corners::all(px(thumb_d * 0.5))),
        );
    }
}

fn paint_seek_overlays(
    track_x: f32,
    track_y: f32,
    track_w: f32,
    track_h: f32,
    data: &SeekBarPaintData,
    window: &mut Window,
) {
    if data.duration <= 0.0 {
        return;
    }
    if data.sb_enabled {
        for seg in &data.segments {
            let start_f = (seg.start_secs / data.duration).clamp(0.0, 1.0) as f32;
            let end_f = (seg.end_secs / data.duration).clamp(start_f.into(), 1.0) as f32;
            let seg_w = ((end_f - start_f) * track_w).max(3.0);
            window.paint_quad(gpui::fill(
                Bounds {
                    origin: point(px(track_x + start_f * track_w), px(track_y)),
                    size: size(px(seg_w), px(track_h)),
                },
                rgb(seg.category.color_hex()),
            ));
        }
    }
    for ch in &data.chapters {
        if ch.start_secs > 1.0 && ch.start_secs < data.duration {
            let f = (ch.start_secs / data.duration).clamp(0.0, 1.0) as f32;
            window.paint_quad(gpui::fill(
                Bounds {
                    origin: point(px(track_x + f * track_w), px(track_y)),
                    size: size(px(2.0), px(track_h)),
                },
                rgb(0x0f_0f_0f),
            ));
        }
    }
}

impl Render for SponsorSeekBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (paint_data, hover_label) = self.collect_paint_data(cx);
        let hover_frac = self.hover_fraction;
        let this_entity = cx.entity();

        div()
            .id(ElementId::Name("sponsor-seek-bar".into()))
            .relative()
            .w_full()
            .h(px(22.0))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    this.dragging = true;
                    let frac = this.fraction_from_x(event.position.x);
                    this.hover_fraction = Some(frac);
                    this.seek_to_fraction(frac, cx);
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                let frac = this.fraction_from_x(event.position.x);
                this.hover_fraction = Some(frac);
                if this.dragging {
                    this.seek_to_fraction(frac, cx);
                }
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                    if this.dragging {
                        this.dragging = false;
                        cx.notify();
                    }
                }),
            )
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if !hovered && !this.dragging {
                    this.hover_fraction = None;
                    cx.notify();
                }
            }))
            .when(hover_label.is_some(), |el| {
                let label = hover_label.unwrap_or_default();
                let frac = hover_frac.unwrap_or(0.0).clamp(0.0, 1.0);
                let bounds_w = f32::from(self.last_bounds.size.width).max(1.0);
                let tip_x = f32::from(self.last_bounds.origin.x) + frac * bounds_w;
                let tip_y = f32::from(self.last_bounds.origin.y) - 6.0;
                let tip_anchor = if frac > 0.7 {
                    Anchor::BottomRight
                } else {
                    Anchor::BottomLeft
                };
                el.child(
                    deferred(
                        anchored()
                            .position(point(px(tip_x), px(tip_y)))
                            .anchor(tip_anchor)
                            .snap_to_window()
                            .child(
                                div()
                                    .max_w(px(360.0))
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .bg(rgba(0x09_09_0b_f2))
                                    .border_1()
                                    .border_color(rgba(0xff_ff_ff_28))
                                    .shadow_md()
                                    .text_xs()
                                    .text_color(rgb(0xff_ff_ff))
                                    .truncate()
                                    .child(label),
                            ),
                    )
                    .with_priority(10),
                )
            })
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        this_entity.update(cx, |this, _| {
                            this.last_bounds = bounds;
                        });
                        bounds
                    },
                    move |bounds, _, window, _cx| {
                        paint_seek_bar_track(bounds, &paint_data, window);
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Pixels, point, px, size};

    use super::compute_letterboxed_bounds;

    fn assert_approx(actual: Pixels, expected: f32) {
        let a = f32::from(actual);
        assert!(
            (a - expected).abs() < 0.05,
            "expected {expected:.3}, got {a:.3}"
        );
    }

    #[test]
    fn letterbox_exact_16_by_9_fit_preserves_origin_and_size() {
        let container = Bounds {
            origin: point(px(12.0), px(24.0)),
            size: size(px(1280.0), px(720.0)),
        };
        let out = compute_letterboxed_bounds(container, 1920.0, 1080.0);

        assert_approx(out.origin.x, 12.0);
        assert_approx(out.origin.y, 24.0);
        assert_approx(out.size.width, 1280.0);
        assert_approx(out.size.height, 720.0);
    }

    #[test]
    fn letterbox_wide_container_pillarboxes_horizontally_centered() {
        // Container 2000x900 (aspect 2.22), 16:9 video -> 1600x900 centered at x = 200
        let container = Bounds {
            origin: point(px(10.0), px(5.0)),
            size: size(px(2000.0), px(900.0)),
        };
        let out = compute_letterboxed_bounds(container, 1920.0, 1080.0);

        assert_approx(out.origin.x, 210.0);
        assert_approx(out.origin.y, 5.0);
        assert_approx(out.size.width, 1600.0);
        assert_approx(out.size.height, 900.0);
    }

    #[test]
    fn letterbox_tall_container_letterboxes_vertically_centered() {
        // Container 1600x1200 (4:3), 16:9 video -> 1600x900 centered at y = 150
        let container = Bounds {
            origin: point(px(0.0), px(20.0)),
            size: size(px(1600.0), px(1200.0)),
        };
        let out = compute_letterboxed_bounds(container, 1920.0, 1080.0);

        assert_approx(out.origin.x, 0.0);
        assert_approx(out.origin.y, 170.0);
        assert_approx(out.size.width, 1600.0);
        assert_approx(out.size.height, 900.0);
    }

    #[test]
    fn letterbox_4_by_3_inside_16_by_9() {
        // Container 1280x720 (16:9), 4:3 video -> 960x720 centered at x = 160
        let container = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1280.0), px(720.0)),
        };
        let out = compute_letterboxed_bounds(container, 640.0, 480.0);

        assert_approx(out.origin.x, 160.0);
        assert_approx(out.origin.y, 0.0);
        assert_approx(out.size.width, 960.0);
        assert_approx(out.size.height, 720.0);
    }

    #[test]
    fn letterbox_zero_size_container_is_defensive() {
        let container = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(0.0), px(0.0)),
        };
        let out = compute_letterboxed_bounds(container, 1920.0, 1080.0);
        let w = f32::from(out.size.width);
        let h = f32::from(out.size.height);
        assert!(w.is_finite() && w > 0.0);
        assert!(h.is_finite() && h > 0.0);

        // Also guard against ultra-narrow frame ratio (clamped at 0.1)
        let out_zero_frame = compute_letterboxed_bounds(container, 0.0, 1.0);
        let w2 = f32::from(out_zero_frame.size.width);
        let h2 = f32::from(out_zero_frame.size.height);
        assert!(w2.is_finite() && w2 > 0.0);
        assert!(h2.is_finite() && h2 > 0.0);
    }
}
