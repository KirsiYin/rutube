use gpui::{App, KeyBinding, actions};

actions!(
    rutube,
    [
        TogglePlayPause,
        SeekBackwardShort,
        SeekForwardShort,
        SeekBackwardLong,
        SeekForwardLong,
        VolumeUp,
        VolumeDown,
        ToggleMute,
        ToggleFullscreen,
        ToggleMiniPlayer,
        TogglePip,
        FocusSearch,
        GoHome,
        OpenSettings,
        NavigateBack,
        EscapeOverlay,
        QuitApp,
    ]
);

pub const APP_KEY_CONTEXT: &str = "RuTubeApp";
/// Key context predicate that excludes any focused text `Input` so single-key
/// and navigation shortcuts never hijack typing in the search bar or settings.
pub const NON_INPUT_KEY_CONTEXT: &str = "RuTubeApp && !Input";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        // Single-key & arrow playback shortcuts: ONLY active when NOT typing in an Input
        KeyBinding::new("space", TogglePlayPause, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("k", TogglePlayPause, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("left", SeekBackwardShort, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("right", SeekForwardShort, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("j", SeekBackwardLong, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("l", SeekForwardLong, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("up", VolumeUp, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("down", VolumeDown, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("m", ToggleMute, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("f", ToggleFullscreen, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("i", ToggleMiniPlayer, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("p", TogglePip, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("/", FocusSearch, Some(NON_INPUT_KEY_CONTEXT)),
        KeyBinding::new("escape", EscapeOverlay, Some(NON_INPUT_KEY_CONTEXT)),
        // Modifier shortcuts: always available across the entire app
        KeyBinding::new("cmd-shift-p", TogglePip, Some(APP_KEY_CONTEXT)),
        KeyBinding::new("cmd-k", FocusSearch, Some(APP_KEY_CONTEXT)),
        KeyBinding::new("cmd-1", GoHome, Some(APP_KEY_CONTEXT)),
        KeyBinding::new("cmd-,", OpenSettings, Some(APP_KEY_CONTEXT)),
        KeyBinding::new("cmd-[", NavigateBack, Some(APP_KEY_CONTEXT)),
        KeyBinding::new("cmd-q", QuitApp, Some(APP_KEY_CONTEXT)),
    ]);
}
