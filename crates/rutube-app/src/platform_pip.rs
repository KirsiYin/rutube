//! Platform-specific always-on-top configuration for the floating Picture-in-Picture window.
//!
//! On macOS, GPUI's `WindowKind::Floating` creates an `NSPanel` subclass whose `AppKit`
//! default `hidesOnDeactivate` is `true` — causing macOS to hide the `PiP` window as soon as
//! the user switches to another application. Explicitly disabling `hidesOnDeactivate` and
//! enabling `CanJoinAllSpaces | FullScreenAuxiliary` keeps `PiP` floating above all other
//! applications (including fullscreen apps and across Desktop Spaces).

#[cfg(target_os = "macos")]
#[expect(unsafe_code)]
pub fn configure_pip_window(window: &gpui::Window) {
    use objc2_app_kit::{NSFloatingWindowLevel, NSView, NSWindowCollectionBehavior};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    // SAFETY: `gpui::Window::window_handle` guarantees `appkit.ns_view` points to the live
    // `NSView` owned by this window, and `configure_pip_window` is called on the AppKit main thread.
    let ns_view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
    let Some(ns_window) = ns_view.window() else {
        return;
    };

    ns_window.setHidesOnDeactivate(false);
    ns_window.setLevel(NSFloatingWindowLevel);
    ns_window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
}

#[cfg(not(target_os = "macos"))]
pub fn configure_pip_window(_window: &gpui::Window) {}
