use std::collections::HashMap;
use std::ffi::CStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, unbounded};
use parking_lot::{Mutex, RwLock};
use rutube_core::{
    CoreError, PlaybackStatus, PlayerCommand, PlayerSnapshot, Result, VideoFrame, VideoPixelFormat,
};
use tracing::{debug, warn};

use crate::ffi::{EndFileReason, MpvContext, MpvEvent, PropertyFormat, PropertyValue, WakeHandle};
use crate::sponsor::SponsorTracker;

const DEFAULT_RENDER_WIDTH: u32 = 1280;
const DEFAULT_RENDER_HEIGHT: u32 = 720;
const MIN_RENDER_WIDTH: u32 = 320;
const MAX_RENDER_WIDTH: u32 = 1920;
const MIN_RENDER_HEIGHT: u32 = 180;
const MAX_RENDER_HEIGHT: u32 = 1080;

const PROP_TIME_POS: u64 = 1;
const PROP_DURATION: u64 = 2;
const PROP_CACHE_TIME: u64 = 3;
const PROP_PAUSE: u64 = 4;
const PROP_PAUSED_FOR_CACHE: u64 = 5;
const PROP_EOF_REACHED: u64 = 6;
const PROP_VOLUME: u64 = 7;
const PROP_MUTE: u64 = 8;
const PROP_SPEED: u64 = 9;
const PROP_VIDEO_W: u64 = 10;
const PROP_VIDEO_H: u64 = 11;
const PROP_SID: u64 = 12;

const CMD_LOADFILE: u64 = 100;
const CMD_SEEK: u64 = 101;
const CMD_STOP: u64 = 102;
const CMD_AUDIO_ADD: u64 = 103;
const CMD_SUB_ADD: u64 = 104;

const FORMAT_BGRA: &CStr = c"bgra";
const FORMAT_BGR0: &CStr = c"bgr0";

const STATUS_IDLE: u8 = 0;
const STATUS_LOADING: u8 = 1;
const STATUS_PLAYING: u8 = 2;
const STATUS_PAUSED: u8 = 3;
const STATUS_BUFFERING: u8 = 4;
const STATUS_ENDED: u8 = 5;
const STATUS_ERROR: u8 = 6;

const fn encode_status(status: &PlaybackStatus) -> u8 {
    match status {
        PlaybackStatus::Idle => STATUS_IDLE,
        PlaybackStatus::Loading => STATUS_LOADING,
        PlaybackStatus::Playing => STATUS_PLAYING,
        PlaybackStatus::Paused => STATUS_PAUSED,
        PlaybackStatus::Buffering => STATUS_BUFFERING,
        PlaybackStatus::Ended => STATUS_ENDED,
        PlaybackStatus::Error(_) => STATUS_ERROR,
    }
}

/// Callback invoked whenever a new video frame or player state change is published.
pub type NotifyCallback = Arc<dyn Fn() + Send + Sync>;

/// Thread-safe handle to a `libmpv` playback engine running on a dedicated OS thread.
#[derive(Clone)]
pub struct MpvPlayer {
    inner: Arc<MpvPlayerInner>,
}

struct MpvPlayerInner {
    cmd_tx: Sender<PlayerCommand>,
    wake: WakeHandle,
    snapshot: Arc<RwLock<PlayerSnapshot>>,
    latest_frame: Arc<RwLock<Option<VideoFrame>>>,
    recycled_buffer: Arc<Mutex<Option<Vec<u8>>>>,
    frame_generation: Arc<AtomicU64>,
    is_playing: Arc<AtomicBool>,
    status_code: Arc<AtomicU8>,
    video_output_enabled: Arc<AtomicBool>,
    force_redraw: Arc<AtomicBool>,
    prefer_nv12: Arc<AtomicBool>,
    active_viewports: AtomicUsize,
    on_notify: Arc<RwLock<Option<NotifyCallback>>>,
    frame_listeners: Arc<Mutex<Vec<(u64, NotifyCallback)>>>,
    next_listener_id: AtomicU64,
    shutdown_sent: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for MpvPlayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MpvPlayer")
            .field("snapshot", &self.snapshot())
            .finish()
    }
}

impl MpvPlayer {
    /// Starts a new `libmpv` engine on a dedicated OS thread with software BGRA rendering.
    pub fn new() -> Result<Self> {
        Self::spawn(None)
    }

    /// Starts a new `libmpv` engine with an immediate wake/repaint callback registered.
    pub fn with_notify(on_notify: NotifyCallback) -> Result<Self> {
        Self::spawn(Some(on_notify))
    }

    fn spawn(initial_notify: Option<NotifyCallback>) -> Result<Self> {
        let (cmd_tx, cmd_rx) = unbounded::<PlayerCommand>();
        let (init_tx, init_rx) = crossbeam_channel::bounded::<Result<()>>(1);

        let wake = WakeHandle::new();
        let snapshot = Arc::new(RwLock::new(PlayerSnapshot::default()));
        let latest_frame = Arc::new(RwLock::new(None));
        let recycled_buffer = Arc::new(Mutex::new(None));
        let frame_generation = Arc::new(AtomicU64::new(0));
        let is_playing = Arc::new(AtomicBool::new(false));
        let status_code = Arc::new(AtomicU8::new(STATUS_IDLE));
        let video_output_enabled = Arc::new(AtomicBool::new(true));
        let force_redraw = Arc::new(AtomicBool::new(false));
        let prefer_nv12 = Arc::new(AtomicBool::new(false));
        let on_notify = Arc::new(RwLock::new(initial_notify));
        let frame_listeners: Arc<Mutex<Vec<(u64, NotifyCallback)>>> =
            Arc::new(Mutex::new(Vec::new()));

        let thread_wake = wake.clone();
        let thread_snapshot = Arc::clone(&snapshot);
        let thread_frame = Arc::clone(&latest_frame);
        let thread_recycle = Arc::clone(&recycled_buffer);
        let thread_gen = Arc::clone(&frame_generation);
        let thread_playing = Arc::clone(&is_playing);
        let thread_status_code = Arc::clone(&status_code);
        let thread_video_enabled = Arc::clone(&video_output_enabled);
        let thread_force_redraw = Arc::clone(&force_redraw);
        let thread_prefer_nv12 = Arc::clone(&prefer_nv12);
        let thread_notify = Arc::clone(&on_notify);
        let thread_frame_listeners = Arc::clone(&frame_listeners);

        let handle = thread::Builder::new()
            .name("rutube-mpv".to_owned())
            .spawn(move || {
                run_player_thread(
                    &cmd_rx,
                    &init_tx,
                    thread_wake,
                    PlayerShared {
                        snapshot: thread_snapshot,
                        latest_frame: thread_frame,
                        recycled_buffer: thread_recycle,
                        frame_generation: thread_gen,
                        is_playing: thread_playing,
                        status_code: thread_status_code,
                        video_output_enabled: thread_video_enabled,
                        force_redraw: thread_force_redraw,
                        prefer_nv12: thread_prefer_nv12,
                        on_notify: thread_notify,
                        frame_listeners: thread_frame_listeners,
                    },
                );
            })
            .map_err(|e| CoreError::Player(format!("failed to spawn mpv thread: {e}")))?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                inner: Arc::new(MpvPlayerInner {
                    cmd_tx,
                    wake,
                    snapshot,
                    latest_frame,
                    recycled_buffer,
                    frame_generation,
                    is_playing,
                    status_code,
                    video_output_enabled,
                    force_redraw,
                    prefer_nv12,
                    active_viewports: AtomicUsize::new(0),
                    on_notify,
                    frame_listeners,
                    next_listener_id: AtomicU64::new(1),
                    shutdown_sent: AtomicBool::new(false),
                    thread: Mutex::new(Some(handle)),
                }),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(CoreError::Player(
                    "mpv player thread terminated unexpectedly during initialization".into(),
                ))
            }
        }
    }

    /// Returns the `(major, minor)` client API version of the loaded `libmpv` library.
    pub fn api_version() -> (u16, u16) {
        crate::ffi::client_api_version()
    }

    /// Registers, replaces, or clears the callback invoked on frame or state updates.
    pub fn set_notify_callback(&self, cb: Option<NotifyCallback>) {
        *self.inner.on_notify.write() = cb;
    }

    /// Sends a [`PlayerCommand`] to the background `libmpv` thread and wakes it immediately.
    pub fn send(&self, cmd: PlayerCommand) -> Result<()> {
        let is_shutdown = matches!(cmd, PlayerCommand::Shutdown);
        if is_shutdown {
            if self.inner.shutdown_sent.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
        } else if self.inner.shutdown_sent.load(Ordering::Acquire) {
            return Err(CoreError::Player("player has already been shut down".into()));
        }

        self.inner
            .cmd_tx
            .send(cmd)
            .map_err(|_| CoreError::Player("mpv player thread is no longer running".into()))?;
        self.inner.wake.wakeup();
        Ok(())
    }

    /// Returns a snapshot of the current player state.
    pub fn snapshot(&self) -> PlayerSnapshot {
        self.inner.snapshot.read().clone()
    }

    /// Returns the most recently rendered BGRA frame, if available.
    pub fn latest_frame(&self) -> Option<VideoFrame> {
        self.inner.latest_frame.read().clone()
    }

    /// Returns the latest frame only if its monotonic generation exceeds `last_generation`.
    pub fn latest_frame_if_newer(&self, last_generation: u64) -> Option<VideoFrame> {
        if self.frame_generation() <= last_generation {
            return None;
        }
        let guard = self.inner.latest_frame.read();
        guard
            .as_ref()
            .filter(|frame| frame.generation > last_generation)
            .cloned()
    }

    /// Takes ownership of the latest frame when a single viewport is active (avoiding a full
    /// BGRA buffer clone on the UI thread), falling back to cloning when multiple viewports
    /// (e.g., Main + `PiP`) are displaying simultaneously.
    pub fn take_latest_frame_if_newer(&self, last_generation: u64) -> Option<VideoFrame> {
        if self.frame_generation() <= last_generation {
            return None;
        }
        if self.inner.active_viewports.load(Ordering::Acquire) <= 1 {
            let mut guard = self.inner.latest_frame.write();
            if guard
                .as_ref()
                .is_some_and(|frame| frame.generation > last_generation)
            {
                return guard.take();
            }
            return None;
        }
        self.latest_frame_if_newer(last_generation)
    }

    /// Lock-free monotonic counter incremented whenever `libmpv` publishes a new video frame.
    pub fn frame_generation(&self) -> u64 {
        self.inner.frame_generation.load(Ordering::Acquire)
    }

    /// Lock-free check for whether playback is currently active (avoids cloning `PlayerSnapshot`).
    pub fn is_playing(&self) -> bool {
        self.inner.is_playing.load(Ordering::Acquire)
    }

    /// Lock-free check for whether playback is completely idle (avoids cloning `PlayerSnapshot`).
    pub fn is_idle(&self) -> bool {
        self.inner.status_code.load(Ordering::Acquire) == STATUS_IDLE
    }

    /// Lock-free status overlay label for the video viewport (`Loading` / `Buffering`).
    pub fn loading_overlay_label(&self) -> Option<&'static str> {
        match self.inner.status_code.load(Ordering::Acquire) {
            STATUS_LOADING => Some("Loading ad-free stream..."),
            STATUS_BUFFERING => Some("Buffering..."),
            _ => None,
        }
    }

    /// Tracks mounted video viewports so single-viewport playback can transfer frames zero-copy.
    pub fn register_viewport(&self) {
        self.inner.active_viewports.fetch_add(1, Ordering::AcqRel);
        if self.inner.latest_frame.read().is_none() {
            self.request_frame_redraw();
        }
    }

    /// Requests an immediate redraw of the current video frame (e.g. when reopening a window
    /// or mounting a new viewport while paused or returning from background audio mode).
    pub fn request_frame_redraw(&self) {
        self.inner.force_redraw.store(true, Ordering::Release);
        self.inner.wake.wakeup();
    }

    /// Unregisters a previously mounted video viewport.
    pub fn unregister_viewport(&self) {
        self.inner.active_viewports.fetch_sub(1, Ordering::AcqRel);
    }

    /// Registers a lightweight callback invoked immediately whenever a new video frame is
    /// published (enabling event-driven UI wakes without fixed polling timers).
    pub fn add_frame_listener(&self, cb: NotifyCallback) -> u64 {
        let id = self.inner.next_listener_id.fetch_add(1, Ordering::Relaxed);
        self.inner.frame_listeners.lock().push((id, cb));
        id
    }

    /// Unregisters a previously registered frame listener.
    pub fn remove_frame_listener(&self, id: u64) {
        self.inner
            .frame_listeners
            .lock()
            .retain(|(existing, _)| *existing != id);
    }

    /// Enables or pauses software frame rendering (set `false` during background audio mode).
    pub fn set_video_output_enabled(&self, enabled: bool) {
        let prev = self
            .inner
            .video_output_enabled
            .swap(enabled, Ordering::AcqRel);
        if enabled && !prev {
            self.request_frame_redraw();
        }
    }

    /// Requests full-range NV12 output when supported by `libmpv` and subtitles are inactive,
    /// enabling zero-copy Metal `CVPixelBuffer` rendering on macOS.
    pub fn set_prefer_nv12(&self, enabled: bool) {
        self.inner.prefer_nv12.store(enabled, Ordering::Release);
    }

    /// Returns a consumed pixel buffer back to the player thread so subsequent frames avoid
    /// heap allocation/deallocation at 60fps.
    pub fn recycle_frame_buffer(&self, pixels: Arc<Vec<u8>>) {
        if let Ok(vec) = Arc::try_unwrap(pixels) {
            *self.inner.recycled_buffer.lock() = Some(vec);
        }
    }

    /// Clears the `last_skipped_segment` notification field in the snapshot after UI dismissal.
    pub fn clear_last_skipped_segment(&self) {
        self.inner.snapshot.write().last_skipped_segment = None;
    }

    pub fn play(&self) -> Result<()> {
        self.send(PlayerCommand::Play)
    }

    pub fn pause(&self) -> Result<()> {
        self.send(PlayerCommand::Pause)
    }

    pub fn toggle_pause(&self) -> Result<()> {
        self.send(PlayerCommand::TogglePause)
    }

    pub fn seek_absolute(&self, secs: f64) -> Result<()> {
        self.send(PlayerCommand::SeekAbsolute(secs))
    }

    pub fn seek_relative(&self, delta_secs: f64) -> Result<()> {
        self.send(PlayerCommand::SeekRelative(delta_secs))
    }

    pub fn set_volume(&self, volume: f64) -> Result<()> {
        self.send(PlayerCommand::SetVolume(volume))
    }

    pub fn set_muted(&self, muted: bool) -> Result<()> {
        self.send(PlayerCommand::SetMuted(muted))
    }

    pub fn set_speed(&self, speed: f64) -> Result<()> {
        self.send(PlayerCommand::SetSpeed(speed))
    }

    pub fn set_subtitle_track(&self, index: Option<usize>) -> Result<()> {
        self.send(PlayerCommand::SetSubtitleTrack(index))
    }

    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        self.send(PlayerCommand::Resize(width, height))
    }

    pub fn stop(&self) -> Result<()> {
        self.send(PlayerCommand::Stop)
    }

    /// Gracefully shuts down the `libmpv` engine and joins its OS thread. Idempotent.
    pub fn shutdown(&self) {
        self.inner.shutdown_and_join();
    }
}

impl MpvPlayerInner {
    fn shutdown_and_join(&self) {
        if !self.shutdown_sent.swap(true, Ordering::AcqRel) {
            let _ = self.cmd_tx.send(PlayerCommand::Shutdown);
            self.wake.wakeup();
        }
        if let Some(handle) = self.thread.lock().take() {
            // Avoid self-join if shutdown is somehow triggered from the player thread.
            if handle.thread().id() != thread::current().id() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for MpvPlayerInner {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

// ---------------------------------------------------------------------------
// Player thread state and event loop
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwPixelFormat {
    Bgra,
    Bgr0FixAlpha,
}

struct LoadRequest {
    video_url: String,
    audio_url: Option<String>,
    subtitle_urls: Vec<String>,
    http_headers: Vec<(String, String)>,
    start_secs: f64,
    sponsor_segments: Vec<rutube_core::SponsorSegment>,
    sponsorblock_enabled: bool,
}

struct PlayerShared {
    snapshot: Arc<RwLock<PlayerSnapshot>>,
    latest_frame: Arc<RwLock<Option<VideoFrame>>>,
    recycled_buffer: Arc<Mutex<Option<Vec<u8>>>>,
    frame_generation: Arc<AtomicU64>,
    is_playing: Arc<AtomicBool>,
    status_code: Arc<AtomicU8>,
    video_output_enabled: Arc<AtomicBool>,
    force_redraw: Arc<AtomicBool>,
    prefer_nv12: Arc<AtomicBool>,
    on_notify: Arc<RwLock<Option<NotifyCallback>>>,
    frame_listeners: Arc<Mutex<Vec<(u64, NotifyCallback)>>>,
}

struct EngineState {
    snapshot: Arc<RwLock<PlayerSnapshot>>,
    latest_frame: Arc<RwLock<Option<VideoFrame>>>,
    recycled_buffer: Arc<Mutex<Option<Vec<u8>>>>,
    frame_generation_atomic: Arc<AtomicU64>,
    is_playing_atomic: Arc<AtomicBool>,
    status_code_atomic: Arc<AtomicU8>,
    video_output_enabled: Arc<AtomicBool>,
    force_redraw: Arc<AtomicBool>,
    prefer_nv12: Arc<AtomicBool>,
    on_notify: Arc<RwLock<Option<NotifyCallback>>>,
    frame_listeners: Arc<Mutex<Vec<(u64, NotifyCallback)>>>,
    frame_dirty: Arc<AtomicBool>,
    sponsor: SponsorTracker,

    render_width: u32,
    render_height: u32,
    explicit_render_size: bool,
    video_width: u32,
    video_height: u32,
    pixel_format: SwPixelFormat,
    nv12_supported: bool,
    subtitles_active: bool,
    frame_generation: u64,
    last_notified_sec: i64,
    spare_buffer: Option<Arc<Vec<u8>>>,

    pending_audio_url: Option<String>,
    available_subtitles: Vec<String>,
    loaded_subtitles: HashMap<usize, usize>,
    next_sub_sid: usize,
    pending_subtitle_idx: Option<usize>,

    file_loaded: bool,
    is_paused: bool,
    paused_for_cache: bool,
    eof_reached: bool,
    explicit_stop: bool,
}

impl EngineState {
    fn new(shared: PlayerShared, frame_dirty: Arc<AtomicBool>) -> Self {
        Self {
            snapshot: shared.snapshot,
            latest_frame: shared.latest_frame,
            recycled_buffer: shared.recycled_buffer,
            frame_generation_atomic: shared.frame_generation,
            is_playing_atomic: shared.is_playing,
            status_code_atomic: shared.status_code,
            video_output_enabled: shared.video_output_enabled,
            force_redraw: shared.force_redraw,
            prefer_nv12: shared.prefer_nv12,
            on_notify: shared.on_notify,
            frame_listeners: shared.frame_listeners,
            frame_dirty,
            sponsor: SponsorTracker::new(),
            render_width: DEFAULT_RENDER_WIDTH,
            render_height: DEFAULT_RENDER_HEIGHT,
            explicit_render_size: false,
            video_width: 0,
            video_height: 0,
            pixel_format: SwPixelFormat::Bgra,
            nv12_supported: true,
            subtitles_active: false,
            frame_generation: 0,
            last_notified_sec: -1,
            spare_buffer: None,
            pending_audio_url: None,
            available_subtitles: Vec::new(),
            loaded_subtitles: HashMap::new(),
            next_sub_sid: 1,
            pending_subtitle_idx: None,
            file_loaded: false,
            is_paused: false,
            paused_for_cache: false,
            eof_reached: false,
            explicit_stop: false,
        }
    }

    fn notify(&self) {
        let cb = self.on_notify.read().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn notify_frame_listeners(&self) {
        let listeners: Vec<NotifyCallback> = self
            .frame_listeners
            .lock()
            .iter()
            .map(|(_, cb)| Arc::clone(cb))
            .collect();
        for cb in listeners {
            cb();
        }
    }

    fn recompute_status(&self) {
        if !self.file_loaded {
            return;
        }
        let next = if self.eof_reached {
            PlaybackStatus::Ended
        } else if self.paused_for_cache {
            PlaybackStatus::Buffering
        } else if self.is_paused {
            PlaybackStatus::Paused
        } else {
            PlaybackStatus::Playing
        };

        let mut snap = self.snapshot.write();
        if !matches!(snap.status, PlaybackStatus::Idle | PlaybackStatus::Error(_))
            && snap.status != next
        {
            snap.status = next;
        }
        let code = encode_status(&snap.status);
        self.status_code_atomic.store(code, Ordering::Release);
        self.is_playing_atomic
            .store(code == STATUS_PLAYING, Ordering::Release);
    }

    fn set_status_atomic(&self, status: PlaybackStatus) {
        let code = encode_status(&status);
        self.status_code_atomic.store(code, Ordering::Release);
        self.is_playing_atomic
            .store(code == STATUS_PLAYING, Ordering::Release);
        self.snapshot.write().status = status;
    }

    fn handle_command(&mut self, mpv: &MpvContext, cmd: PlayerCommand) {
        match cmd {
            PlayerCommand::Load {
                video_url,
                audio_url,
                subtitle_urls,
                http_headers,
                start_secs,
                sponsor_segments,
                sponsorblock_enabled,
            } => {
                self.handle_load(
                    mpv,
                    LoadRequest {
                        video_url,
                        audio_url,
                        subtitle_urls,
                        http_headers,
                        start_secs,
                        sponsor_segments,
                        sponsorblock_enabled,
                    },
                );
            }
            PlayerCommand::Play
            | PlayerCommand::Pause
            | PlayerCommand::TogglePause
            | PlayerCommand::SeekAbsolute(_)
            | PlayerCommand::SeekRelative(_) => self.handle_playback_control(mpv, &cmd),
            PlayerCommand::SetVolume(_)
            | PlayerCommand::SetMuted(_)
            | PlayerCommand::SetSpeed(_) => self.handle_audio_control(mpv, &cmd),
            PlayerCommand::SetSubtitleTrack(track) => self.select_subtitle_track(mpv, track),
            PlayerCommand::SetSponsorBlock { enabled, segments } => {
                self.sponsor.update_config(enabled, segments);
            }
            PlayerCommand::Resize(width, height) => self.handle_resize(width, height),
            PlayerCommand::Stop => self.handle_stop(mpv),
            PlayerCommand::Shutdown => {}
        }
    }

    fn handle_playback_control(&mut self, mpv: &MpvContext, cmd: &PlayerCommand) {
        match *cmd {
            PlayerCommand::Play => {
                if self.eof_reached {
                    let _ = mpv.command_async(CMD_SEEK, &["seek", "0", "absolute"]);
                    self.eof_reached = false;
                }
                if let Err(err) = mpv.set_property_flag("pause", false) {
                    warn!("mpv play failed: {err}");
                }
            }
            PlayerCommand::Pause => {
                if let Err(err) = mpv.set_property_flag("pause", true) {
                    warn!("mpv pause failed: {err}");
                }
            }
            PlayerCommand::TogglePause => {
                let paused = mpv.get_property_flag("pause").unwrap_or(self.is_paused);
                if paused && self.eof_reached {
                    let _ = mpv.command_async(CMD_SEEK, &["seek", "0", "absolute"]);
                    self.eof_reached = false;
                }
                if let Err(err) = mpv.set_property_flag("pause", !paused) {
                    warn!("mpv toggle pause failed: {err}");
                }
            }
            PlayerCommand::SeekAbsolute(secs) if self.file_loaded && secs.is_finite() => {
                let clamped = secs.max(0.0);
                self.sponsor.on_manual_seek(clamped);
                let arg = format!("{clamped:.3}");
                if let Err(err) = mpv.command_async(CMD_SEEK, &["seek", &arg, "absolute"]) {
                    warn!("mpv seek absolute failed: {err}");
                }
            }
            PlayerCommand::SeekRelative(delta) if self.file_loaded && delta.is_finite() => {
                let current = self.snapshot.read().position_secs;
                self.sponsor.on_manual_seek((current + delta).max(0.0));
                let arg = format!("{delta:.3}");
                if let Err(err) = mpv.command_async(CMD_SEEK, &["seek", &arg, "relative"]) {
                    warn!("mpv seek relative failed: {err}");
                }
            }
            _ => {}
        }
    }

    fn handle_audio_control(&self, mpv: &MpvContext, cmd: &PlayerCommand) {
        match *cmd {
            PlayerCommand::SetVolume(vol) if vol.is_finite() => {
                let clamped = vol.clamp(0.0, 1.5);
                if let Err(err) = mpv.set_property_f64("volume", clamped * 100.0) {
                    warn!("mpv set volume failed: {err}");
                } else {
                    self.snapshot.write().volume = clamped;
                    self.notify();
                }
            }
            PlayerCommand::SetMuted(muted) => {
                if let Err(err) = mpv.set_property_flag("mute", muted) {
                    warn!("mpv set mute failed: {err}");
                } else {
                    self.snapshot.write().muted = muted;
                    self.notify();
                }
            }
            PlayerCommand::SetSpeed(speed) if speed.is_finite() => {
                let clamped = speed.clamp(0.25, 2.5);
                if let Err(err) = mpv.set_property_f64("speed", clamped) {
                    warn!("mpv set speed failed: {err}");
                } else {
                    self.snapshot.write().speed = clamped;
                    self.notify();
                }
            }
            _ => {}
        }
    }

    fn handle_resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            self.explicit_render_size = false;
            self.sync_native_render_size();
            return;
        }
        let (w, h) = clamp_render_size(width, height);
        self.explicit_render_size = true;
        if w != self.render_width || h != self.render_height {
            self.render_width = w;
            self.render_height = h;
            if self.file_loaded {
                self.frame_dirty.store(true, Ordering::Release);
            }
        }
    }

    fn sync_native_render_size(&mut self) {
        if self.explicit_render_size || self.video_width == 0 || self.video_height == 0 {
            return;
        }
        // Matching native video dimensions (<= 1920x1080) activates FFmpeg's unscaled
        // ARM64 NEON `nv12_to_bgra_neon` / `yuv420p_to_bgra_neon` fast path and lets
        // GPUI's Metal shader perform free GPU scaling to any viewport size.
        let (w, h) = clamp_render_size(self.video_width, self.video_height);
        if w != self.render_width || h != self.render_height {
            self.render_width = w;
            self.render_height = h;
            if self.file_loaded {
                self.frame_dirty.store(true, Ordering::Release);
            }
        }
    }

    fn handle_stop(&mut self, mpv: &MpvContext) {
        self.explicit_stop = true;
        self.file_loaded = false;
        self.eof_reached = false;
        self.paused_for_cache = false;
        self.last_notified_sec = -1;
        self.pending_audio_url = None;
        self.available_subtitles.clear();
        self.loaded_subtitles.clear();
        self.next_sub_sid = 1;
        self.pending_subtitle_idx = None;
        self.sponsor.load(self.sponsor.is_enabled(), Vec::new());

        if let Err(err) = mpv.command_async(CMD_STOP, &["stop"]) {
            warn!("mpv stop failed: {err}");
        }

        let old = self.latest_frame.write().take();
        if let Some(frame) = old {
            self.spare_buffer = Some(frame.pixels);
        }

        self.status_code_atomic.store(STATUS_IDLE, Ordering::Release);
        self.is_playing_atomic.store(false, Ordering::Release);
        {
            let mut snap = self.snapshot.write();
            snap.status = PlaybackStatus::Idle;
            snap.position_secs = 0.0;
            snap.duration_secs = 0.0;
            snap.buffered_secs = 0.0;
            snap.video_width = 0;
            snap.video_height = 0;
            snap.subtitle_enabled = false;
            snap.active_subtitle_index = None;
            snap.last_skipped_segment = None;
        }
        self.notify_frame_listeners();
        self.notify();
    }

    fn handle_load(&mut self, mpv: &MpvContext, req: LoadRequest) {
        self.explicit_stop = false;
        self.file_loaded = false;
        self.eof_reached = false;
        self.paused_for_cache = false;
        self.last_notified_sec = -1;
        self.video_width = 0;
        self.video_height = 0;
        self.pending_audio_url = req.audio_url;
        self.available_subtitles = req.subtitle_urls;
        self.loaded_subtitles.clear();
        self.next_sub_sid = 1;
        self.pending_subtitle_idx = None;
        self.sponsor
            .load(req.sponsorblock_enabled, req.sponsor_segments);

        apply_http_headers(mpv, &req.http_headers);

        if req.start_secs.is_finite() && req.start_secs > 1.0 {
            let start_str = format!("{:.3}", req.start_secs);
            if let Err(err) = mpv.set_property_string("start", &start_str) {
                warn!("mpv set start failed: {err}");
            }
        } else {
            let _ = mpv.set_property_string("start", "none");
        }

        // Start playback unpaused and without stale subtitle selection from previous video.
        let _ = mpv.set_property_string("sid", "no");
        let _ = mpv.set_property_flag("pause", false);

        self.status_code_atomic
            .store(STATUS_LOADING, Ordering::Release);
        self.is_playing_atomic.store(false, Ordering::Release);
        {
            let mut snap = self.snapshot.write();
            snap.status = PlaybackStatus::Loading;
            snap.position_secs = if req.start_secs.is_finite() && req.start_secs > 0.0 {
                req.start_secs
            } else {
                0.0
            };
            snap.duration_secs = 0.0;
            snap.buffered_secs = 0.0;
            snap.video_width = 0;
            snap.video_height = 0;
            snap.subtitle_enabled = false;
            snap.active_subtitle_index = None;
            snap.last_skipped_segment = None;
        }
        self.notify();

        if let Err(err) = mpv.command_async(CMD_LOADFILE, &["loadfile", &req.video_url, "replace"])
        {
            warn!("mpv loadfile failed: {err}");
            self.set_status_atomic(PlaybackStatus::Error(err.to_string()));
            self.notify();
        }
    }

    fn select_subtitle_track(&mut self, mpv: &MpvContext, track: Option<usize>) {
        match track {
            None => {
                self.pending_subtitle_idx = None;
                if let Err(err) = mpv.set_property_string("sid", "no") {
                    warn!("mpv disable subtitles failed: {err}");
                    return;
                }
                let mut snap = self.snapshot.write();
                snap.subtitle_enabled = false;
                snap.active_subtitle_index = None;
                drop(snap);
                self.notify();
            }
            Some(idx) => {
                if !self.file_loaded {
                    self.pending_subtitle_idx = Some(idx);
                    return;
                }
                if let Some(&sid) = self.loaded_subtitles.get(&idx) {
                    if let Err(err) = mpv.set_property_string("sid", &sid.to_string()) {
                        warn!("mpv select loaded subtitle failed: {err}");
                        return;
                    }
                } else if let Some(sub_url) = self.available_subtitles.get(idx).cloned() {
                    if let Err(err) =
                        mpv.command_async(CMD_SUB_ADD, &["sub-add", &sub_url, "select"])
                    {
                        warn!("mpv lazy sub-add failed: {err}");
                        return;
                    }
                    let assigned_sid = self.next_sub_sid;
                    self.next_sub_sid = self.next_sub_sid.saturating_add(1);
                    self.loaded_subtitles.insert(idx, assigned_sid);
                } else {
                    warn!("requested subtitle index {idx} out of range");
                    return;
                }

                let mut snap = self.snapshot.write();
                snap.subtitle_enabled = true;
                snap.active_subtitle_index = Some(idx);
                drop(snap);
                self.notify();
            }
        }
    }

    fn handle_event(&mut self, mpv: &MpvContext, event: MpvEvent) {
        match event {
            MpvEvent::None | MpvEvent::Shutdown | MpvEvent::Other(_) => {}
            MpvEvent::StartFile => {
                self.file_loaded = false;
                self.eof_reached = false;
                self.set_status_atomic(PlaybackStatus::Loading);
                self.notify();
            }
            MpvEvent::FileLoaded => {
                self.file_loaded = true;
                self.eof_reached = false;

                if let Some(audio_url) = self.pending_audio_url.take()
                    && let Err(err) =
                        mpv.command_async(CMD_AUDIO_ADD, &["audio-add", &audio_url, "select"])
                {
                    warn!("mpv audio-add failed: {err}");
                }

                // Lazy-load ONLY the explicitly requested subtitle track (if any),
                // preventing dozens/hundreds of unsolicited timedtext requests & HTTP 429s.
                if let Some(sub_idx) = self.pending_subtitle_idx.take() {
                    self.select_subtitle_track(mpv, Some(sub_idx));
                }

                self.recompute_status();
                self.notify();
            }
            MpvEvent::EndFile {
                reason,
                error_message,
                ..
            } => {
                self.file_loaded = false;
                let mut changed = true;
                match reason {
                    EndFileReason::Eof => {
                        self.eof_reached = true;
                        self.set_status_atomic(PlaybackStatus::Ended);
                    }
                    EndFileReason::Error => {
                        let msg =
                            error_message.unwrap_or_else(|| "playback failed".to_owned());
                        self.set_status_atomic(PlaybackStatus::Error(msg));
                    }
                    EndFileReason::Stop => {
                        if self.explicit_stop {
                            self.explicit_stop = false;
                            self.set_status_atomic(PlaybackStatus::Idle);
                        } else {
                            // Likely replaced by a new `loadfile ... replace`; keep Loading status.
                            changed = false;
                        }
                    }
                    EndFileReason::Quit | EndFileReason::Redirect | EndFileReason::Unknown(_) => {
                        changed = false;
                    }
                }
                if changed {
                    self.notify();
                }
            }
            MpvEvent::Seek | MpvEvent::PlaybackRestart | MpvEvent::VideoReconfig => {
                self.frame_dirty.store(true, Ordering::Release);
            }
            MpvEvent::PropertyChange {
                userdata, value, ..
            } => {
                self.handle_property_change(mpv, userdata, value);
            }
            MpvEvent::CommandReply { userdata, error } => {
                if error < 0 {
                    let msg = crate::ffi::error_string(error);
                    warn!("mpv async command {userdata} failed: {msg} ({error})");
                    if userdata == CMD_LOADFILE {
                        self.set_status_atomic(PlaybackStatus::Error(msg));
                        self.notify();
                    }
                }
            }
            MpvEvent::LogMessage {
                prefix,
                level,
                text,
            } => {
                let trimmed = text.trim_end();
                if !trimmed.is_empty() {
                    if level == "error" || level == "fatal" {
                        warn!(target: "libmpv", prefix = %prefix, level = %level, "{trimmed}");
                    } else {
                        debug!(target: "libmpv", prefix = %prefix, level = %level, "{trimmed}");
                    }
                }
            }
        }
    }

    fn handle_property_change(&mut self, mpv: &MpvContext, userdata: u64, value: PropertyValue) {
        let should_notify = match userdata {
            PROP_TIME_POS
            | PROP_DURATION
            | PROP_CACHE_TIME
            | PROP_PAUSE
            | PROP_PAUSED_FOR_CACHE
            | PROP_EOF_REACHED => self.handle_timeline_property(mpv, userdata, value),
            PROP_VOLUME | PROP_MUTE | PROP_SPEED => self.handle_audio_property(userdata, value),
            PROP_VIDEO_W | PROP_VIDEO_H | PROP_SID => self.handle_video_property(userdata, value),
            _ => false,
        };

        if should_notify {
            self.notify();
        }
    }

    fn handle_time_pos(&mut self, mpv: &MpvContext, pos: f64) -> bool {
        if !pos.is_finite() {
            return false;
        }
        let pos = pos.max(0.0);
        let skipped = self.sponsor.check_position(pos);
        {
            let mut snap = self.snapshot.write();
            snap.position_secs = pos;
            if let Some(ref seg) = skipped {
                snap.last_skipped_segment = Some(seg.clone());
            }
        }
        if let Some(seg) = skipped {
            debug!(
                category = %seg.category.label(),
                start = seg.start_secs,
                end = seg.end_secs,
                "SponsorBlock auto-skipping segment"
            );
            let target = format!("{:.3}", seg.end_secs);
            if let Err(err) = mpv.command_async(CMD_SEEK, &["seek", &target, "absolute"]) {
                warn!("SponsorBlock seek failed: {err}");
            }
            return true;
        }
        let whole_sec = pos.floor() as i64;
        if whole_sec == self.last_notified_sec {
            false
        } else {
            self.last_notified_sec = whole_sec;
            true
        }
    }

    fn handle_timeline_property(
        &mut self,
        mpv: &MpvContext,
        userdata: u64,
        value: PropertyValue,
    ) -> bool {
        match (userdata, value) {
            (PROP_TIME_POS, PropertyValue::Double(pos)) => self.handle_time_pos(mpv, pos),
            (PROP_DURATION, PropertyValue::Double(dur)) if dur.is_finite() => {
                self.snapshot.write().duration_secs = dur.max(0.0);
                true
            }
            (PROP_CACHE_TIME, PropertyValue::Double(cache)) if cache.is_finite() => {
                self.snapshot.write().buffered_secs = cache.max(0.0);
                true
            }
            (PROP_PAUSE, PropertyValue::Flag(paused)) => {
                self.is_paused = paused;
                self.recompute_status();
                true
            }
            (PROP_PAUSED_FOR_CACHE, PropertyValue::Flag(buffering)) => {
                self.paused_for_cache = buffering;
                self.recompute_status();
                true
            }
            (PROP_EOF_REACHED, PropertyValue::Flag(eof)) => {
                self.eof_reached = eof;
                self.recompute_status();
                true
            }
            _ => false,
        }
    }

    fn handle_audio_property(&self, userdata: u64, value: PropertyValue) -> bool {
        match (userdata, value) {
            (PROP_VOLUME, PropertyValue::Double(vol)) if vol.is_finite() => {
                self.snapshot.write().volume = (vol / 100.0).clamp(0.0, 1.5);
                true
            }
            (PROP_MUTE, PropertyValue::Flag(muted)) => {
                self.snapshot.write().muted = muted;
                true
            }
            (PROP_SPEED, PropertyValue::Double(speed)) if speed.is_finite() => {
                self.snapshot.write().speed = speed.clamp(0.25, 2.5);
                true
            }
            _ => false,
        }
    }

    fn handle_video_property(&mut self, userdata: u64, value: PropertyValue) -> bool {
        match (userdata, value) {
            (PROP_VIDEO_W, PropertyValue::Int64(w)) if w > 0 => {
                let width = u32::try_from(w).unwrap_or(0);
                self.video_width = width;
                self.snapshot.write().video_width = width;
                self.sync_native_render_size();
                true
            }
            (PROP_VIDEO_H, PropertyValue::Int64(h)) if h > 0 => {
                let height = u32::try_from(h).unwrap_or(0);
                self.video_height = height;
                self.snapshot.write().video_height = height;
                self.sync_native_render_size();
                true
            }
            (PROP_SID, PropertyValue::String(sid)) => {
                let parsed_sid = sid.parse::<usize>().ok();
                let mapped_idx = parsed_sid.and_then(|s| {
                    self.loaded_subtitles
                        .iter()
                        .find_map(|(&idx, &loaded_sid)| (loaded_sid == s).then_some(idx))
                });
                self.subtitles_active = mapped_idx.is_some();
                let mut snap = self.snapshot.write();
                snap.subtitle_enabled = mapped_idx.is_some();
                snap.active_subtitle_index = mapped_idx;
                true
            }
            (PROP_SID, PropertyValue::None) => {
                self.subtitles_active = false;
                let mut snap = self.snapshot.write();
                snap.subtitle_enabled = false;
                snap.active_subtitle_index = None;
                true
            }
            _ => false,
        }
    }

    fn take_frame_buffer(&mut self, byte_len: usize) -> Vec<u8> {
        if let Some(buf) = self
            .recycled_buffer
            .lock()
            .take()
            .filter(|v| v.len() == byte_len)
        {
            return buf;
        }
        self.spare_buffer
            .take()
            .and_then(|arc| Arc::try_unwrap(arc).ok())
            .filter(|v| v.len() == byte_len)
            .unwrap_or_else(|| vec![0u8; byte_len])
    }

    fn render_nv12_frame(&mut self, mpv: &MpvContext, width: u32, height: u32) -> Option<Vec<u8>> {
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(3)?
            / 2;
        let mut buf = self.take_frame_buffer(byte_len);
        match mpv.render_sw_nv12_frame(width, height, &mut buf) {
            Ok(()) => Some(buf),
            Err(err) => {
                debug!("SW NV12 render unavailable ({err}); falling back to BGRA");
                self.nv12_supported = false;
                self.spare_buffer = Some(Arc::new(buf));
                None
            }
        }
    }

    fn render_bgra_frame(&mut self, mpv: &MpvContext, width: u32, height: u32) -> Option<Vec<u8>> {
        let byte_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let mut buf = self.take_frame_buffer(byte_len);
        let ok = match self.pixel_format {
            SwPixelFormat::Bgra => match mpv.render_sw_frame(width, height, FORMAT_BGRA, &mut buf) {
                Ok(()) => {
                    ensure_opaque_alpha(&mut buf);
                    true
                }
                Err(err) => {
                    debug!("SW format 'bgra' unsupported ({err}), falling back to 'bgr0'");
                    self.pixel_format = SwPixelFormat::Bgr0FixAlpha;
                    mpv.render_sw_frame(width, height, FORMAT_BGR0, &mut buf)
                        .inspect(|()| force_opaque_alpha(&mut buf))
                        .inspect_err(|e2| warn!("mpv SW render failed with bgr0: {e2}"))
                        .is_ok()
                }
            },
            SwPixelFormat::Bgr0FixAlpha => mpv
                .render_sw_frame(width, height, FORMAT_BGR0, &mut buf)
                .inspect(|()| force_opaque_alpha(&mut buf))
                .inspect_err(|e| warn!("mpv SW render failed: {e}"))
                .is_ok(),
        };
        if ok {
            Some(buf)
        } else {
            self.spare_buffer = Some(Arc::new(buf));
            None
        }
    }

    fn render_frame(&mut self, mpv: &MpvContext) {
        let width = self.render_width;
        let height = self.render_height;
        let try_nv12 = self.nv12_supported
            && !self.subtitles_active
            && (width & 1) == 0
            && (height & 1) == 0
            && self.prefer_nv12.load(Ordering::Acquire);

        let (format, buf) = if try_nv12 {
            if let Some(nv12_buf) = self.render_nv12_frame(mpv, width, height) {
                (VideoPixelFormat::Nv12, nv12_buf)
            } else if let Some(bgra_buf) = self.render_bgra_frame(mpv, width, height) {
                (VideoPixelFormat::Bgra, bgra_buf)
            } else {
                return;
            }
        } else if let Some(bgra_buf) = self.render_bgra_frame(mpv, width, height) {
            (VideoPixelFormat::Bgra, bgra_buf)
        } else {
            return;
        };

        self.frame_generation = self.frame_generation.wrapping_add(1);
        let frame = VideoFrame {
            width,
            height,
            format,
            pixels: Arc::new(buf),
            generation: self.frame_generation,
        };

        let previous = {
            let mut guard = self.latest_frame.write();
            guard.replace(frame)
        };
        if let Some(prev) = previous {
            self.spare_buffer = Some(prev.pixels);
        }
        self.frame_generation_atomic
            .store(self.frame_generation, Ordering::Release);
        self.notify_frame_listeners();
    }
}

fn run_player_thread(
    cmd_rx: &Receiver<PlayerCommand>,
    init_tx: &Sender<Result<()>>,
    wake: WakeHandle,
    shared: PlayerShared,
) {
    let frame_dirty = Arc::new(AtomicBool::new(false));
    let mpv = match initialize_mpv(wake, Arc::clone(&frame_dirty)) {
        Ok(ctx) => {
            let _ = init_tx.send(Ok(()));
            ctx
        }
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let mut state = EngineState::new(shared, frame_dirty);

    loop {
        // 1. Drain all queued PlayerCommands.
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, PlayerCommand::Shutdown) {
                return;
            }
            state.handle_command(&mpv, cmd);
        }

        // 2. Render (or cleanly skip) frame when libmpv flagged a dirty frame, or
        //    force a redraw when video output / a new viewport is re-enabled.
        let video_enabled = state.video_output_enabled.load(Ordering::Acquire);
        let has_update = state.frame_dirty.swap(false, Ordering::AcqRel)
            && mpv.render_update_has_frame();
        let want_redraw = video_enabled && state.force_redraw.swap(false, Ordering::AcqRel);

        if has_update {
            if video_enabled {
                state.render_frame(&mpv);
            } else if let Err(err) = mpv.skip_render_frame() {
                debug!("mpv skip render frame failed: {err}");
            }
        } else if want_redraw
            && state.file_loaded
            && state.video_width > 0
            && state.video_height > 0
        {
            state.render_frame(&mpv);
        }

        // 3. Wait for the next mpv event (or immediate wake from command/frame callback).
        let event = mpv.wait_event(0.25);
        if matches!(event, MpvEvent::Shutdown) {
            return;
        }
        state.handle_event(&mpv, event);

        // 4. Drain any remaining queued mpv events without blocking.
        loop {
            let ev = mpv.wait_event(0.0);
            match ev {
                MpvEvent::None => break,
                MpvEvent::Shutdown => return,
                other => state.handle_event(&mpv, other),
            }
        }
    }
}

fn initialize_mpv(wake: WakeHandle, frame_dirty: Arc<AtomicBool>) -> Result<MpvContext> {
    let mut mpv = MpvContext::create(wake)?;

    // Critical video output option must succeed before initialization.
    mpv.set_option_string("vo", "libmpv")?;

    // Best-effort performance & memory-optimized configuration options.
    let options = [
        ("profile", "sw-fast"),
        ("hwdec", "auto-copy"),
        ("vd-lavc-threads", "2"),
        ("sws-scaler", "fast-bilinear"),
        ("sws-fast", "yes"),
        ("sws-allow-zimg", "no"),
        ("ytdl", "no"),
        ("keep-open", "yes"),
        ("osc", "no"),
        ("osd-level", "0"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("cache", "yes"),
        ("cache-pause-initial", "no"),
        ("demuxer-lavf-probesize", "524288"),
        ("demuxer-lavf-analyzeduration", "0.5"),
        ("hls-bitrate", "max"),
        ("demuxer-max-bytes", "10MiB"),
        ("demuxer-max-back-bytes", "2MiB"),
        ("demuxer-readahead-secs", "12"),
        ("audio-client-name", "RuTube"),
        ("sub-auto", "no"),
        ("volume", "85"),
        ("volume-max", "150"),
    ];
    for (key, val) in options {
        if let Err(err) = mpv.set_option_string(key, val) {
            debug!("mpv optional option {key}={val} skipped: {err}");
        }
    }

    mpv.initialize()?;
    let _ = mpv.request_log_messages("warn");
    mpv.init_sw_render(frame_dirty)?;

    let observations = [
        (PROP_TIME_POS, "time-pos", PropertyFormat::Double),
        (PROP_DURATION, "duration", PropertyFormat::Double),
        (PROP_CACHE_TIME, "demuxer-cache-time", PropertyFormat::Double),
        (PROP_PAUSE, "pause", PropertyFormat::Flag),
        (PROP_PAUSED_FOR_CACHE, "paused-for-cache", PropertyFormat::Flag),
        (PROP_EOF_REACHED, "eof-reached", PropertyFormat::Flag),
        (PROP_VOLUME, "volume", PropertyFormat::Double),
        (PROP_MUTE, "mute", PropertyFormat::Flag),
        (PROP_SPEED, "speed", PropertyFormat::Double),
        (PROP_VIDEO_W, "video-params/w", PropertyFormat::Int64),
        (PROP_VIDEO_H, "video-params/h", PropertyFormat::Int64),
        (PROP_SID, "sid", PropertyFormat::String),
    ];
    for (id, name, fmt) in observations {
        if let Err(err) = mpv.observe_property(id, name, fmt) {
            warn!("mpv observe_property({name}) failed: {err}");
        }
    }

    Ok(mpv)
}

fn apply_http_headers(mpv: &MpvContext, headers: &[(String, String)]) {
    let mut user_agent: Option<&str> = None;
    let mut referrer: Option<&str> = None;
    let mut extra_fields: Vec<String> = Vec::new();

    for (key, value) in headers {
        let trimmed_key = key.trim();
        let trimmed_val = value.trim();
        if trimmed_key.is_empty() {
            continue;
        }
        if trimmed_key.eq_ignore_ascii_case("user-agent") {
            user_agent = Some(trimmed_val);
        } else if trimmed_key.eq_ignore_ascii_case("referer")
            || trimmed_key.eq_ignore_ascii_case("referrer")
        {
            referrer = Some(trimmed_val);
        } else if !trimmed_val.contains(',') {
            // `http-header-fields` is comma-delimited in mpv string property syntax;
            // skip comma-containing headers like `Accept` / `Accept-Language` so they
            // are not split into malformed HTTP header lines.
            extra_fields.push(format!("{trimmed_key}: {trimmed_val}"));
        }
    }

    let _ = mpv.set_property_string("user-agent", user_agent.unwrap_or(""));
    let _ = mpv.set_property_string("referrer", referrer.unwrap_or(""));
    let joined = extra_fields.join(",");
    let _ = mpv.set_property_string("http-header-fields", &joined);
}

/// Ensures alpha bytes are `255` when rendering opaque video.
/// Fast-paths if the sampled pixels already have `alpha == 255`.
fn ensure_opaque_alpha(bgra: &mut [u8]) {
    let first_alpha = bgra.get(3).copied().unwrap_or(255);
    let mid_idx = ((bgra.len() / 8) * 4).saturating_add(3);
    let mid_alpha = bgra.get(mid_idx).copied().unwrap_or(255);
    let last_alpha = bgra.last().copied().unwrap_or(255);

    if first_alpha != 255 || mid_alpha != 255 || last_alpha != 255 {
        force_opaque_alpha(bgra);
    }
}

fn force_opaque_alpha(bgra: &mut [u8]) {
    for px in bgra.chunks_exact_mut(4) {
        px[3] = 255;
    }
}

/// Clamps requested render dimensions into `[320..=1920] x [180..=1080]` while preserving
/// aspect ratio and keeping dimensions even for scaler alignment.
pub fn clamp_render_size(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (DEFAULT_RENDER_WIDTH, DEFAULT_RENDER_HEIGHT);
    }

    let aspect = f64::from(width) / f64::from(height);
    let mut w = f64::from(width).clamp(f64::from(MIN_RENDER_WIDTH), f64::from(MAX_RENDER_WIDTH));
    let mut h = (w / aspect).round();

    if h > f64::from(MAX_RENDER_HEIGHT) {
        h = f64::from(MAX_RENDER_HEIGHT);
        w = (h * aspect)
            .round()
            .clamp(f64::from(MIN_RENDER_WIDTH), f64::from(MAX_RENDER_WIDTH));
    } else if h < f64::from(MIN_RENDER_HEIGHT) {
        h = f64::from(MIN_RENDER_HEIGHT);
        w = (h * aspect)
            .round()
            .clamp(f64::from(MIN_RENDER_WIDTH), f64::from(MAX_RENDER_WIDTH));
    }

    let w_even = ((w as u32) & !1).clamp(MIN_RENDER_WIDTH, MAX_RENDER_WIDTH);
    let h_even = ((h as u32) & !1).clamp(MIN_RENDER_HEIGHT, MAX_RENDER_HEIGHT);
    (w_even, h_even)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn clamps_render_size_preserving_aspect() {
        assert_eq!(clamp_render_size(0, 0), (1280, 720));
        assert_eq!(clamp_render_size(320, 180), (320, 180));
        assert_eq!(clamp_render_size(1280, 720), (1280, 720));
        assert_eq!(clamp_render_size(3840, 2160), (1920, 1080));
        assert_eq!(clamp_render_size(160, 90), (320, 180));
    }

    fn load_test_stream(player: &MpvPlayer, duration_secs: u32) {
        player
            .send(PlayerCommand::Load {
                video_url: format!("av://lavfi:testsrc=duration={duration_secs}:size=320x180:rate=15"),
                audio_url: None,
                subtitle_urls: Vec::new(),
                http_headers: Vec::new(),
                start_secs: 0.0,
                sponsor_segments: Vec::new(),
                sponsorblock_enabled: false,
            })
            .unwrap_or_else(|e| panic!("load failed: {e}"));
    }

    fn wait_for_snapshot(
        player: &MpvPlayer,
        timeout: Duration,
        predicate: impl Fn(&PlayerSnapshot) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate(&player.snapshot()) {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn wait_for_frame(
        player: &MpvPlayer,
        min_generation: u64,
        timeout: Duration,
    ) -> Option<VideoFrame> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(frame) = player.latest_frame_if_newer(min_generation) {
                return Some(frame);
            }
            thread::sleep(Duration::from_millis(15));
        }
        None
    }

    fn wait_for_resized_frame(
        player: &MpvPlayer,
        prev_gen: u64,
        width: u32,
        height: u32,
        timeout: Duration,
    ) -> Option<VideoFrame> {
        player
            .resize(width, height)
            .unwrap_or_else(|e| panic!("resize {width}x{height} failed: {e}"));
        player
            .play()
            .unwrap_or_else(|e| panic!("play after resize failed: {e}"));

        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(frame) = player.latest_frame_if_newer(prev_gen)
                && frame.width == width
                && frame.height == height
            {
                return Some(frame);
            }
            thread::sleep(Duration::from_millis(15));
        }
        None
    }

    fn assert_opaque_nonzero_bgra(frame: &VideoFrame, width: u32, height: u32) {
        assert_eq!(frame.width, width);
        assert_eq!(frame.height, height);
        assert_eq!(frame.pixels.len(), (width as usize) * (height as usize) * 4);
        assert!(frame.generation >= 1);

        let mut has_nonzero_rgb = false;
        for px in frame.pixels.chunks_exact(4) {
            assert_eq!(px[3], 255, "expected BGRA alpha channel to be 255");
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                has_nonzero_rgb = true;
            }
        }
        assert!(has_nonzero_rgb, "rendered frame pixels were all zero");
    }

    fn verify_volume_mute_and_speed(player: &MpvPlayer) {
        // Volume clamping: negative clamps to 0.0, excessive clamps to 1.5.
        player
            .set_volume(-0.5)
            .unwrap_or_else(|e| panic!("set_volume(-0.5) failed: {e}"));
        assert!(
            wait_for_snapshot(player, Duration::from_secs(2), |s| s.volume <= 0.01),
            "expected volume clamped to 0.0, got {}",
            player.snapshot().volume
        );

        player
            .set_volume(2.5)
            .unwrap_or_else(|e| panic!("set_volume(2.5) failed: {e}"));
        assert!(
            wait_for_snapshot(player, Duration::from_secs(2), |s| (s.volume - 1.5).abs() < 0.05),
            "expected volume clamped to 1.5, got {}",
            player.snapshot().volume
        );

        // Mute toggle: true then false.
        player
            .set_muted(true)
            .unwrap_or_else(|e| panic!("set_muted(true) failed: {e}"));
        assert!(wait_for_snapshot(player, Duration::from_secs(2), |s| s.muted));

        player
            .set_muted(false)
            .unwrap_or_else(|e| panic!("set_muted(false) failed: {e}"));
        assert!(wait_for_snapshot(player, Duration::from_secs(2), |s| !s.muted));

        // Speed control.
        player
            .set_speed(1.5)
            .unwrap_or_else(|e| panic!("set_speed(1.5) failed: {e}"));
        assert!(wait_for_snapshot(player, Duration::from_secs(2), |s| {
            (s.speed - 1.5).abs() < 0.05
        }));
    }

    fn verify_seek_and_resize(player: &MpvPlayer) {
        player
            .seek_absolute(1.0)
            .unwrap_or_else(|e| panic!("seek_absolute(1.0) failed: {e}"));
        assert!(
            wait_for_snapshot(player, Duration::from_secs(2), |s| s.position_secs >= 0.7),
            "expected position >= 0.7 after seek_absolute(1.0), got {}",
            player.snapshot().position_secs
        );

        player
            .seek_relative(0.2)
            .unwrap_or_else(|e| panic!("seek_relative(0.2) failed: {e}"));

        let pre_resize_gen = player.latest_frame().map_or(0, |f| f.generation);
        assert!(
            wait_for_resized_frame(player, pre_resize_gen, 480, 270, Duration::from_secs(2))
                .is_some(),
            "expected resized 480x270 frame"
        );

        player
            .pause()
            .unwrap_or_else(|e| panic!("pause failed: {e}"));
        player
            .toggle_pause()
            .unwrap_or_else(|e| panic!("toggle_pause failed: {e}"));
    }

    #[test]
    fn real_libmpv_renders_synthetic_stream_and_handles_controls() {
        let (major, minor) = MpvPlayer::api_version();
        assert!(
            major >= 2,
            "expected libmpv API >= 2.0, got {major}.{minor}"
        );

        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_counter = Arc::clone(&notify_count);
        let player = MpvPlayer::with_notify(Arc::new(move || {
            notify_counter.fetch_add(1, Ordering::Relaxed);
        }))
        .unwrap_or_else(|e| panic!("failed to start MpvPlayer: {e}"));

        player
            .resize(320, 180)
            .unwrap_or_else(|e| panic!("resize failed: {e}"));
        load_test_stream(&player, 2);

        let frame = wait_for_frame(&player, 0, Duration::from_secs(3)).unwrap_or_else(|| {
            panic!(
                "timed out waiting for rendered VideoFrame; snapshot={:?}",
                player.snapshot()
            )
        });
        assert_opaque_nonzero_bgra(&frame, 320, 180);
        assert!(notify_count.load(Ordering::Relaxed) > 0);

        // Exercise pause, volume, mute, and speed commands.
        player.pause().unwrap_or_else(|e| panic!("pause failed: {e}"));
        player
            .set_volume(0.5)
            .unwrap_or_else(|e| panic!("set_volume failed: {e}"));
        player
            .set_muted(true)
            .unwrap_or_else(|e| panic!("set_muted failed: {e}"));
        player
            .set_speed(1.5)
            .unwrap_or_else(|e| panic!("set_speed failed: {e}"));

        assert!(
            wait_for_snapshot(&player, Duration::from_secs(2), |snap| {
                matches!(snap.status, PlaybackStatus::Paused | PlaybackStatus::Ended)
                    && (snap.volume - 0.5).abs() < 0.05
                    && snap.muted
                    && (snap.speed - 1.5).abs() < 0.05
            }),
            "control state did not converge: {:?}",
            player.snapshot()
        );

        assert!(
            wait_for_resized_frame(&player, frame.generation, 480, 270, Duration::from_secs(2))
                .is_some(),
            "expected resized 480x270 frame after Resize command"
        );

        // Stop should return to Idle and clear latest_frame.
        player.stop().unwrap_or_else(|e| panic!("stop failed: {e}"));
        assert!(wait_for_snapshot(&player, Duration::from_secs(2), |s| {
            s.status == PlaybackStatus::Idle && player.latest_frame().is_none()
        }));
        assert_eq!(player.snapshot().status, PlaybackStatus::Idle);
        assert!(player.latest_frame().is_none());

        player.shutdown();
    }

    #[test]
    fn real_libmpv_sponsorblock_auto_skips_segment() {
        use rutube_core::{SponsorCategory, SponsorSegment};

        let player =
            MpvPlayer::new().unwrap_or_else(|e| panic!("failed to start MpvPlayer: {e}"));
        player
            .resize(320, 180)
            .unwrap_or_else(|e| panic!("resize failed: {e}"));

        let segment = SponsorSegment {
            uuid: "test-sponsor-seg-1".to_owned(),
            category: SponsorCategory::Sponsor,
            start_secs: 0.0,
            end_secs: 2.5,
            video_duration_secs: Some(5.0),
        };

        player
            .send(PlayerCommand::Load {
                video_url: "av://lavfi:testsrc=duration=5:size=320x180:rate=15".to_owned(),
                audio_url: None,
                subtitle_urls: Vec::new(),
                http_headers: Vec::new(),
                start_secs: 0.0,
                sponsor_segments: vec![segment.clone()],
                sponsorblock_enabled: true,
            })
            .unwrap_or_else(|e| panic!("load failed: {e}"));

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut skipped = false;
        while Instant::now() < deadline {
            let snap = player.snapshot();
            if snap.last_skipped_segment.as_ref().map(|s| s.uuid.as_str())
                == Some("test-sponsor-seg-1")
            {
                skipped = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        assert!(
            skipped,
            "expected SponsorBlock segment to auto-skip; snapshot={:?}",
            player.snapshot()
        );

        player.clear_last_skipped_segment();
        assert!(player.snapshot().last_skipped_segment.is_none());
        player.shutdown();
    }

    #[test]
    fn real_libmpv_seek_while_idle_is_clean_noop() {
        let player =
            MpvPlayer::new().unwrap_or_else(|e| panic!("failed to start MpvPlayer: {e}"));

        let initial = player.snapshot();
        assert_eq!(initial.status, PlaybackStatus::Idle);
        assert!((initial.position_secs - 0.0).abs() < f64::EPSILON);

        // Regression check: seeking while idle must be a clean no-op without crashing or altering state.
        player
            .seek_absolute(10.0)
            .unwrap_or_else(|e| panic!("seek_absolute while idle failed: {e}"));
        player
            .seek_relative(-5.0)
            .unwrap_or_else(|e| panic!("seek_relative while idle failed: {e}"));
        player
            .seek_absolute(f64::NAN)
            .unwrap_or_else(|e| panic!("seek_absolute(NaN) while idle failed: {e}"));
        player
            .seek_relative(f64::INFINITY)
            .unwrap_or_else(|e| panic!("seek_relative(inf) while idle failed: {e}"));

        // Give the background player thread time to drain commands and run event ticks.
        thread::sleep(Duration::from_millis(120));

        let after = player.snapshot();
        assert_eq!(after.status, PlaybackStatus::Idle);
        assert!((after.position_secs - 0.0).abs() < f64::EPSILON);
        assert!(player.latest_frame().is_none());

        player.shutdown();
    }

    #[test]
    fn real_libmpv_volume_speed_mute_and_frame_generation() {
        let notify_count = Arc::new(AtomicUsize::new(0));
        let notify_counter = Arc::clone(&notify_count);

        {
            let player = MpvPlayer::with_notify(Arc::new(move || {
                notify_counter.fetch_add(1, Ordering::Relaxed);
            }))
            .unwrap_or_else(|e| panic!("failed to start MpvPlayer: {e}"));

            player
                .resize(320, 180)
                .unwrap_or_else(|e| panic!("initial resize failed: {e}"));
            load_test_stream(&player, 3);

            let f1 = wait_for_frame(&player, 0, Duration::from_secs(3)).unwrap_or_else(|| {
                panic!(
                    "timed out waiting for first frame; snap={:?}",
                    player.snapshot()
                )
            });
            assert!(f1.generation >= 1);
            assert!(notify_count.load(Ordering::Relaxed) > 0);

            // Pause playback so frame generation stabilizes, verify latest_frame_if_newer(gen) is None.
            player.pause().unwrap_or_else(|e| panic!("pause failed: {e}"));
            assert!(wait_for_snapshot(&player, Duration::from_secs(2), |s| {
                s.status == PlaybackStatus::Paused
            }));

            thread::sleep(Duration::from_millis(60));
            let paused_frame = player
                .latest_frame()
                .unwrap_or_else(|| panic!("expected frame while paused"));
            assert!(
                player.latest_frame_if_newer(paused_frame.generation).is_none(),
                "latest_frame_if_newer must return None for the current generation"
            );

            // Resume via toggle_pause and verify a newer frame arrives.
            player
                .toggle_pause()
                .unwrap_or_else(|e| panic!("toggle_pause failed: {e}"));
            let f2 = wait_for_frame(&player, paused_frame.generation, Duration::from_secs(2))
                .unwrap_or_else(|| {
                    panic!(
                        "expected newer frame after resuming; snap={:?}",
                        player.snapshot()
                    )
                });
            assert!(f2.generation > paused_frame.generation);

            verify_volume_mute_and_speed(&player);
            verify_seek_and_resize(&player);
            // Intentionally drop `player` here without calling `player.shutdown()`.
        }
    }

    #[test]
    fn real_libmpv_attaches_external_audio_and_lazy_loads_subtitles() {
        let player = MpvPlayer::new().unwrap_or_else(|e| panic!("MpvPlayer::new failed: {e}"));

        // Pass an external synthetic audio stream + 50 unreachable subtitle URLs.
        // Because subtitles are lazy-loaded, loading must succeed rapidly without touching
        // any of the 50 subtitle URLs!
        let fake_subs: Vec<String> = (0..50)
            .map(|i| format!("https://127.0.0.1:1/never-fetched-{i}.vtt"))
            .collect();

        player
            .send(PlayerCommand::Load {
                video_url: "av://lavfi:testsrc=duration=2:size=320x180:rate=15".to_owned(),
                audio_url: Some("av://lavfi:sine=frequency=440:duration=2".to_owned()),
                subtitle_urls: fake_subs,
                http_headers: vec![
                    ("User-Agent".to_owned(), "RuTubeTest/1.0".to_owned()),
                    (
                        "Accept".to_owned(),
                        "text/html,application/xhtml+xml,*/*;q=0.8".to_owned(),
                    ),
                    ("Accept-Language".to_owned(), "en-us,en;q=0.5".to_owned()),
                ],
                start_secs: 0.0,
                sponsor_segments: Vec::new(),
                sponsorblock_enabled: false,
            })
            .unwrap_or_else(|e| panic!("load failed: {e}"));

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut got_frame = false;
        while Instant::now() < deadline {
            if let Some(frame) = player.latest_frame()
                && frame.width > 0
                && frame.height > 0
            {
                got_frame = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(got_frame, "expected video frame with external audio attached");

        let snap = player.snapshot();
        assert!(!snap.subtitle_enabled);
        assert_eq!(snap.active_subtitle_index, None);

        player.shutdown();
    }

    #[test]
    fn real_libmpv_resumes_video_frames_after_background_audio_and_paused_remount() {
        let player = MpvPlayer::new().unwrap_or_else(|e| panic!("MpvPlayer::new failed: {e}"));
        player
            .resize(320, 180)
            .unwrap_or_else(|e| panic!("resize failed: {e}"));
        load_test_stream(&player, 6);

        let initial = wait_for_frame(&player, 0, Duration::from_secs(3))
            .unwrap_or_else(|| panic!("expected initial frame; snap={:?}", player.snapshot()));
        assert_opaque_nonzero_bgra(&initial, 320, 180);

        // Simulate background audio mode (all windows closed), including macOS NV12 mode.
        #[cfg(target_os = "macos")]
        player.set_prefer_nv12(true);
        player.set_video_output_enabled(false);
        thread::sleep(Duration::from_millis(80));
        let gen_while_disabled = player.frame_generation();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            player.frame_generation(),
            gen_while_disabled,
            "no new video frames should be published while video output is disabled"
        );

        // Reopen window -> video frames must resume immediately and keep advancing.
        player.set_video_output_enabled(true);
        let resumed_1 = wait_for_frame(&player, gen_while_disabled, Duration::from_secs(2))
            .unwrap_or_else(|| {
                panic!(
                    "expected video frames to resume after set_video_output_enabled(true); snap={:?}",
                    player.snapshot()
                )
            });
        assert_eq!(resumed_1.width, 320);
        assert_eq!(resumed_1.height, 180);
        assert!(!resumed_1.pixels.is_empty());

        let resumed_2 = wait_for_frame(&player, resumed_1.generation, Duration::from_secs(2))
            .unwrap_or_else(|| {
                panic!(
                    "expected continuous video frames after resume; snap={:?}",
                    player.snapshot()
                )
            });
        assert!(resumed_2.generation > resumed_1.generation);

        // Switch back to BGRA to assert pixel opacity on the paused remount redraw.
        player.set_prefer_nv12(false);

        // Pause, consume latest_frame via single-viewport take, then mount a new viewport:
        // the new viewport must still receive a redrawn frame while paused.
        player.pause().unwrap_or_else(|e| panic!("pause failed: {e}"));
        assert!(wait_for_snapshot(&player, Duration::from_secs(2), |s| {
            s.status == PlaybackStatus::Paused
        }));
        thread::sleep(Duration::from_millis(60));

        player.register_viewport();
        let taken = player.take_latest_frame_if_newer(0);
        assert!(taken.is_some(), "expected single viewport to take latest frame");
        assert!(player.latest_frame().is_none());
        let paused_gen = player.frame_generation();

        // Simulate closing old viewport and mounting a new window viewport while paused.
        player.unregister_viewport();
        player.register_viewport();
        let redrawn = wait_for_frame(&player, paused_gen, Duration::from_secs(2)).unwrap_or_else(
            || {
                panic!(
                    "expected immediate redraw when mounting viewport while paused; snap={:?}",
                    player.snapshot()
                )
            },
        );
        assert_opaque_nonzero_bgra(&redrawn, 320, 180);
        player.unregister_viewport();

        player.shutdown();
    }
}
