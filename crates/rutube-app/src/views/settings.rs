use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AppContext, ClipboardItem, Context, Entity, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, img, px, rgb, rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::switch::Switch;
use gpui_component::theme::ActiveTheme;
use gpui_component::{Disableable, Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{AppSettings, CookieBrowser, SponsorCategory, StreamQuality};

use crate::qr::encode_qr_render_image;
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
    pub cookies_file_input: Entity<InputState>,
    cached_qr: Option<(String, Arc<RenderImage>)>,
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
            cookies_file_input: create_text_input(
                "Optional path to cookies.txt (e.g. ~/Downloads/youtube_cookies.txt)",
                initial.cookies_file_path,
                window,
                cx,
            ),
            cached_qr: None,
            state,
            _subscriptions: vec![state_sub],
        }
    }

    fn render_account_sync_section(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tv_card = self.render_tv_signin_subcard(settings, cx);
        section_card(
            "YouTube Account",
            "Sign in for personalized Home, Watch Later, likes, and subscriptions.",
            IconName::Users,
            cx,
        )
        .debug_selector(|| "settings-account-card".to_owned())
        .child(tv_card)
    }

    fn render_tv_signin_subcard(
        &self,
        settings: &AppSettings,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let app = self.state.read(cx);
        let tv_signed_in = app.is_tv_signed_in();
        let tv_busy = app.tv_login_in_progress;
        let challenge = app.tv_device_challenge.clone();
        let sync_busy = app.sync_in_progress;
        let sync_subs = settings.sync_subscriptions_with_youtube;
        let status_text = format_tv_oauth_status(
            tv_signed_in,
            challenge.is_some(),
            app.account_profile.as_ref(),
        );

        let (badge_label, badge_active, accent, tint) = if tv_signed_in {
            ("Connected", true, rgb(0x22_c5_5e), rgba(0x22_c5_5e_26))
        } else if tv_busy {
            ("Waiting...", true, rgb(0xfb_bf_24), rgba(0xf5_9e_0b_26))
        } else {
            ("Quick Sign-In", false, rgb(0x60_a5_fa), rgba(0x3b_82_f6_26))
        };

        let mut card = render_subcard_shell(
            "Sign in with YouTube",
            badge_label,
            badge_active,
            accent,
            tint,
            &status_text,
            cx,
        )
        .debug_selector(|| "settings-tv-card".to_owned());

        if let Some(ch) = challenge {
            card = card.child(self.render_tv_device_challenge_box(&ch, cx));
        } else {
            card = card.child(self.render_tv_signin_actions(tv_signed_in, tv_busy, sync_busy));
        }

        let sync_row = divided_row(
            bool_setting_row(
                "setting-sync-subs-2way",
                "Sync subscriptions",
                "Mirror subscribe and unsubscribe actions to YouTube.",
                sync_subs,
                self.state.clone(),
                |s, v| s.sync_subscriptions_with_youtube = v,
                cx,
            ),
            cx,
        );
        card.child(sync_row)
    }

    fn sync_qr_cache(&mut self, cx: &Context<Self>) {
        let next_url = self
            .state
            .read(cx)
            .tv_device_challenge
            .as_ref()
            .map(rutube_core::DeviceLoginChallenge::verification_url_with_code);
        match next_url {
            Some(url) => {
                let already_cached = self.cached_qr.as_ref().is_some_and(|(u, _)| u == &url);
                if !already_cached {
                    self.cached_qr = encode_qr_render_image(&url, 6).map(|image| (url, image));
                }
            }
            None => {
                self.cached_qr = None;
            }
        }
    }

    fn render_tv_challenge_buttons(
        &self,
        ch: &rutube_core::DeviceLoginChallenge,
    ) -> impl IntoElement + use<> {
        let code_for_copy = ch.user_code.clone();
        let url_for_open = ch.verification_url_with_code();
        let st_copy = self.state.clone();
        let st_cancel = self.state.clone();

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                Button::new("setting-tv-open-device")
                    .primary()
                    .small()
                    .icon(IconName::Tv)
                    .label("Open google.com/device")
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(code_for_copy.clone()));
                        open_system_target(&url_for_open);
                        st_copy.update(cx, |s, cx| {
                            s.show_toast(
                                "Opened google.com/device (code also copied).",
                                false,
                                cx,
                            );
                        });
                    }),
            )
            .child(
                Button::new("setting-tv-cancel")
                    .ghost()
                    .small()
                    .icon(IconName::X)
                    .label("Cancel")
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, AppState::cancel_tv_device_login);
                    }),
            )
    }

    fn render_tv_device_challenge_box(
        &self,
        ch: &rutube_core::DeviceLoginChallenge,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let qr_image = self.cached_qr.as_ref().map(|(_, image)| Arc::clone(image));

        let details = v_flex()
            .flex_1()
            .min_w(px(240.0))
            .gap_2p5()
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "settings-tv-user-code".to_owned())
                            .text_2xl()
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme.foreground)
                            .child(ch.user_code.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(0xfb_bf_24))
                            .whitespace_nowrap()
                            .child("Waiting for approval..."),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_xs()
                    .line_height(px(18.0))
                    .text_color(theme.muted_foreground)
                    .child(
                        "• Scan the QR code with your phone to approve instantly\n\
                         • Or click below to open google.com/device with the code prefilled\n\
                         • RuTube connects automatically once approved",
                    ),
            )
            .child(self.render_tv_challenge_buttons(ch));

        let mut row = h_flex()
            .debug_selector(|| "settings-tv-code-box".to_owned())
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_4()
            .p_3()
            .rounded_md()
            .bg(theme.background)
            .border_1()
            .border_color(theme.border);

        if let Some(qr_img) = qr_image {
            row = row.child(
                div()
                    .debug_selector(|| "settings-tv-qr".to_owned())
                    .flex_shrink_0()
                    .w(px(148.0))
                    .h(px(148.0))
                    .rounded_lg()
                    .overflow_hidden()
                    .bg(rgb(0xff_ff_ff))
                    .child(img(qr_img).w(px(148.0)).h(px(148.0))),
            );
        }

        row.child(details)
    }

    fn render_tv_signin_actions(
        &self,
        tv_signed_in: bool,
        tv_busy: bool,
        sync_busy: bool,
    ) -> impl IntoElement + use<> {
        let st_login = self.state.clone();
        let st_sync = self.state.clone();
        let st_logout = self.state.clone();

        if !tv_signed_in {
            let label = if tv_busy {
                "Generating code..."
            } else {
                "Sign in with YouTube"
            };
            return h_flex().w_full().flex_wrap().items_center().gap_2().child(
                Button::new("setting-tv-signin")
                    .primary()
                    .small()
                    .icon(IconName::Tv)
                    .label(label)
                    .disabled(tv_busy)
                    .on_click(move |_, _, cx| st_login.update(cx, AppState::start_tv_device_login)),
            );
        }

        let sync_btn = Button::new("setting-tv-sync-now")
            .secondary()
            .small()
            .icon(IconName::RefreshCw)
            .label(if sync_busy { "Syncing..." } else { "Sync Now" })
            .disabled(sync_busy)
            .on_click(move |_, _, cx| st_sync.update(cx, AppState::sync_youtube_account));
        let signout_btn = Button::new("setting-tv-signout")
            .ghost()
            .small()
            .label("Sign Out")
            .on_click(move |_, _, cx| st_logout.update(cx, AppState::disconnect_tv_login));

        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(sync_btn)
            .child(signout_btn)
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
                updated.cookies_file_path = Some(path_str.clone());
                s.apply_settings(updated, window, cx);
                s.apply_cookies_file(&path_str, cx);
            });
        });
    }

    fn render_optional_cookies_row(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let loaded = self.state.read(cx).cookies_file_loaded;

        v_flex()
            .debug_selector(|| "settings-advanced-cookies".to_owned())
            .w_full()
            .min_w_0()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.foreground)
                            .child("Optional cookies.txt (18+ / anti-bot playback)"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(if loaded {
                                Hsla::from(rgb(0x22_c5_5e))
                            } else {
                                theme.muted_foreground
                            })
                            .whitespace_nowrap()
                            .child(if loaded { "Loaded" } else { "Not set" }),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(
                        "Only needed if yt-dlp hits age-restricted, Members-only, or bot-check errors during playback.",
                    ),
            )
            .child(self.render_optional_cookies_controls(loaded, cx))
    }

    fn render_optional_cookies_controls(
        &self,
        loaded: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let path_input_apply = self.cookies_file_input.clone();
        let path_input_clear = self.cookies_file_input.clone();
        let st_apply = self.state.clone();
        let st_clear = self.state.clone();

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
            .child(
                div().flex_shrink_0().child(
                    Button::new("setting-cookies-apply")
                        .primary()
                        .small()
                        .label("Apply")
                        .on_click(move |_, window, cx| {
                            let val = path_input_apply.read(cx).value().trim().to_owned();
                            st_apply.update(cx, |s, cx| {
                                let mut updated = s.settings.clone();
                                updated.cookie_browser = if val.is_empty() {
                                    CookieBrowser::None
                                } else {
                                    CookieBrowser::CustomFile
                                };
                                updated.cookies_file_path = (!val.is_empty()).then_some(val.clone());
                                s.apply_settings(updated, window, cx);
                                s.apply_cookies_file(&val, cx);
                            });
                        }),
                ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("setting-cookies-clear")
                        .ghost()
                        .small()
                        .label("Clear")
                        .disabled(!loaded)
                        .on_click(move |_, window, cx| {
                            path_input_clear.update(cx, |inp, cx| inp.set_value("", window, cx));
                            st_clear.update(cx, AppState::clear_cookies_file);
                        }),
                ),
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

    fn render_yt_dlp_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state_save = self.state.clone();
        let state_reset = self.state.clone();
        let input_save = self.yt_dlp_input.clone();
        let input_reset = self.yt_dlp_input.clone();

        let cookies_row = self.render_optional_cookies_row(cx);
        section_card(
            "Advanced",
            "Optional custom yt-dlp binary and cookies.txt for age-restricted playback.",
            IconName::Settings,
            cx,
        )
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
        .child(divided_row(cookies_row, cx))
    }

    fn update_status_text(state: &crate::update::UpdateState) -> (String, bool) {
        use crate::update::{UpdateState, current_version};
        match state {
            UpdateState::Idle => (format!("RuTube {}", current_version()), false),
            UpdateState::Checking => ("Checking for updates...".to_owned(), false),
            UpdateState::UpToDate => (format!("RuTube {} is up to date.", current_version()), false),
            UpdateState::Available(r) => (
                format!(
                    "Version {} is available (you have {}).",
                    r.version,
                    current_version()
                ),
                false,
            ),
            UpdateState::Downloading {
                release,
                downloaded,
            } => {
                let total = release.asset.as_ref().map_or(0, |a| a.size);
                let mb = |b: u64| b as f64 / 1_048_576.0;
                let text = if total > 0 {
                    format!(
                        "Downloading {}... {:.1} / {:.1} MB",
                        release.version,
                        mb(*downloaded),
                        mb(total)
                    )
                } else {
                    format!(
                        "Downloading {}... {:.1} MB",
                        release.version,
                        mb(*downloaded)
                    )
                };
                (text, false)
            }
            UpdateState::Ready { release, .. } => (
                format!(
                    "Version {} is ready. Restart RuTube to finish updating.",
                    release.version
                ),
                false,
            ),
            UpdateState::Installing => ("Installing...".to_owned(), false),
            UpdateState::Manual { release, reason } => (
                format!(
                    "Version {} is available, but can't be installed automatically: {reason}.",
                    release.version
                ),
                false,
            ),
            UpdateState::Failed(err) => (format!("Update failed: {err}"), true),
        }
    }

    fn render_update_primary_action(
        &self,
        state: &crate::update::UpdateState,
    ) -> Option<gpui::AnyElement> {
        use crate::update::UpdateState;
        let st = self.state.clone();
        match state {
            UpdateState::Available(r) => Some(
                Button::new("setting-update-download")
                    .primary()
                    .small()
                    .icon(IconName::RotateCw)
                    .label(SharedString::from(format!("Update to {}", r.version)))
                    .on_click(move |_, _, cx| st.update(cx, AppState::download_update))
                    .into_any_element(),
            ),
            UpdateState::Ready { .. } => Some(
                Button::new("setting-update-restart")
                    .primary()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label("Restart to Update")
                    .on_click(move |_, _, cx| st.update(cx, AppState::install_update_and_restart))
                    .into_any_element(),
            ),
            UpdateState::Manual { release, .. } => {
                let url = release.page_url.clone();
                Some(
                    Button::new("setting-update-open-page")
                        .primary()
                        .small()
                        .label("Open Download Page")
                        .on_click(move |_, _, cx| cx.open_url(&url))
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }

    fn render_updates_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::update::UpdateState;

        let state = self.state.read(cx).update_state.clone();
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        let (status, is_error) = Self::update_status_text(&state);
        let busy = matches!(
            state,
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Installing
        );
        let primary = self.render_update_primary_action(&state);
        let st_check = self.state.clone();
        let check_btn = Button::new("setting-update-check")
            .secondary()
            .small()
            .icon(IconName::RefreshCw)
            .label("Check for Updates")
            .disabled(busy)
            .on_click(move |_, _, cx| st_check.update(cx, |s, cx| s.check_for_updates(true, cx)));

        let notes = match &state {
            UpdateState::Available(r) | UpdateState::Ready { release: r, .. }
                if !r.notes.trim().is_empty() =>
            {
                Some(r.notes.trim().chars().take(600).collect::<String>())
            }
            _ => None,
        };

        section_card(
            "Updates",
            "Download the latest RuTube release from GitHub and install it in place.",
            IconName::Info,
            cx,
        )
        .child(
            div()
                .w_full()
                .text_sm()
                .text_color(if is_error { danger } else { muted })
                .child(status),
        )
        .children(notes.map(|n| {
            div()
                .w_full()
                .text_xs()
                .text_color(muted)
                .whitespace_normal()
                .child(n)
        }))
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .children(primary)
                .child(check_btn),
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
        self.sync_qr_cache(cx);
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
                    .child(self.render_yt_dlp_section(cx))
                    .child(self.render_privacy_section(&settings, cx))
                    .child(self.render_updates_section(cx))
                    .child(Self::render_shortcuts_section(cx)),
            )
    }
}

fn format_tv_oauth_status(
    signed_in: bool,
    has_challenge: bool,
    profile: Option<&rutube_core::YouTubeAccountProfile>,
) -> String {
    if signed_in {
        if let Some(p) = profile {
            let handle = p
                .handle
                .as_deref()
                .map(|h| format!(" ({h})"))
                .unwrap_or_default();
            format!(
                "Signed in as {}{handle} — personalized Home, Watch Later, Likes, and Subscriptions enabled.",
                p.display_name
            )
        } else {
            "Signed in to YouTube — personalized Home, Watch Later, Likes, and Subscriptions enabled."
                .to_owned()
        }
    } else if has_challenge {
        "Approve the code below in your browser to link your YouTube account.".to_owned()
    } else {
        "Quick sign-in via google.com/device — no Google Cloud setup or browser permissions required."
            .to_owned()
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
