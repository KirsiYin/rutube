use std::path::{Path, PathBuf};

use gpui::{
    AppContext, Context, Entity, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, div, px, rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::switch::Switch;
use gpui_component::theme::ActiveTheme;
use gpui_component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{AppSettings, CookieBrowser, SponsorCategory, StreamQuality};

use crate::state::AppState;

const DEFAULT_SPEEDS: [f64; 5] = [0.75, 1.0, 1.25, 1.5, 2.0];

const KEYBOARD_SHORTCUTS: [(&str, &str); 14] = [
    ("Space / K", "Play / Pause"),
    ("J / L", "Seek backward / forward 10s"),
    ("← / →", "Seek backward / forward 5s"),
    ("↑ / ↓", "Volume up / down"),
    ("M", "Mute / Unmute"),
    ("F", "Toggle Fullscreen"),
    ("P / ⌘⇧P", "Toggle Floating PiP Window"),
    ("I", "Toggle In-App Mini-Player"),
    ("/ or ⌘K", "Focus Search Bar"),
    ("⌘1", "Go to Home"),
    ("⌘,", "Open Settings"),
    ("⌘[", "Navigate Back"),
    ("Esc", "Exit Fullscreen / Close PiP"),
    ("⌘Q", "Quit RuTube Completely"),
];

pub struct SettingsView {
    state: Entity<AppState>,
    pub yt_dlp_input: Entity<InputState>,
    pub import_input: Entity<InputState>,
    pub oauth_client_id_input: Entity<InputState>,
    pub oauth_client_secret_input: Entity<InputState>,
    pub cookie_profile_input: Entity<InputState>,
    pub cookies_file_input: Entity<InputState>,
    show_oauth_guide: bool,
    editing_oauth_credentials: bool,
    _subscriptions: Vec<Subscription>,
}

fn create_text_input(
    placeholder: &'static str,
    initial: Option<String>,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<InputState> {
    cx.new(|cx| {
        let input = InputState::new(window, cx).placeholder(placeholder);
        match initial.filter(|s| !s.is_empty()) {
            Some(val) => input.default_value(val),
            None => input,
        }
    })
}

impl SettingsView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = state.read(cx).settings.clone();
        let state_sub = cx.observe(&state, |_, _, cx| cx.notify());

        Self {
            yt_dlp_input: create_text_input("Auto-detect (default)", initial.yt_dlp_path, window, cx),
            import_input: create_text_input(
                "Paste CSV / OPML / JSON or enter a file path...",
                None,
                window,
                cx,
            ),
            oauth_client_id_input: create_text_input("Client ID", initial.oauth_client_id, window, cx),
            oauth_client_secret_input: create_text_input(
                "Client Secret",
                initial.oauth_client_secret,
                window,
                cx,
            ),
            cookie_profile_input: create_text_input(
                "Profile name (optional, e.g. Profile 1)",
                initial.cookie_profile,
                window,
                cx,
            ),
            cookies_file_input: create_text_input(
                "Path to cookies.txt (e.g. ~/Downloads/youtube_cookies.txt)",
                initial.cookies_file_path,
                window,
                cx,
            ),
            state,
            show_oauth_guide: false,
            editing_oauth_credentials: false,
            _subscriptions: vec![state_sub],
        }
    }

    fn render_account_sync_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let oauth_card = self.render_oauth_subcard(settings, cx);
        let cookies_card = self.render_cookies_subcard(settings, cx);
        section_card(
            "YouTube Account",
            "Sync subscriptions, playlists, and your personal feed.",
            IconName::Users,
            cx,
        )
        .debug_selector(|| "settings-account-card".to_owned())
        .child(oauth_card)
        .child(cookies_card)
    }

    fn render_oauth_subcard(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = self.state.read(cx);
        let oauth_signed_in = app.is_oauth_signed_in();
        let has_saved_creds = app.has_saved_oauth_credentials();
        let show_inputs = !has_saved_creds || self.editing_oauth_credentials;
        let status_text = format_oauth_status(
            oauth_signed_in,
            has_saved_creds,
            app.account_profile.as_ref(),
            app.youtube_playlists.len(),
        );
        let sync_subs = settings.sync_subscriptions_with_youtube;

        let mut card = render_subcard_shell(
            "Google Account",
            if oauth_signed_in { "Connected" } else { "Not signed in" },
            oauth_signed_in,
            rgb(0x22_c5_5e),
            rgba(0x22_c5_5e_26),
            &status_text,
            cx,
        );

        if self.show_oauth_guide {
            card = card.child(render_oauth_setup_guide(cx));
        }
        if show_inputs {
            card = card.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(Input::new(&self.oauth_client_id_input).cleanable(true))
                    .child(Input::new(&self.oauth_client_secret_input).cleanable(true)),
            );
        }

        let actions = self.render_oauth_action_row(show_inputs, has_saved_creds, cx);
        let sync_row = bool_setting_row(
            "setting-sync-subs-2way",
            "Sync subscriptions",
            "Keep subscribed channels synced with YouTube.",
            sync_subs,
            self.state.clone(),
            |s, v| s.sync_subscriptions_with_youtube = v,
            cx,
        );
        card.child(actions).child(sync_row)
    }

    fn render_oauth_signin_button(
        &self,
        show_inputs: bool,
        oauth_signed_in: bool,
        oauth_busy: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let st_login = self.state.clone();
        let id_in = self.oauth_client_id_input.clone();
        let sec_in = self.oauth_client_secret_input.clone();

        Button::new("setting-oauth-signin")
            .primary()
            .small()
            .icon(IconName::Users)
            .label(if oauth_busy {
                "Waiting for Browser..."
            } else if oauth_signed_in {
                "Reconnect Google"
            } else {
                "Sign in with Google"
            })
            .disabled(oauth_busy)
            .on_click(cx.listener(move |this, _, window, cx| {
                if show_inputs {
                    let cid = id_in.read(cx).value().trim().to_owned();
                    let secret = sec_in.read(cx).value().trim().to_owned();
                    st_login.update(cx, |s, cx| {
                        let mut updated = s.settings.clone();
                        updated.oauth_client_id = (!cid.is_empty()).then_some(cid);
                        updated.oauth_client_secret = (!secret.is_empty()).then_some(secret);
                        s.apply_settings(updated, window, cx);
                        s.start_oauth_login(cx);
                    });
                    this.editing_oauth_credentials = false;
                } else {
                    st_login.update(cx, AppState::start_oauth_login);
                }
                cx.notify();
            }))
    }

    fn render_oauth_action_row(
        &self,
        show_inputs: bool,
        has_saved_creds: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = self.state.read(cx);
        let oauth_signed_in = app.is_oauth_signed_in();
        let oauth_busy = app.oauth_in_progress;
        let sync_busy = app.sync_in_progress;
        let cookie_active = app.cookie_session_active;

        let st_sync = self.state.clone();
        let st_logout = self.state.clone();

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(self.render_oauth_signin_button(show_inputs, oauth_signed_in, oauth_busy, cx))
            .child(
                Button::new("setting-youtube-sync-now")
                    .secondary()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label(if sync_busy { "Syncing..." } else { "Sync Now" })
                    .disabled(sync_busy || (!oauth_signed_in && !cookie_active))
                    .on_click(move |_, _, cx| st_sync.update(cx, AppState::sync_youtube_account)),
            )
            .child(
                Button::new("setting-oauth-guide-toggle")
                    .ghost()
                    .small()
                    .icon(IconName::Info)
                    .label(if self.show_oauth_guide {
                        "Hide Setup Guide"
                    } else {
                        "Setup Guide"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_oauth_guide = !this.show_oauth_guide;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("setting-oauth-edit-creds")
                    .ghost()
                    .small()
                    .label(if show_inputs && has_saved_creds {
                        "Hide Credentials"
                    } else {
                        "Edit Credentials"
                    })
                    .disabled(!has_saved_creds)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.editing_oauth_credentials = !this.editing_oauth_credentials;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("setting-oauth-signout")
                    .ghost()
                    .small()
                    .label("Sign Out")
                    .disabled(!oauth_signed_in)
                    .on_click(move |_, _, cx| st_logout.update(cx, AppState::disconnect_oauth)),
            )
    }

    fn render_cookies_subcard(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = self.state.read(cx);
        let cookie_active = app.cookie_session_active;
        let cookie_busy = app.cookie_sync_in_progress;
        let selected_browser = settings.cookie_browser;
        let status_text = if cookie_active {
            format!(
                "Connected ({}) — personalized Home and Watch Later enabled.",
                selected_browser.label()
            )
        } else {
            "Use your browser session for Home recommendations, Watch Later, and age-restricted videos.".to_owned()
        };

        let mut card = render_subcard_shell(
            "Browser Session",
            if cookie_active { "Connected" } else { "Off" },
            cookie_active,
            rgb(0x60_a5_fa),
            rgba(0x3b_82_f6_26),
            &status_text,
            cx,
        )
        .child(self.render_cookie_browser_picker(selected_browser));

        if selected_browser.yt_dlp_arg().is_some() {
            card = card
                .child(render_full_width_input(&self.cookie_profile_input))
                .child(render_macos_privacy_hint(cx));
        } else if selected_browser == CookieBrowser::CustomFile {
            card = card.child(self.render_cookies_file_picker_row(cx));
        }

        card.child(self.render_cookie_action_row(selected_browser, cookie_active, cookie_busy))
    }

    fn prompt_for_file(
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_selected: impl FnOnce(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let prompt_rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = prompt_rx.await else {
                return;
            };
            let Some(selected) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |view, window, cx| {
                on_selected(view, selected, window, cx);
            });
        })
        .detach();
    }

    pub fn browse_cookies_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::prompt_for_file("Select cookies.txt", window, cx, |view, path, window, cx| {
            let path_str = path.to_string_lossy().into_owned();
            view.cookies_file_input
                .update(cx, |inp, cx| inp.set_value(path_str.clone(), window, cx));
            view.state.update(cx, |s, cx| {
                let mut updated = s.settings.clone();
                updated.cookie_browser = CookieBrowser::CustomFile;
                updated.cookies_file_path = Some(path_str);
                s.apply_settings(updated, window, cx);
                s.connect_browser_cookies(cx);
            });
        });
    }

    fn render_cookies_file_picker_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.cookies_file_input).cleanable(true)),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("setting-cookies-browse")
                        .secondary()
                        .small()
                        .icon(IconName::FolderOpen)
                        .label("Browse...")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.browse_cookies_file(window, cx);
                        })),
                ),
            )
    }

    fn render_cookie_browser_picker(&self, selected_browser: CookieBrowser) -> impl IntoElement {
        h_flex().w_full().flex_wrap().gap_1p5().children(
            CookieBrowser::ALL.iter().enumerate().map(|(idx, &browser)| {
                let st = self.state.clone();
                let btn = Button::new(SharedString::from(format!("cookie-browser-{idx}")))
                    .small()
                    .label(browser.label())
                    .on_click(move |_, window, cx| {
                        st.update(cx, |s, cx| {
                            let mut updated = s.settings.clone();
                            updated.cookie_browser = browser;
                            s.apply_settings(updated, window, cx);
                            if browser == CookieBrowser::None {
                                s.clear_cookie_session(cx);
                            }
                        });
                    });
                if selected_browser == browser {
                    btn.primary()
                } else {
                    btn.secondary()
                }
            }),
        )
    }

    fn render_cookie_action_row(
        &self,
        selected_browser: CookieBrowser,
        cookie_active: bool,
        cookie_busy: bool,
    ) -> impl IntoElement {
        let st_connect = self.state.clone();
        let st_clear = self.state.clone();
        let prof_in = self.cookie_profile_input.clone();
        let path_in = self.cookies_file_input.clone();

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                Button::new("setting-cookies-connect")
                    .primary()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label(if cookie_busy {
                        "Connecting..."
                    } else if cookie_active {
                        "Refresh"
                    } else {
                        "Connect"
                    })
                    .disabled(cookie_busy || selected_browser == CookieBrowser::None)
                    .on_click(move |_, window, cx| {
                        let prof = prof_in.read(cx).value().trim().to_owned();
                        let file_path = path_in.read(cx).value().trim().to_owned();
                        st_connect.update(cx, |s, cx| {
                            let mut updated = s.settings.clone();
                            updated.cookie_profile = (!prof.is_empty()).then_some(prof);
                            updated.cookies_file_path =
                                (!file_path.is_empty()).then_some(file_path);
                            s.apply_settings(updated, window, cx);
                            s.connect_browser_cookies(cx);
                        });
                    }),
            )
            .child(
                Button::new("setting-cookies-clear")
                    .ghost()
                    .small()
                    .label("Disconnect")
                    .disabled(!cookie_active && selected_browser == CookieBrowser::None)
                    .on_click(move |_, _, cx| st_clear.update(cx, AppState::clear_cookie_session)),
            )
    }

    fn render_window_pip_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        section_card(
            "Window & Background",
            "Picture-in-Picture and background audio behavior.",
            IconName::PictureInPicture2,
            cx,
        )
        .debug_selector(|| "settings-window-card".to_owned())
        .child(bool_setting_row(
            "setting-run-in-background",
            "Play in background",
            "Keep audio playing when closing the window. Click the Dock icon to reopen, or ⌘Q to quit.",
            settings.run_in_background,
            self.state.clone(),
            |s, v| s.run_in_background = v,
            cx,
        ))
        .child(divided_row(
            bool_setting_row(
                "setting-auto-pip-on-close",
                "Auto Picture-in-Picture",
                "Open a floating player when closing the window during playback.",
                settings.auto_pip_on_close,
                self.state.clone(),
                |s, v| s.auto_pip_on_close = v,
                cx,
            ),
            cx,
        ))
    }

    fn render_appearance_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        section_card("Appearance", "Choose light or dark theme.", IconName::Moon, cx).child(
            bool_setting_row(
                "setting-dark-mode",
                "Dark Mode",
                "Use dark surfaces for comfortable viewing.",
                settings.dark_theme,
                self.state.clone(),
                |s, v| s.dark_theme = v,
                cx,
            ),
        )
    }

    fn render_playback_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        section_card(
            "Playback",
            "Default quality, speed, and subtitles.",
            IconName::SlidersHorizontal,
            cx,
        )
        .child(self.render_default_quality_picker(settings.default_quality, cx))
        .child(self.render_default_speed_picker(settings.default_speed, cx))
        .child(divided_row(
            bool_setting_row(
                "setting-auto-play",
                "Auto-play Next Video",
                "Automatically start the top related video when playback finishes.",
                settings.auto_play_next,
                self.state.clone(),
                |s, v| s.auto_play_next = v,
                cx,
            ),
            cx,
        ))
        .child(divided_row(
            bool_setting_row(
                "setting-subtitles-default",
                "Enable Subtitles by Default",
                "Automatically activate preferred subtitles when available on a video.",
                settings.subtitles_enabled,
                self.state.clone(),
                |s, v| s.subtitles_enabled = v,
                cx,
            ),
            cx,
        ))
    }

    fn render_default_quality_picker(
        &self,
        current: StreamQuality,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let fg = cx.theme().foreground;
        v_flex()
            .w_full()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(fg)
                    .child("Default Stream Quality"),
            )
            .child(h_flex().w_full().flex_wrap().gap_1p5().children(
                StreamQuality::ALL.iter().enumerate().map(|(idx, &quality)| {
                    let st = self.state.clone();
                    let btn = Button::new(SharedString::from(format!("def-qual-{idx}")))
                        .small()
                        .label(quality_short_label(quality))
                        .on_click(move |_, window, cx| {
                            st.update(cx, |s, cx| {
                                let mut updated = s.settings.clone();
                                updated.default_quality = quality;
                                s.apply_settings(updated, window, cx);
                            });
                        });
                    if current == quality {
                        btn.primary()
                    } else {
                        btn.secondary()
                    }
                }),
            ))
    }

    fn render_default_speed_picker(&self, current: f64, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .w_full()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child("Default Playback Speed"),
            )
            .child(h_flex().w_full().flex_wrap().gap_1p5().children(
                DEFAULT_SPEEDS.iter().enumerate().map(|(idx, &speed)| {
                    let st = self.state.clone();
                    let btn = Button::new(SharedString::from(format!("def-speed-{idx}")))
                        .small()
                        .label(format_speed_label(speed))
                        .on_click(move |_, window, cx| {
                            st.update(cx, |s, cx| {
                                let mut updated = s.settings.clone();
                                updated.default_speed = speed;
                                s.apply_settings(updated, window, cx);
                                s.set_speed(speed, cx);
                            });
                        });
                    if (current - speed).abs() < 0.01 {
                        btn.primary()
                    } else {
                        btn.secondary()
                    }
                }),
            ))
    }

    fn render_sponsorblock_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        section_card(
            "SponsorBlock",
            "Block ads and skip sponsor segments automatically.",
            IconName::ShieldCheck,
            cx,
        )
        .debug_selector(|| "settings-sb-card".to_owned())
        .child(render_adfree_banner(cx))
        .child(bool_setting_row(
            "setting-sb-master",
            "Auto-Skip Segments",
            "Automatically skip selected sponsor, intro, and outro segments.",
            settings.sponsorblock_enabled,
            self.state.clone(),
            |s, v| s.sponsorblock_enabled = v,
            cx,
        ))
        .child(self.render_sponsor_categories(&settings.sponsorblock_categories, cx))
    }

    fn render_sponsor_categories(
        &self,
        enabled_cats: &[SponsorCategory],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .w_full()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted_foreground)
                    .child("SKIP CATEGORIES"),
            )
            .children(SponsorCategory::ALL.iter().enumerate().map(|(idx, &cat)| {
                let st = self.state.clone();
                let checked = enabled_cats.contains(&cat);
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .py_1()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .w(px(10.0))
                                    .h(px(10.0))
                                    .rounded_full()
                                    .bg(rgb(cat.color_hex())),
                            )
                            .child(div().text_sm().text_color(theme.foreground).child(cat.label())),
                    )
                    .child(
                        Switch::new(SharedString::from(format!("setting-sb-cat-{idx}")))
                            .checked(checked)
                            .on_click(move |is_on, window, cx| {
                                let enable_cat = *is_on;
                                st.update(cx, |s, cx| {
                                    let mut updated = s.settings.clone();
                                    if enable_cat {
                                        if !updated.sponsorblock_categories.contains(&cat) {
                                            updated.sponsorblock_categories.push(cat);
                                        }
                                    } else {
                                        updated.sponsorblock_categories.retain(|c| *c != cat);
                                    }
                                    s.apply_settings(updated, window, cx);
                                });
                            }),
                    )
            }))
    }

    fn render_subscriptions_import_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let sub_count = self.state.read(cx).subscriptions.len();
        let state = self.state.clone();
        let import_input = self.import_input.clone();

        section_card(
            "Import Subscriptions",
            "Import from YouTube Takeout CSV, OPML, or NewPipe JSON.",
            IconName::Upload,
            cx,
        )
        .child(
            div()
                .text_xs()
                .text_color(muted)
                .child(format!(
                    "{sub_count} subscribed channel{}.",
                    if sub_count == 1 { "" } else { "s" }
                )),
        )
        .child(
            v_flex()
                .w_full()
                .gap_2()
                .child(Input::new(&self.import_input).cleanable(true))
                .child(
                    h_flex()
                        .w_full()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("setting-import-browse")
                                .secondary()
                                .small()
                                .icon(IconName::FolderOpen)
                                .label("Choose File...")
                                .on_click(cx.listener(|_, _, window, cx| {
                                    Self::prompt_for_file(
                                        "Choose Subscriptions File",
                                        window,
                                        cx,
                                        |view, path, window, cx| {
                                            let path_str = path.to_string_lossy().into_owned();
                                            view.import_input.update(cx, |inp, cx| {
                                                inp.set_value(path_str.clone(), window, cx);
                                            });
                                            handle_subscription_import(
                                                &path_str,
                                                &view.state,
                                                &view.import_input,
                                                window,
                                                cx,
                                            );
                                        },
                                    );
                                })),
                        )
                        .child(
                            Button::new("setting-import-subs")
                                .primary()
                                .small()
                                .icon(IconName::Upload)
                                .label("Import Subscriptions")
                                .on_click(move |_, window, cx| {
                                    let raw = import_input.read(cx).value().to_string();
                                    handle_subscription_import(
                                        &raw,
                                        &state,
                                        &import_input,
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                ),
        )
    }

    fn render_yt_dlp_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state_save = self.state.clone();
        let state_reset = self.state.clone();
        let input_save = self.yt_dlp_input.clone();
        let input_reset = self.yt_dlp_input.clone();

        section_card("Advanced", "Optional custom yt-dlp path.", IconName::Settings, cx)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(220.0))
                        .child(Input::new(&self.yt_dlp_input).cleanable(true)),
                )
                .child(
                    div().flex_shrink_0().child(
                        Button::new("setting-ytdlp-browse")
                            .secondary()
                            .small()
                            .icon(IconName::FolderOpen)
                            .label("Browse...")
                            .on_click(cx.listener(|_, _, window, cx| {
                                Self::prompt_for_file(
                                    "Select yt-dlp Binary",
                                    window,
                                    cx,
                                    |view, path, window, cx| {
                                        let path_str = path.to_string_lossy().into_owned();
                                        view.yt_dlp_input.update(cx, |inp, cx| {
                                            inp.set_value(path_str.clone(), window, cx);
                                        });
                                        view.state.update(cx, |s, cx| {
                                            let mut updated = s.settings.clone();
                                            updated.yt_dlp_path = Some(path_str);
                                            s.apply_settings(updated, window, cx);
                                            s.show_toast("Saved yt-dlp path", false, cx);
                                        });
                                    },
                                );
                            })),
                    ),
                )
                .child(
                    div().flex_shrink_0().child(
                        Button::new("setting-ytdlp-save")
                            .primary()
                            .small()
                            .label("Save Path")
                            .on_click(move |_, window, cx| {
                                let val = input_save.read(cx).value().trim().to_owned();
                                let next_path = (!val.is_empty()).then_some(val);
                                state_save.update(cx, |s, cx| {
                                    let mut updated = s.settings.clone();
                                    updated.yt_dlp_path = next_path;
                                    s.apply_settings(updated, window, cx);
                                    s.show_toast("Saved yt-dlp path", false, cx);
                                });
                            }),
                    ),
                )
                .child(
                    div().flex_shrink_0().child(
                        Button::new("setting-ytdlp-reset")
                            .secondary()
                            .small()
                            .label("Reset to Auto")
                            .on_click(move |_, window, cx| {
                                input_reset.update(cx, |inp, cx| inp.set_value("", window, cx));
                                state_reset.update(cx, |s, cx| {
                                    let mut updated = s.settings.clone();
                                    updated.yt_dlp_path = None;
                                    s.apply_settings(updated, window, cx);
                                    s.show_toast("Reset yt-dlp path to auto-detect", false, cx);
                                });
                            }),
                    ),
                ),
        )
    }

    fn render_privacy_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let border = cx.theme().border;
        let history_count = self.state.read(cx).watch_history.len();
        let state_clear_hist = self.state.clone();
        let state_clear_cache = self.state.clone();

        section_card(
            "Storage & Privacy",
            "Manage watch history and thumbnail cache.",
            IconName::Clock,
            cx,
        )
        .child(bool_setting_row(
            "setting-save-history",
            "Save watch history",
            "Remember watched videos and resume positions.",
            settings.save_watch_history,
            self.state.clone(),
            |s, v| s.save_watch_history = v,
            cx,
        ))
        .child(
            h_flex()
                .w_full()
                .pt_2()
                .border_t_1()
                .border_color(border)
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("setting-clear-history")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(if history_count > 0 {
                            format!("Clear Watch History ({history_count})")
                        } else {
                            "Clear Watch History".to_owned()
                        })
                        .on_click(move |_, _, cx| state_clear_hist.update(cx, AppState::clear_history)),
                )
                .child(
                    Button::new("setting-clear-cache")
                        .secondary()
                        .small()
                        .icon(IconName::RefreshCw)
                        .label("Clear Thumbnail Cache")
                        .on_click(move |_, _, cx| {
                            state_clear_cache.update(cx, |s, cx| {
                                s.images.clear_cache();
                                s.show_toast("Thumbnail cache cleared", false, cx);
                            });
                        }),
                ),
        )
    }

    fn render_shortcuts_section(cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        section_card(
            "Keyboard Shortcuts",
            "Quick controls for playback and navigation.",
            IconName::Keyboard,
            cx,
        )
        .debug_selector(|| "settings-shortcuts-card".to_owned())
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1p5()
                .children(KEYBOARD_SHORTCUTS.chunks(2).map(|pair| {
                    h_flex().w_full().min_w_0().gap_3().children(pair.iter().map(|&(keys, desc)| {
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .rounded_lg()
                            .bg(theme.secondary)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(desc),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_2()
                                    .py(px(2.0))
                                    .rounded_md()
                                    .bg(theme.background)
                                    .border_1()
                                    .border_color(theme.border)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(keys),
                            )
                    }))
                })),
        )
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let settings = self.state.read(cx).settings.clone();

        div()
            .id("settings-scroll")
            .debug_selector(|| "settings-scroll".to_owned())
            .size_full()
            .overflow_y_scroll()
            .p_6()
            .child(
                v_flex()
                    .debug_selector(|| "settings-container".to_owned())
                    .w_full()
                    .max_w(px(860.0))
                    .min_w_0()
                    .mx_auto()
                    .gap_5()
                    .pb_12()
                    .child(
                        v_flex()
                            .w_full()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .w_full()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(theme.foreground)
                                    .child("Settings"),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Account, playback, and privacy preferences."),
                            ),
                    )
                    .child(self.render_account_sync_section(&settings, cx))
                    .child(self.render_window_pip_section(&settings, cx))
                    .child(self.render_appearance_section(&settings, cx))
                    .child(self.render_playback_section(&settings, cx))
                    .child(self.render_sponsorblock_section(&settings, cx))
                    .child(self.render_subscriptions_import_section(cx))
                    .child(self.render_yt_dlp_section(cx))
                    .child(self.render_privacy_section(&settings, cx))
                    .child(Self::render_shortcuts_section(cx)),
            )
    }
}

fn format_oauth_status(
    signed_in: bool,
    has_saved_creds: bool,
    profile: Option<&rutube_core::YouTubeAccountProfile>,
    playlists_count: usize,
) -> String {
    if signed_in {
        if let Some(p) = profile {
            let handle = p
                .handle
                .as_deref()
                .map(|h| format!(" ({h})"))
                .unwrap_or_default();
            format!(
                "Signed in as {}{handle} · {playlists_count} playlist{}",
                p.display_name,
                if playlists_count == 1 { "" } else { "s" }
            )
        } else {
            "Signed in with Google.".to_owned()
        }
    } else if has_saved_creds {
        "Credentials saved. Click Sign in with Google to connect.".to_owned()
    } else {
        "Sync subscriptions, playlists, and likes. Credentials are saved after sign-in.".to_owned()
    }
}

fn render_subcard_shell(
    title: &'static str,
    badge_label: &'static str,
    active: bool,
    accent_color: gpui::Rgba,
    tint_color: gpui::Rgba,
    description: &str,
    cx: &Context<SettingsView>,
) -> gpui::Div {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .p_3()
        .rounded_lg()
        .bg(theme.secondary.opacity(0.45))
        .border_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py(px(2.0))
                        .rounded_full()
                        .bg(if active { tint_color } else { rgba(0x88_88_88_22) })
                        .text_xs()
                        .text_color(if active {
                            Hsla::from(accent_color)
                        } else {
                            theme.muted_foreground
                        })
                        .whitespace_nowrap()
                        .child(badge_label),
                ),
        )
        .child(
            div()
                .w_full()
                .text_xs()
                .line_height(px(18.0))
                .text_color(theme.muted_foreground)
                .child(description.to_owned()),
        )
}

fn render_full_width_input(input: &Entity<InputState>) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(div().flex_1().min_w_0().child(Input::new(input).cleanable(true)))
}

fn render_oauth_setup_guide(cx: &Context<SettingsView>) -> impl IntoElement {
    let theme = cx.theme();
    v_flex()
        .debug_selector(|| "settings-oauth-guide".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_1p5()
        .p_3()
        .rounded_md()
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .w_full()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child("How to create Client ID & Secret"),
        )
        .child(
            div()
                .w_full()
                .text_xs()
                .line_height(px(18.0))
                .text_color(theme.muted_foreground)
                .child(
                    "1. Open Google Cloud Console and create a project.\n\
                     2. Enable \"YouTube Data API v3\" under APIs & Services → Library.\n\
                     3. In OAuth consent screen, choose External and add your email as a Test User.\n\
                     4. Under Credentials, create an OAuth client ID (type: Desktop app).\n\
                     5. Paste Client ID & Secret below and click Sign in with Google.",
                ),
        )
        .child(
            h_flex().w_full().pt_1().child(
                Button::new("setting-open-gcloud")
                    .secondary()
                    .xsmall()
                    .icon(IconName::Info)
                    .label("Open Google Cloud Console")
                    .on_click(|_, _, _| {
                        open_system_target("https://console.cloud.google.com/apis/credentials");
                    }),
            ),
        )
}

fn render_macos_privacy_hint(cx: &Context<SettingsView>) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap_2()
        .p_2p5()
        .rounded_md()
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .line_height(px(17.0))
                .text_color(theme.muted_foreground)
                .child(
                    "Requires Full Disk Access in macOS Settings (then reopen RuTube), or use a cookies.txt file instead.",
                ),
        )
        .child(
            div().flex_shrink_0().child(
                Button::new("setting-open-macos-privacy")
                    .secondary()
                    .xsmall()
                    .icon(IconName::ShieldCheck)
                    .label("Open Privacy Settings")
                    .on_click(|_, _, _| {
                        open_system_target(
                            "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
                        );
                    }),
            ),
        )
}

fn render_adfree_banner(cx: &Context<SettingsView>) -> impl IntoElement {
    let theme = cx.theme();
    h_flex()
        .debug_selector(|| "settings-adfree-banner".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .items_start()
        .gap_3()
        .p_3()
        .rounded_lg()
        .bg(rgba(0x22_c5_5e_18))
        .border_1()
        .border_color(rgba(0x22_c5_5e_44))
        .child(
            div()
                .flex_shrink_0()
                .pt(px(2.0))
                .text_color(rgb(0x22_c5_5e))
                .child(IconName::Info),
        )
        .child(
            v_flex()
                .debug_selector(|| "settings-adfree-text".to_owned())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("Ad-Free Playback Active"),
                )
                .child(
                    div()
                        .debug_selector(|| "settings-adfree-desc".to_owned())
                        .w_full()
                        .text_xs()
                        .line_height(px(18.0))
                        .text_color(theme.muted_foreground)
                        .child(
                            "All YouTube pre-roll, mid-roll, and overlay ads are blocked automatically while keeping full HD and 4K quality.",
                        ),
                ),
        )
}

fn section_card(
    title: &'static str,
    subtitle: &'static str,
    icon: IconName,
    cx: &Context<SettingsView>,
) -> gpui::Div {
    let theme = cx.theme();
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .gap_3()
        .p_5()
        .rounded_xl()
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_0p5()
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(div().flex_shrink_0().child(icon))
                        .child(div().flex_1().min_w_0().child(title)),
                )
                .child(
                    div()
                        .w_full()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(subtitle),
                ),
        )
}

fn divided_row(child: impl IntoElement, cx: &Context<SettingsView>) -> impl IntoElement {
    div()
        .w_full()
        .pt_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(child)
}

fn bool_setting_row(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    checked: bool,
    state: Entity<AppState>,
    mutate: fn(&mut AppSettings, bool),
    cx: &Context<SettingsView>,
) -> impl IntoElement {
    let theme = cx.theme();
    setting_row(
        label,
        description,
        theme.foreground,
        theme.muted_foreground,
        Switch::new(id)
            .checked(checked)
            .on_click(move |next, window, cx| {
                let value = *next;
                state.update(cx, |s, cx| {
                    let mut updated = s.settings.clone();
                    mutate(&mut updated, value);
                    s.apply_settings(updated, window, cx);
                });
            }),
    )
}

fn setting_row(
    label: &'static str,
    description: &'static str,
    fg: Hsla,
    muted: Hsla,
    control: impl IntoElement,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(label),
                )
                .child(div().w_full().text_xs().text_color(muted).child(description)),
        )
        .child(div().flex_shrink_0().child(control))
}

fn handle_subscription_import(
    raw: &str,
    state: &Entity<AppState>,
    import_input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        state.update(cx, |s, cx| {
            s.show_toast(
                "Paste subscription data or enter a local file path first.",
                true,
                cx,
            );
        });
        return;
    }

    let expanded = expand_tilde(trimmed);
    let looks_like_path = trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || (!trimmed.contains('\n') && Path::new(&expanded).is_file());

    if looks_like_path {
        match std::fs::read_to_string(&expanded) {
            Ok(contents) => {
                state.update(cx, |s, cx| s.import_subscriptions_text(&contents, cx));
                import_input.update(cx, |inp, cx| inp.set_value("", window, cx));
            }
            Err(err) => {
                state.update(cx, |s, cx| {
                    s.show_toast(format!("Failed to read file {expanded}: {err}"), true, cx);
                });
            }
        }
    } else {
        state.update(cx, |s, cx| s.import_subscriptions_text(trimmed, cx));
        import_input.update(cx, |inp, cx| inp.set_value("", window, cx));
    }
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    path.to_owned()
}

fn quality_short_label(quality: StreamQuality) -> &'static str {
    match quality {
        StreamQuality::Auto => "Auto",
        StreamQuality::P2160 => "2160p",
        StreamQuality::P1440 => "1440p",
        StreamQuality::P1080 => "1080p",
        StreamQuality::P720 => "720p",
        StreamQuality::P480 => "480p",
        StreamQuality::P360 => "360p",
        StreamQuality::AudioOnly => "AudioOnly",
    }
}

fn format_speed_label(speed: f64) -> String {
    let s = format!("{speed:.2}");
    let trimmed = s.trim_end_matches('0');
    if trimmed.ends_with('.') {
        format!("{trimmed}0x")
    } else {
        format!("{trimmed}x")
    }
}

fn open_system_target(target: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(target)
            .spawn();
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", target])
            .spawn();
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}
