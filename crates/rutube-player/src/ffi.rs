#![expect(unsafe_code)]
#![allow(non_camel_case_types, dead_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::Mutex;
use rutube_core::{CoreError, Result};

// ---------------------------------------------------------------------------
// Raw C FFI bindings verified against libmpv 2.6.0
// (/opt/homebrew/include/mpv/client.h and /opt/homebrew/include/mpv/render.h)
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct MpvRenderContext {
    _private: [u8; 0],
}

pub type mpv_format = c_int;
pub const MPV_FORMAT_NONE: mpv_format = 0;
pub const MPV_FORMAT_STRING: mpv_format = 1;
pub const MPV_FORMAT_OSD_STRING: mpv_format = 2;
pub const MPV_FORMAT_FLAG: mpv_format = 3;
pub const MPV_FORMAT_INT64: mpv_format = 4;
pub const MPV_FORMAT_DOUBLE: mpv_format = 5;
pub const MPV_FORMAT_NODE: mpv_format = 6;
pub const MPV_FORMAT_NODE_ARRAY: mpv_format = 7;
pub const MPV_FORMAT_NODE_MAP: mpv_format = 8;
pub const MPV_FORMAT_BYTE_ARRAY: mpv_format = 9;

pub type mpv_error = c_int;
pub const MPV_ERROR_SUCCESS: mpv_error = 0;
pub const MPV_ERROR_EVENT_QUEUE_FULL: mpv_error = -1;
pub const MPV_ERROR_NOMEM: mpv_error = -2;
pub const MPV_ERROR_UNINITIALIZED: mpv_error = -3;
pub const MPV_ERROR_INVALID_PARAMETER: mpv_error = -4;
pub const MPV_ERROR_OPTION_NOT_FOUND: mpv_error = -5;
pub const MPV_ERROR_OPTION_FORMAT: mpv_error = -6;
pub const MPV_ERROR_OPTION_ERROR: mpv_error = -7;
pub const MPV_ERROR_PROPERTY_NOT_FOUND: mpv_error = -8;
pub const MPV_ERROR_PROPERTY_FORMAT: mpv_error = -9;
pub const MPV_ERROR_PROPERTY_UNAVAILABLE: mpv_error = -10;
pub const MPV_ERROR_PROPERTY_ERROR: mpv_error = -11;
pub const MPV_ERROR_COMMAND: mpv_error = -12;
pub const MPV_ERROR_LOADING_FAILED: mpv_error = -13;
pub const MPV_ERROR_AO_INIT_FAILED: mpv_error = -14;
pub const MPV_ERROR_VO_INIT_FAILED: mpv_error = -15;
pub const MPV_ERROR_NOTHING_TO_PLAY: mpv_error = -16;
pub const MPV_ERROR_UNKNOWN_FORMAT: mpv_error = -17;
pub const MPV_ERROR_UNSUPPORTED: mpv_error = -18;
pub const MPV_ERROR_NOT_IMPLEMENTED: mpv_error = -19;
pub const MPV_ERROR_GENERIC: mpv_error = -20;

pub type mpv_event_id = c_int;
pub const MPV_EVENT_NONE: mpv_event_id = 0;
pub const MPV_EVENT_SHUTDOWN: mpv_event_id = 1;
pub const MPV_EVENT_LOG_MESSAGE: mpv_event_id = 2;
pub const MPV_EVENT_GET_PROPERTY_REPLY: mpv_event_id = 3;
pub const MPV_EVENT_SET_PROPERTY_REPLY: mpv_event_id = 4;
pub const MPV_EVENT_COMMAND_REPLY: mpv_event_id = 5;
pub const MPV_EVENT_START_FILE: mpv_event_id = 6;
pub const MPV_EVENT_END_FILE: mpv_event_id = 7;
pub const MPV_EVENT_FILE_LOADED: mpv_event_id = 8;
pub const MPV_EVENT_IDLE: mpv_event_id = 11;
pub const MPV_EVENT_TICK: mpv_event_id = 14;
pub const MPV_EVENT_CLIENT_MESSAGE: mpv_event_id = 16;
pub const MPV_EVENT_VIDEO_RECONFIG: mpv_event_id = 17;
pub const MPV_EVENT_AUDIO_RECONFIG: mpv_event_id = 18;
pub const MPV_EVENT_SEEK: mpv_event_id = 20;
pub const MPV_EVENT_PLAYBACK_RESTART: mpv_event_id = 21;
pub const MPV_EVENT_PROPERTY_CHANGE: mpv_event_id = 22;
pub const MPV_EVENT_QUEUE_OVERFLOW: mpv_event_id = 24;
pub const MPV_EVENT_HOOK: mpv_event_id = 25;

pub type mpv_end_file_reason = c_int;
pub const MPV_END_FILE_REASON_EOF: mpv_end_file_reason = 0;
pub const MPV_END_FILE_REASON_STOP: mpv_end_file_reason = 2;
pub const MPV_END_FILE_REASON_QUIT: mpv_end_file_reason = 3;
pub const MPV_END_FILE_REASON_ERROR: mpv_end_file_reason = 4;
pub const MPV_END_FILE_REASON_REDIRECT: mpv_end_file_reason = 5;

#[repr(C)]
pub struct MpvEventRaw {
    pub event_id: mpv_event_id,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventPropertyRaw {
    pub name: *const c_char,
    pub format: mpv_format,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct MpvEventLogMessageRaw {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

#[repr(C)]
pub struct MpvEventEndFileRaw {
    pub reason: mpv_end_file_reason,
    pub error: c_int,
    pub playlist_entry_id: i64,
    pub playlist_insert_id: i64,
    pub playlist_insert_num_entries: c_int,
}

pub type mpv_render_param_type = c_int;
pub const MPV_RENDER_PARAM_INVALID: mpv_render_param_type = 0;
pub const MPV_RENDER_PARAM_API_TYPE: mpv_render_param_type = 1;
pub const MPV_RENDER_PARAM_ADVANCED_CONTROL: mpv_render_param_type = 10;
pub const MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME: mpv_render_param_type = 12;
pub const MPV_RENDER_PARAM_SKIP_RENDERING: mpv_render_param_type = 13;
pub const MPV_RENDER_PARAM_SW_SIZE: mpv_render_param_type = 17;
pub const MPV_RENDER_PARAM_SW_FORMAT: mpv_render_param_type = 18;
pub const MPV_RENDER_PARAM_SW_STRIDE: mpv_render_param_type = 19;
pub const MPV_RENDER_PARAM_SW_POINTER: mpv_render_param_type = 20;

#[repr(C)]
pub struct MpvRenderParam {
    pub r#type: mpv_render_param_type,
    pub data: *mut c_void,
}

pub const MPV_RENDER_API_TYPE_SW: &CStr = c"sw";
pub const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

pub type mpv_render_update_fn = Option<unsafe extern "C" fn(cb_ctx: *mut c_void)>;

unsafe extern "C" {
    pub fn mpv_client_api_version() -> c_ulong;
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_free(data: *mut c_void);

    pub fn mpv_create() -> *mut MpvHandle;
    pub fn mpv_initialize(ctx: *mut MpvHandle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut MpvHandle);

    pub fn mpv_set_option_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_set_property(
        ctx: *mut MpvHandle,
        name: *const c_char,
        format: mpv_format,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_set_property_string(
        ctx: *mut MpvHandle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_get_property(
        ctx: *mut MpvHandle,
        name: *const c_char,
        format: mpv_format,
        data: *mut c_void,
    ) -> c_int;

    pub fn mpv_command(ctx: *mut MpvHandle, args: *const *const c_char) -> c_int;
    pub fn mpv_command_async(
        ctx: *mut MpvHandle,
        reply_userdata: u64,
        args: *const *const c_char,
    ) -> c_int;
    pub fn mpv_observe_property(
        mpv: *mut MpvHandle,
        reply_userdata: u64,
        name: *const c_char,
        format: mpv_format,
    ) -> c_int;
    pub fn mpv_request_log_messages(ctx: *mut MpvHandle, min_level: *const c_char) -> c_int;

    pub fn mpv_wait_event(ctx: *mut MpvHandle, timeout: f64) -> *mut MpvEventRaw;
    pub fn mpv_wakeup(ctx: *mut MpvHandle);

    pub fn mpv_render_context_create(
        res: *mut *mut MpvRenderContext,
        mpv: *mut MpvHandle,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_render(
        ctx: *mut MpvRenderContext,
        params: *mut MpvRenderParam,
    ) -> c_int;
    pub fn mpv_render_context_update(ctx: *mut MpvRenderContext) -> u64;
    pub fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderContext,
        callback: mpv_render_update_fn,
        callback_ctx: *mut c_void,
    );
    pub fn mpv_render_context_report_swap(ctx: *mut MpvRenderContext);
    pub fn mpv_render_context_free(ctx: *mut MpvRenderContext);
}

// ---------------------------------------------------------------------------
// Safe Rust wrappers around libmpv handles, render context, and events
// ---------------------------------------------------------------------------

/// Returns the raw `MPV_CLIENT_API_VERSION` value reported by the loaded `libmpv`.
pub fn client_api_version_raw() -> u64 {
    // SAFETY: `mpv_client_api_version` is a pure function returning a compile-time constant.
    #[allow(clippy::unnecessary_cast)]
    let raw = unsafe { mpv_client_api_version() } as u64;
    raw
}

/// Returns `(major, minor)` of the loaded `libmpv` client API version.
pub fn client_api_version() -> (u16, u16) {
    let raw = client_api_version_raw();
    (((raw >> 16) & 0xffff) as u16, (raw & 0xffff) as u16)
}

/// Returns a human-readable description for a libmpv error code.
pub fn error_string(code: c_int) -> String {
    // SAFETY: `mpv_error_string` always returns a valid static NUL-terminated C string.
    let ptr = unsafe { mpv_error_string(code) };
    if ptr.is_null() {
        return format!("mpv error {code}");
    }
    // SAFETY: `ptr` is non-null and points to a static NUL-terminated string.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn check_err(code: c_int, context: &str) -> Result<()> {
    if code >= MPV_ERROR_SUCCESS {
        Ok(())
    } else {
        Err(CoreError::Player(format!(
            "{context}: {} ({code})",
            error_string(code)
        )))
    }
}

fn to_cstring(s: &str, label: &str) -> Result<CString> {
    CString::new(s)
        .map_err(|_| CoreError::Player(format!("{label} contains interior NUL byte")))
}

fn build_c_command_args(args: &[&str]) -> Result<(Vec<CString>, Vec<*const c_char>)> {
    let c_args: Vec<CString> = args
        .iter()
        .map(|a| to_cstring(a, "command arg"))
        .collect::<Result<_>>()?;
    let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(ptr::null());
    Ok((c_args, ptrs))
}

/// Internal thread-safe wrapper solely for calling `mpv_wakeup` from other threads.
struct RawWakePtr(NonNull<MpvHandle>);

// SAFETY: `mpv_wakeup` is explicitly documented in client.h as thread-safe and safe to
// call from any thread while the `MpvHandle` is alive. Lifetime is guarded by `WakeHandle`'s
// `Mutex<Option<RawWakePtr>>`, which is invalidated before `mpv_terminate_destroy`.
unsafe impl Send for RawWakePtr {}

/// Thread-safe handle that can wake up a blocked `mpv_wait_event` call without
/// risking use-after-free during shutdown.
#[derive(Clone, Default)]
pub struct WakeHandle {
    inner: Arc<Mutex<Option<RawWakePtr>>>,
}

impl WakeHandle {
    pub fn new() -> Self {
        Self::default()
    }

    fn bind(&self, ptr: NonNull<MpvHandle>) {
        *self.inner.lock() = Some(RawWakePtr(ptr));
    }

    fn invalidate(&self) {
        *self.inner.lock() = None;
    }

    pub fn wakeup(&self) {
        let guard = self.inner.lock();
        if let Some(raw) = guard.as_ref() {
            // SAFETY: `raw.0` is live while stored in the mutex; `invalidate()` clears it
            // under this same lock before `mpv_terminate_destroy` is ever invoked.
            unsafe {
                mpv_wakeup(raw.0.as_ptr());
            }
        }
    }
}

/// State passed as `callback_ctx` to `mpv_render_context_set_update_callback`.
/// Owned by `MpvContext` and kept alive until AFTER `mpv_render_context_free`.
struct UpdateCallbackState {
    frame_dirty: Arc<AtomicBool>,
    mpv: *mut MpvHandle,
}

/// Callback invoked by libmpv on an internal thread when a new video frame is ready.
/// Never calls any `mpv_render_*` or blocking libmpv functions.
unsafe extern "C" fn render_update_trampoline(cb_ctx: *mut c_void) {
    if cb_ctx.is_null() {
        return;
    }
    // SAFETY: `cb_ctx` points to a heap-allocated `UpdateCallbackState` owned by
    // `MpvContext`, which clears the callback and frees the render context before
    // dropping `UpdateCallbackState` or destroying `mpv`.
    let state = unsafe { &*(cb_ctx as *const UpdateCallbackState) };
    state.frame_dirty.store(true, Ordering::Release);
    if !state.mpv.is_null() {
        // SAFETY: `mpv_wakeup` is non-blocking and documented safe from render threads;
        // `state.mpv` outlives the render context.
        unsafe {
            mpv_wakeup(state.mpv);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyFormat {
    Flag,
    Int64,
    Double,
    String,
}

impl PropertyFormat {
    fn as_raw(self) -> mpv_format {
        match self {
            Self::Flag => MPV_FORMAT_FLAG,
            Self::Int64 => MPV_FORMAT_INT64,
            Self::Double => MPV_FORMAT_DOUBLE,
            Self::String => MPV_FORMAT_STRING,
        }
    }
}

#[derive(Debug, Clone)]
pub enum PropertyValue {
    None,
    Flag(bool),
    Int64(i64),
    Double(f64),
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndFileReason {
    Eof,
    Stop,
    Quit,
    Error,
    Redirect,
    Unknown(i32),
}

impl EndFileReason {
    fn from_raw(raw: mpv_end_file_reason) -> Self {
        match raw {
            MPV_END_FILE_REASON_EOF => Self::Eof,
            MPV_END_FILE_REASON_STOP => Self::Stop,
            MPV_END_FILE_REASON_QUIT => Self::Quit,
            MPV_END_FILE_REASON_ERROR => Self::Error,
            MPV_END_FILE_REASON_REDIRECT => Self::Redirect,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug)]
pub enum MpvEvent {
    None,
    Shutdown,
    StartFile,
    FileLoaded,
    EndFile {
        reason: EndFileReason,
        error: i32,
        error_message: Option<String>,
    },
    Seek,
    PlaybackRestart,
    VideoReconfig,
    PropertyChange {
        userdata: u64,
        name: String,
        value: PropertyValue,
    },
    LogMessage {
        prefix: String,
        level: String,
        text: String,
    },
    CommandReply {
        userdata: u64,
        error: i32,
    },
    Other(i32),
}

/// Safe owner of a `libmpv` handle and its software `mpv_render_context`.
///
/// Must stay on the dedicated player OS thread. Its `Drop` implementation strictly
/// enforces the teardown sequence mandated by `render.h`:
/// 1. Invalidate external `WakeHandle`
/// 2. Clear the render update callback (`None`)
/// 3. Free `mpv_render_context`
/// 4. Drop callback context memory
/// 5. Call `mpv_terminate_destroy`
pub struct MpvContext {
    handle: NonNull<MpvHandle>,
    render_ctx: Option<NonNull<MpvRenderContext>>,
    update_cb_state: Option<Box<UpdateCallbackState>>,
    wake_handle: WakeHandle,
}

impl MpvContext {
    pub fn create(wake_handle: WakeHandle) -> Result<Self> {
        // SAFETY: `mpv_create` takes no arguments and returns a new handle or NULL.
        let raw = unsafe { mpv_create() };
        let Some(handle) = NonNull::new(raw) else {
            return Err(CoreError::Player(
                "mpv_create() returned null (ensure LC_NUMERIC=C and sufficient memory)".into(),
            ));
        };
        wake_handle.bind(handle);
        Ok(Self {
            handle,
            render_ctx: None,
            update_cb_state: None,
            wake_handle,
        })
    }

    fn call_c_string_setter(
        &self,
        kind: &str,
        name: &str,
        value: &str,
        setter: unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int,
        context: &str,
    ) -> Result<()> {
        let c_name = to_cstring(name, &format!("{kind} name"))?;
        let c_val = to_cstring(value, &format!("{kind} value"))?;
        // SAFETY: `self.handle` is valid and both CStrings are NUL-terminated.
        let rc = unsafe { setter(self.handle.as_ptr(), c_name.as_ptr(), c_val.as_ptr()) };
        check_err(rc, context)
    }

    pub fn set_option_string(&self, name: &str, value: &str) -> Result<()> {
        self.call_c_string_setter(
            "option",
            name,
            value,
            mpv_set_option_string,
            &format!("set_option_string({name}={value})"),
        )
    }

    pub fn initialize(&self) -> Result<()> {
        // SAFETY: `self.handle` is a valid uninitialized mpv handle.
        let rc = unsafe { mpv_initialize(self.handle.as_ptr()) };
        check_err(rc, "mpv_initialize")
    }

    pub fn init_sw_render(&mut self, frame_dirty: Arc<AtomicBool>) -> Result<()> {
        let mut params = [
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_API_TYPE,
                data: MPV_RENDER_API_TYPE_SW.as_ptr().cast_mut().cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let mut raw_ctx: *mut MpvRenderContext = ptr::null_mut();
        // SAFETY: `params` is terminated by `MPV_RENDER_PARAM_INVALID` and all pointers
        // remain valid for the duration of the call.
        let rc = unsafe {
            mpv_render_context_create(&raw mut raw_ctx, self.handle.as_ptr(), params.as_mut_ptr())
        };
        check_err(rc, "mpv_render_context_create(sw)")?;

        let Some(render_ctx) = NonNull::new(raw_ctx) else {
            return Err(CoreError::Player(
                "mpv_render_context_create succeeded but returned null".into(),
            ));
        };

        let mut cb_state = Box::new(UpdateCallbackState {
            frame_dirty,
            mpv: self.handle.as_ptr(),
        });
        let cb_ptr = (&raw mut *cb_state).cast::<c_void>();

        self.render_ctx = Some(render_ctx);
        self.update_cb_state = Some(cb_state);

        // SAFETY: `render_ctx` is valid, and `cb_ptr` points to heap-allocated
        // `self.update_cb_state` which is kept alive until after `mpv_render_context_free`.
        unsafe {
            mpv_render_context_set_update_callback(
                render_ctx.as_ptr(),
                Some(render_update_trampoline),
                cb_ptr,
            );
        }

        Ok(())
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<()> {
        self.call_c_string_setter(
            "property",
            name,
            value,
            mpv_set_property_string,
            &format!("set_property_string({name})"),
        )
    }

    pub fn set_property_f64(&self, name: &str, mut value: f64) -> Result<()> {
        let c_name = to_cstring(name, "property name")?;
        // SAFETY: `value` is a valid `f64` matching `MPV_FORMAT_DOUBLE`.
        let rc = unsafe {
            mpv_set_property(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&raw mut value).cast::<c_void>(),
            )
        };
        check_err(rc, &format!("set_property_f64({name})"))
    }

    pub fn set_property_flag(&self, name: &str, value: bool) -> Result<()> {
        let c_name = to_cstring(name, "property name")?;
        let mut flag: c_int = c_int::from(value);
        // SAFETY: `flag` is a valid `c_int` (0 or 1) matching `MPV_FORMAT_FLAG`.
        let rc = unsafe {
            mpv_set_property(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&raw mut flag).cast::<c_void>(),
            )
        };
        check_err(rc, &format!("set_property_flag({name})"))
    }

    pub fn get_property_flag(&self, name: &str) -> Result<bool> {
        let c_name = to_cstring(name, "property name")?;
        let mut flag: c_int = 0;
        // SAFETY: `flag` is a valid writable `c_int` matching `MPV_FORMAT_FLAG`.
        let rc = unsafe {
            mpv_get_property(
                self.handle.as_ptr(),
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&raw mut flag).cast::<c_void>(),
            )
        };
        check_err(rc, &format!("get_property_flag({name})"))?;
        Ok(flag != 0)
    }

    pub fn command(&self, args: &[&str]) -> Result<()> {
        let (_c_args, ptrs) = build_c_command_args(args)?;
        // SAFETY: `ptrs` is a NULL-terminated array of valid C strings alive for this call.
        let rc = unsafe { mpv_command(self.handle.as_ptr(), ptrs.as_ptr()) };
        check_err(rc, &format!("command({args:?})"))
    }

    pub fn command_async(&self, reply_userdata: u64, args: &[&str]) -> Result<()> {
        let (_c_args, ptrs) = build_c_command_args(args)?;
        // SAFETY: `ptrs` is a NULL-terminated array of valid C strings alive for this call
        // (libmpv copies the arguments before returning).
        let rc = unsafe { mpv_command_async(self.handle.as_ptr(), reply_userdata, ptrs.as_ptr()) };
        check_err(rc, &format!("command_async({args:?})"))
    }

    pub fn observe_property(
        &self,
        reply_userdata: u64,
        name: &str,
        format: PropertyFormat,
    ) -> Result<()> {
        let c_name = to_cstring(name, "property name")?;
        // SAFETY: `self.handle` is valid and `c_name` is NUL-terminated.
        let rc = unsafe {
            mpv_observe_property(
                self.handle.as_ptr(),
                reply_userdata,
                c_name.as_ptr(),
                format.as_raw(),
            )
        };
        check_err(rc, &format!("observe_property({name})"))
    }

    pub fn request_log_messages(&self, min_level: &str) -> Result<()> {
        let c_level = to_cstring(min_level, "log level")?;
        // SAFETY: `self.handle` is valid and `c_level` is NUL-terminated.
        let rc = unsafe { mpv_request_log_messages(self.handle.as_ptr(), c_level.as_ptr()) };
        check_err(rc, &format!("request_log_messages({min_level})"))
    }

    pub fn wait_event(&self, timeout_secs: f64) -> MpvEvent {
        // SAFETY: `self.handle` is valid and only the owning thread calls `mpv_wait_event`.
        let ev_ptr = unsafe { mpv_wait_event(self.handle.as_ptr(), timeout_secs) };
        if ev_ptr.is_null() {
            return MpvEvent::None;
        }
        // SAFETY: `ev_ptr` is non-null and valid until the next `mpv_wait_event` call;
        // we copy all referenced data into owned Rust values before returning.
        let ev = unsafe { &*ev_ptr };
        match ev.event_id {
            MPV_EVENT_NONE => MpvEvent::None,
            MPV_EVENT_SHUTDOWN => MpvEvent::Shutdown,
            MPV_EVENT_START_FILE => MpvEvent::StartFile,
            MPV_EVENT_FILE_LOADED => MpvEvent::FileLoaded,
            MPV_EVENT_SEEK => MpvEvent::Seek,
            MPV_EVENT_PLAYBACK_RESTART => MpvEvent::PlaybackRestart,
            MPV_EVENT_VIDEO_RECONFIG => MpvEvent::VideoReconfig,
            MPV_EVENT_END_FILE => {
                if ev.data.is_null() {
                    MpvEvent::EndFile {
                        reason: EndFileReason::Unknown(-1),
                        error: 0,
                        error_message: None,
                    }
                } else {
                    // SAFETY: For `MPV_EVENT_END_FILE`, `ev.data` points to `MpvEventEndFileRaw`.
                    let end = unsafe { &*(ev.data.cast::<MpvEventEndFileRaw>()) };
                    let error_message = if end.error < 0 {
                        Some(error_string(end.error))
                    } else {
                        None
                    };
                    MpvEvent::EndFile {
                        reason: EndFileReason::from_raw(end.reason),
                        error: end.error,
                        error_message,
                    }
                }
            }
            MPV_EVENT_PROPERTY_CHANGE => {
                if ev.data.is_null() {
                    return MpvEvent::None;
                }
                // SAFETY: For `MPV_EVENT_PROPERTY_CHANGE`, `ev.data` points to `MpvEventPropertyRaw`.
                let prop = unsafe { &*(ev.data.cast::<MpvEventPropertyRaw>()) };
                let name = if prop.name.is_null() {
                    String::new()
                } else {
                    // SAFETY: `prop.name` is a valid NUL-terminated string owned by mpv.
                    unsafe { CStr::from_ptr(prop.name) }
                        .to_string_lossy()
                        .into_owned()
                };
                let value = parse_property_value(prop.format, prop.data);
                MpvEvent::PropertyChange {
                    userdata: ev.reply_userdata,
                    name,
                    value,
                }
            }
            MPV_EVENT_LOG_MESSAGE => {
                if ev.data.is_null() {
                    return MpvEvent::None;
                }
                // SAFETY: For `MPV_EVENT_LOG_MESSAGE`, `ev.data` points to `MpvEventLogMessageRaw`.
                let msg = unsafe { &*(ev.data.cast::<MpvEventLogMessageRaw>()) };
                let prefix = cstr_to_string(msg.prefix);
                let level = cstr_to_string(msg.level);
                let text = cstr_to_string(msg.text);
                MpvEvent::LogMessage {
                    prefix,
                    level,
                    text,
                }
            }
            MPV_EVENT_COMMAND_REPLY => MpvEvent::CommandReply {
                userdata: ev.reply_userdata,
                error: ev.error,
            },
            other => MpvEvent::Other(other),
        }
    }

    pub fn render_update_has_frame(&self) -> bool {
        let Some(render_ctx) = self.render_ctx else {
            return false;
        };
        // SAFETY: `render_ctx` is valid and owned by this thread.
        let flags = unsafe { mpv_render_context_update(render_ctx.as_ptr()) };
        (flags & MPV_RENDER_UPDATE_FRAME) != 0
    }

    /// Consumes a pending frame without running software scaling or writing pixels.
    ///
    /// Per `mpv/render.h`, once `mpv_render_context_update()` reports
    /// `MPV_RENDER_UPDATE_FRAME`, the host must still invoke `mpv_render_context_render()`
    /// (with `MPV_RENDER_PARAM_SKIP_RENDERING = 1`) and `mpv_render_context_report_swap()`
    /// so `vo_libmpv`'s frame queue and update callbacks stay alive during background audio.
    pub fn skip_render_frame(&self) -> Result<()> {
        let Some(render_ctx) = self.render_ctx else {
            return Err(CoreError::Player("render context not initialized".into()));
        };

        let mut skip: c_int = 1;
        let mut block_for_target_time: c_int = 0;
        let mut params = [
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_SKIP_RENDERING,
                data: (&raw mut skip).cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&raw mut block_for_target_time).cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        // SAFETY: `render_ctx` is valid, `params` is terminated by `MPV_RENDER_PARAM_INVALID`,
        // and `MPV_RENDER_PARAM_SKIP_RENDERING = 1` ignores any target surface.
        let rc = unsafe { mpv_render_context_render(render_ctx.as_ptr(), params.as_mut_ptr()) };
        check_err(rc, "mpv_render_context_render(skip)")?;

        // SAFETY: `render_ctx` is valid; `render.h` requires matching swap reports
        // consistently even when skipping rendering.
        unsafe {
            mpv_render_context_report_swap(render_ctx.as_ptr());
        }

        Ok(())
    }

    pub fn render_sw_nv12_frame(
        &self,
        width: u32,
        height: u32,
        buffer: &mut [u8],
    ) -> Result<()> {
        if (width & 1) != 0 || (height & 1) != 0 {
            return Err(CoreError::Player(
                "NV12 render requires even width and height".into(),
            ));
        }
        let stride = width as usize;
        let required_len = stride
            .checked_mul(height as usize)
            .and_then(|y| y.checked_add(stride.checked_mul((height / 2) as usize)?))
            .ok_or_else(|| CoreError::Player("NV12 render buffer size overflow".into()))?;
        self.render_sw_raw(width, height, stride, required_len, c"nv12", buffer)
    }

    pub fn render_sw_frame(
        &self,
        width: u32,
        height: u32,
        format: &CStr,
        buffer: &mut [u8],
    ) -> Result<()> {
        let stride = (width as usize)
            .checked_mul(4)
            .ok_or_else(|| CoreError::Player("render stride overflow".into()))?;
        let required_len = stride
            .checked_mul(height as usize)
            .ok_or_else(|| CoreError::Player("render buffer size overflow".into()))?;
        self.render_sw_raw(width, height, stride, required_len, format, buffer)
    }

    fn render_sw_raw(
        &self,
        width: u32,
        height: u32,
        stride: usize,
        required_len: usize,
        format: &CStr,
        buffer: &mut [u8],
    ) -> Result<()> {
        let Some(render_ctx) = self.render_ctx else {
            return Err(CoreError::Player("render context not initialized".into()));
        };
        if buffer.len() < required_len {
            return Err(CoreError::Player(format!(
                "render buffer too small: got {}, need {required_len}",
                buffer.len()
            )));
        }

        let mut size: [c_int; 2] = [width as c_int, height as c_int];
        let mut sw_stride: usize = stride;
        let mut block_for_target_time: c_int = 0;

        let mut params = [
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_SW_FORMAT,
                data: format.as_ptr().cast_mut().cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_SW_STRIDE,
                data: (&raw mut sw_stride).cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_SW_POINTER,
                data: buffer.as_mut_ptr().cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,
                data: (&raw mut block_for_target_time).cast::<c_void>(),
            },
            MpvRenderParam {
                r#type: MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        // SAFETY: `render_ctx` is valid, `buffer` has at least `required_len` writable bytes,
        // and `params` is terminated by `MPV_RENDER_PARAM_INVALID`.
        let rc = unsafe { mpv_render_context_render(render_ctx.as_ptr(), params.as_mut_ptr()) };
        check_err(rc, "mpv_render_context_render")?;

        // SAFETY: `render_ctx` is valid; reporting swap consistently after each render helps timing.
        unsafe {
            mpv_render_context_report_swap(render_ctx.as_ptr());
        }

        Ok(())
    }
}

impl Drop for MpvContext {
    fn drop(&mut self) {
        // 1. Prevent any other thread from invoking `mpv_wakeup` during teardown.
        self.wake_handle.invalidate();

        // 2 & 3. Clear update callback and free render context BEFORE `mpv_terminate_destroy`.
        if let Some(render_ctx) = self.render_ctx.take() {
            // SAFETY: `render_ctx` is still live and owned exclusively by this thread.
            unsafe {
                mpv_render_context_set_update_callback(
                    render_ctx.as_ptr(),
                    None,
                    ptr::null_mut(),
                );
                mpv_render_context_free(render_ctx.as_ptr());
            }
        }

        // 4. Only now drop the callback state (no render callback can ever fire again).
        self.update_cb_state = None;

        // 5. Terminate and destroy the mpv core handle.
        // SAFETY: `self.handle` is valid and render context has already been freed.
        unsafe {
            mpv_terminate_destroy(self.handle.as_ptr());
        }
    }
}

fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    // SAFETY: Caller guarantees `ptr` is a valid NUL-terminated string from mpv.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

fn parse_property_value(format: mpv_format, data: *mut c_void) -> PropertyValue {
    if data.is_null() {
        return PropertyValue::None;
    }
    match format {
        MPV_FORMAT_FLAG => {
            // SAFETY: For `MPV_FORMAT_FLAG`, `data` points to a `c_int`.
            let flag = unsafe { *(data.cast::<c_int>()) };
            PropertyValue::Flag(flag != 0)
        }
        MPV_FORMAT_INT64 => {
            // SAFETY: For `MPV_FORMAT_INT64`, `data` points to an `i64`.
            let val = unsafe { *(data.cast::<i64>()) };
            PropertyValue::Int64(val)
        }
        MPV_FORMAT_DOUBLE => {
            // SAFETY: For `MPV_FORMAT_DOUBLE`, `data` points to an `f64`.
            let val = unsafe { *(data.cast::<f64>()) };
            PropertyValue::Double(val)
        }
        MPV_FORMAT_STRING | MPV_FORMAT_OSD_STRING => {
            // SAFETY: For `MPV_FORMAT_STRING`, `data` points to a `const char*`.
            let str_ptr = unsafe { *(data.cast::<*const c_char>()) };
            PropertyValue::String(cstr_to_string(str_ptr))
        }
        _ => PropertyValue::None,
    }
}
