use std::collections::HashMap;

use gpui::{
    AnyElement, Context, Div, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, px, rgb,
    rgba,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::theme::ActiveTheme;
use gpui_component::{Disableable, Icon, Sizable, h_flex, v_flex};
use gpui_kit_assets::IconName;
use rutube_core::{
    ChannelDetails, ChannelId, ChannelSummary, HomeFeedChip, SearchFilter, SearchResultPage,
    Subscription, VideoSummary, WatchHistoryEntry, format_duration, format_timecode,
};

use super::common::{
    ViewFluentExt, build_title_tooltip, render_channel_link, render_watch_later_button,
};
use super::video_card::{
    compute_responsive_grid, render_resume_progress_bar, render_rounded_image_box,
    render_skeleton_card, render_thumbnail_box, render_video_card,
};
use crate::state::{AppState, Route};

pub fn render_home<V: 'static>(
    state: &Entity<AppState>,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let videos = app.home_videos.clone();
    let loading = app.home_loading;
    let loading_more = app.home_loading_more;
    let has_more = app.home_continuation.is_some();
    let chips = app.home_chips.clone();
    let active_chip = app.active_home_chip.clone();
    let error = app.home_error.clone();
    let recent_searches = app.recent_searches.clone();
    let resume_map = build_resume_map(&app.watch_history);
    let personalized = app.is_personalized_home_active();

    let mut page = render_home_scroll_container(state, scroll_handle).child(render_home_header(
        state,
        loading,
        personalized,
        cx,
    ));
    if !chips.is_empty() {
        page = page.child(render_home_chips_bar(
            state,
            &chips,
            active_chip.as_deref(),
            cx,
        ));
    }
    if !recent_searches.is_empty() {
        page = page.child(render_recent_search_chips(
            state,
            &recent_searches,
            "home-recent",
            cx,
        ));
    }
    if let Some(err_msg) = error {
        let state_for_retry = state.clone();
        page = page.child(render_error_banner(
            "home-error-retry",
            "Couldn't load the home feed",
            &err_msg,
            "Retry",
            move |cx| state_for_retry.update(cx, AppState::load_home),
            cx,
        ));
    }

    let feed_params = FeedRenderParams {
        videos: &videos,
        loading,
        id_prefix: "home",
        resume_map: &resume_map,
    };
    page = page.child(render_feed_content(
        state,
        &feed_params,
        window,
        |cx| render_home_empty_state(state, cx),
        cx,
    ));

    if (has_more || loading_more) && !videos.is_empty() {
        page = page.child(render_home_load_more_footer(state, loading_more));
    }
    page
}

fn render_home_scroll_container(
    state: &Entity<AppState>,
    scroll_handle: &ScrollHandle,
) -> Stateful<Div> {
    let scroll_for_wheel = scroll_handle.clone();
    let state_for_wheel = state.clone();
    render_page_container("home-scroll")
        .track_scroll(scroll_handle)
        .on_scroll(move |_, _, cx| {
            let max_y = f32::from(scroll_for_wheel.max_offset().y);
            let offset_y = f32::from(scroll_for_wheel.offset().y);
            if max_y > 0.0 && (max_y + offset_y) <= 480.0 {
                state_for_wheel.update(cx, AppState::load_more_home);
            }
        })
}

fn render_home_header<V: 'static>(
    state: &Entity<AppState>,
    loading: bool,
    personalized: bool,
    cx: &Context<V>,
) -> impl IntoElement {
    let state_for_refresh = state.clone();
    let refresh_btn = Button::new("home-refresh")
        .secondary()
        .icon(IconName::RefreshCw)
        .label(if loading { "Refreshing..." } else { "Refresh" })
        .disabled(loading)
        .on_click(move |_, _, cx| {
            state_for_refresh.update(cx, AppState::load_home);
        });
    let subtitle = if personalized {
        "Personalized Home · Ad-free · SponsorBlock"
    } else {
        "Ad-free · SponsorBlock"
    };
    render_action_header(
        "Home",
        subtitle,
        Some("home-header"),
        div().flex_shrink_0().child(refresh_btn),
        cx,
    )
}

fn render_home_empty_state<V: 'static>(state: &Entity<AppState>, cx: &Context<V>) -> AnyElement {
    let state_for_empty = state.clone();
    render_empty_state(
        IconName::Play,
        "No videos loaded yet",
        "Try refreshing the feed or search for any YouTube video above.",
        Some(
            Button::new("home-empty-reload")
                .primary()
                .label("Reload Feed")
                .on_click(move |_, _, cx| {
                    state_for_empty.update(cx, AppState::load_home);
                }),
        ),
        cx,
    )
    .into_any_element()
}

fn render_home_load_more_footer(
    state: &Entity<AppState>,
    loading_more: bool,
) -> impl IntoElement {
    let state_for_more = state.clone();
    h_flex().w_full().justify_center().py_3().child(
        Button::new("home-load-more")
            .secondary()
            .label(if loading_more {
                "Loading more videos..."
            } else {
                "Load More Videos"
            })
            .disabled(loading_more)
            .on_click(move |_, _, cx| {
                state_for_more.update(cx, AppState::load_more_home);
            }),
    )
}

pub fn render_search<V: 'static>(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let query = app.search_query.clone();
    let filter = app.search_filter;
    let search_page = app.search_page.clone();
    let loading = app.search_loading;
    let loading_more = app.search_loading_more;
    let error = app.search_error.clone();
    let recent_searches = app.recent_searches.clone();
    let resume_map = build_resume_map(&app.watch_history);

    let heading = if query.is_empty() {
        "Search YouTube".to_owned()
    } else {
        format!("Results for \"{query}\"")
    };
    let item_count = search_page.as_ref().map_or(0, |p| p.items.len());
    let channel_count = search_page.as_ref().map_or(0, |p| p.channels.len());
    let subtitle = format_search_subtitle(&query, loading, item_count, channel_count);

    let mut page = render_page_container("search-scroll")
        .child(render_page_header_title(heading, subtitle, true, cx));

    if !query.is_empty() {
        page = page.child(render_search_filter_bar(state, filter));
    }

    if !recent_searches.is_empty() {
        page = page.child(render_recent_search_chips(
            state,
            &recent_searches,
            "search-recent",
            cx,
        ));
    }

    let has_error = error.is_some();
    if let Some(err_msg) = error {
        let state_for_retry = state.clone();
        page = page.child(render_error_banner(
            "search-error-retry",
            "Search failed",
            &err_msg,
            "Retry",
            move |cx| {
                state_for_retry.update(cx, AppState::retry_search);
            },
            cx,
        ));
    }

    if !loading && has_error && search_page.is_none() {
        return page;
    }

    let params = SearchBodyParams {
        query: &query,
        search_page: search_page.as_ref(),
        loading,
        loading_more,
        resume_map: &resume_map,
    };
    page.child(render_search_results_body(state, &params, window, cx))
}

fn render_search_filter_bar(
    state: &Entity<AppState>,
    active_filter: SearchFilter,
) -> impl IntoElement {
    h_flex()
        .debug_selector(|| "search-filter-chips".to_owned())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(SearchFilter::ALL.iter().enumerate().map(|(idx, &filter)| {
            let st = state.clone();
            let btn = Button::new(SharedString::from(format!("search-filter-{idx}")))
                .xsmall()
                .label(filter.label())
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| s.set_search_filter(filter, cx));
                });
            if filter == active_filter {
                btn.primary()
            } else {
                btn.secondary()
            }
        }))
}

struct SearchBodyParams<'a> {
    query: &'a str,
    search_page: Option<&'a SearchResultPage>,
    loading: bool,
    loading_more: bool,
    resume_map: &'a HashMap<String, f32>,
}

fn format_search_subtitle(
    query: &str,
    loading: bool,
    item_count: usize,
    channel_count: usize,
) -> String {
    if loading {
        return "Searching YouTube...".to_owned();
    }
    let mut parts = Vec::new();
    if channel_count == 1 {
        parts.push("1 channel".to_owned());
    } else if channel_count > 1 {
        parts.push(format!("{channel_count} channels"));
    }
    if item_count == 1 {
        parts.push("1 video".to_owned());
    } else if item_count > 1 {
        parts.push(format!("{item_count} videos"));
    }
    if !parts.is_empty() {
        format!("{} found", parts.join(" · "))
    } else if query.is_empty() {
        "Enter a query or paste a YouTube video URL in the search bar above".to_owned()
    } else {
        "No matching videos".to_owned()
    }
}

fn render_search_results_body<V: 'static>(
    state: &Entity<AppState>,
    params: &SearchBodyParams<'_>,
    window: &Window,
    cx: &mut Context<V>,
) -> AnyElement {
    if params.loading {
        return render_skeleton_grid(state, 12, window, cx).into_any_element();
    }

    let Some(results) = params
        .search_page
        .filter(|p| !p.items.is_empty() || !p.channels.is_empty())
    else {
        return render_empty_state(
            IconName::Search,
            if params.query.is_empty() {
                "Start searching"
            } else {
                "No results found"
            },
            if params.query.is_empty() {
                "Type a topic, channel name, or paste a direct YouTube link in the top search bar."
            } else {
                "Try different keywords, switch search filters, or check your spelling."
            },
            None,
            cx,
        )
        .into_any_element();
    };

    let mut section = v_flex().w_full().min_w_0().gap_5();

    if !results.channels.is_empty() {
        section = section.child(render_search_channel_cards(state, &results.channels, cx));
    }

    if !results.items.is_empty() {
        section = section.child(render_video_grid(
            state,
            &results.items,
            "search",
            params.resume_map,
            window,
            cx,
        ));
    }

    if results.continuation.is_some() {
        let state_for_more = state.clone();
        section = section.child(
            h_flex().w_full().justify_center().py_3().child(
                Button::new("search-load-more")
                    .secondary()
                    .label(if params.loading_more {
                        "Loading more..."
                    } else {
                        "Load More"
                    })
                    .disabled(params.loading_more)
                    .on_click(move |_, _, cx| {
                        state_for_more.update(cx, AppState::load_more_search);
                    }),
            ),
        );
    }

    section.into_any_element()
}

fn render_search_channel_cards<V: 'static>(
    state: &Entity<AppState>,
    channels: &[ChannelSummary],
    cx: &mut Context<V>,
) -> impl IntoElement {
    v_flex()
        .debug_selector(|| "search-channel-cards".to_owned())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_3()
        .children(channels.iter().enumerate().map(|(idx, channel)| {
            render_search_channel_card(state, channel, idx, cx)
        }))
}

fn render_search_channel_card<V: 'static>(
    state: &Entity<AppState>,
    channel: &ChannelSummary,
    idx: usize,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let is_subscribed = state
        .read(cx)
        .subscribed_ids
        .contains(channel.id.as_str());
    let avatar = render_search_channel_avatar(state, channel, cx);
    let theme = cx.theme();
    let card_bg = theme.sidebar;
    let card_border = theme.border;
    let hover_bg = theme.secondary;

    let state_for_open = state.clone();
    let open_id = channel.id.clone();

    h_flex()
        .debug_selector(move || format!("search-channel-card-{idx}"))
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .p_3()
        .gap_4()
        .items_center()
        .justify_between()
        .rounded_xl()
        .bg(card_bg)
        .border_1()
        .border_color(card_border)
        .hover(move |s| s.bg(hover_bg))
        .child(
            h_flex()
                .id(SharedString::from(format!("search-channel-open-{idx}")))
                .flex_1()
                .min_w_0()
                .gap_3p5()
                .items_center()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    let cid = open_id.clone();
                    state_for_open.update(cx, |s, cx| s.open_channel(cid, cx));
                })
                .child(avatar)
                .child(render_search_channel_info(channel, cx)),
        )
        .child(
            div()
                .flex_shrink_0()
                .child(render_search_channel_subscribe_btn(
                    state,
                    channel,
                    idx,
                    is_subscribed,
                )),
        )
}

fn render_search_channel_info<V: 'static>(
    channel: &ChannelSummary,
    cx: &Context<V>,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    let mut meta_parts = Vec::new();
    if let Some(handle) = &channel.handle {
        meta_parts.push(handle.clone());
    }
    if let Some(subs) = &channel.subscriber_count_text {
        meta_parts.push(subs.clone());
    }
    let meta_line = meta_parts.join(" · ");

    v_flex()
        .flex_1()
        .min_w_0()
        .gap_0p5()
        .child(
            div()
                .w_full()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .truncate()
                .child(channel.name.clone()),
        )
        .when(!meta_line.is_empty(), |el| {
            el.child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(meta_line),
            )
        })
        .when_some(channel.description.clone(), |el, desc| {
            el.child(
                div()
                    .w_full()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(desc),
            )
        })
}

fn render_search_channel_subscribe_btn(
    state: &Entity<AppState>,
    channel: &ChannelSummary,
    idx: usize,
    is_subscribed: bool,
) -> Button {
    let state_for_sub = state.clone();
    let sub_id = channel.id.clone();
    let sub_name = channel.name.clone();
    let sub_avatar = channel.avatar_url.clone();

    let btn = Button::new(SharedString::from(format!("search-channel-sub-{idx}")))
        .small()
        .label(if is_subscribed {
            "Subscribed"
        } else {
            "Subscribe"
        })
        .on_click(move |_, _, cx| {
            let cid = sub_id.clone();
            let name = sub_name.clone();
            let av = sub_avatar.clone();
            state_for_sub.update(cx, |s, cx| s.toggle_subscribe(cid, name, av, cx));
        });
    if is_subscribed {
        btn.secondary()
    } else {
        btn.primary()
    }
}

fn render_search_channel_avatar<V: 'static>(
    state: &Entity<AppState>,
    channel: &ChannelSummary,
    cx: &mut Context<V>,
) -> AnyElement {
    let bg_color = cx.theme().secondary;
    let text_color = cx.theme().foreground;
    if let Some(url) = channel.avatar_url.as_deref()
        && !url.is_empty()
    {
        return render_rounded_image_box(state, url, px(52.0), px(52.0), px(26.0), cx)
            .into_any_element();
    }
    div()
        .w(px(52.0))
        .h(px(52.0))
        .flex_shrink_0()
        .rounded_full()
        .bg(bg_color)
        .flex()
        .items_center()
        .justify_center()
        .text_base()
        .font_weight(FontWeight::BOLD)
        .text_color(text_color)
        .child(channel_initial(&channel.name))
        .into_any_element()
}

pub fn render_subscriptions<V: 'static>(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let subs = app.subscriptions.clone();
    let feed = app.subscriptions_feed.clone();
    let loading = app.subscriptions_loading;
    let error = app.subscriptions_error.clone();
    let resume_map = build_resume_map(&app.watch_history);
    // Reserve cache capacity for BOTH channel avatars in pills AND feed video thumbnails
    // before rendering so large subscription lists never enter an eviction/reload flicker loop.
    app.images
        .ensure_min_capacity(subs.len() + feed.len() + 24);

    let count_text = format_count_label(
        subs.len(),
        "No channels subscribed yet",
        "1 subscribed channel",
        "subscribed channels",
    );

    let mut page = render_page_container("subscriptions-scroll").child(render_action_header(
        "Subscriptions",
        count_text,
        None,
        render_subscriptions_header_actions(state, loading, subs.is_empty()),
        cx,
    ));

    if !subs.is_empty() {
        page = page.child(render_channel_pills(state, &subs, cx));
    }

    if let Some(err_msg) = error {
        let state_for_retry = state.clone();
        page = page.child(render_error_banner(
            "subs-error-retry",
            "Couldn't refresh subscriptions feed",
            &err_msg,
            "Retry",
            move |cx| state_for_retry.update(cx, AppState::refresh_subscriptions_feed),
            cx,
        ));
    }

    if subs.is_empty() {
        return page.child(render_empty_state(
            IconName::Users,
            "No subscriptions yet",
            "Subscribe to channels from any video or channel page, or import your YouTube subscriptions in Settings.",
            Some(render_route_button(
                "subs-empty-import",
                "Import Subscriptions",
                Route::Settings,
                state,
            )),
            cx,
        ));
    }

    let feed_params = FeedRenderParams {
        videos: &feed,
        loading,
        id_prefix: "subs",
        resume_map: &resume_map,
    };
    page.child(render_feed_content(
        state,
        &feed_params,
        window,
        |cx| {
            let state_for_empty = state.clone();
            render_empty_state(
                IconName::Users,
                "No recent uploads loaded",
                "Refresh the feed to fetch the latest videos from your subscribed channels.",
                Some(
                    Button::new("subs-empty-refresh")
                        .primary()
                        .label("Refresh Feed")
                        .on_click(move |_, _, cx| {
                            state_for_empty.update(cx, AppState::refresh_subscriptions_feed);
                        }),
                ),
                cx,
            )
            .into_any_element()
        },
        cx,
    ))
}

fn render_subscriptions_header_actions(
    state: &Entity<AppState>,
    loading: bool,
    subs_empty: bool,
) -> impl IntoElement {
    let state_for_refresh = state.clone();
    let state_for_import = state.clone();

    h_flex()
        .flex_shrink_0()
        .gap_2()
        .items_center()
        .child(
            Button::new("subs-refresh")
                .secondary()
                .icon(IconName::RefreshCw)
                .label(if loading {
                    "Refreshing..."
                } else {
                    "Refresh Feed"
                })
                .disabled(loading || subs_empty)
                .on_click(move |_, _, cx| {
                    state_for_refresh.update(cx, AppState::refresh_subscriptions_feed);
                }),
        )
        .child(
            Button::new("subs-import")
                .primary()
                .icon(IconName::Plus)
                .label("Import Subscriptions")
                .on_click(move |_, _, cx| {
                    state_for_import.update(cx, |s, cx| s.navigate(Route::Settings, cx));
                }),
        )
}

pub fn render_channel<V: 'static>(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let details = app.channel_details.clone();
    let loading = app.channel_loading;
    let error = app.channel_error.clone();
    let active_channel_id = match &app.route {
        Route::Channel(cid) => Some(cid.clone()),
        _ => None,
    };
    let subscribed_ids = app.subscribed_ids.clone();
    let resume_map = build_resume_map(&app.watch_history);

    let page = render_page_container("channel-scroll");

    if loading && details.is_none() {
        return page
            .child(render_channel_skeleton(cx))
            .child(render_skeleton_grid(state, 8, window, cx));
    }

    if let Some(err_msg) = error
        && details.is_none()
    {
        return page.child(render_channel_error(
            state,
            active_channel_id,
            &err_msg,
            cx,
        ));
    }

    let Some(channel) = details else {
        return page.child(render_empty_state(
            IconName::Users,
            "No channel selected",
            "Click any channel name to view its profile and latest uploads.",
            None,
            cx,
        ));
    };

    let is_subscribed = subscribed_ids.contains(channel.id.as_str());
    let channel_header = render_channel_header(state, &channel, is_subscribed, cx);
    let theme = cx.theme();
    let video_count = channel.videos.len();
    let videos_label = format_count_label(video_count, "0 videos", "1 video", "videos");

    let page = page
        .child(channel_header)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_lg()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child("Videos"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(videos_label),
                ),
        );

    if channel.videos.is_empty() {
        page.child(render_empty_state(
            IconName::Play,
            "No videos found on this channel",
            "This channel hasn't published public videos or none were returned.",
            None,
            cx,
        ))
    } else {
        page.child(render_video_grid(
            state,
            &channel.videos,
            "channel",
            &resume_map,
            window,
            cx,
        ))
    }
}

fn render_channel_skeleton<V: 'static>(cx: &Context<V>) -> impl IntoElement {
    let theme = cx.theme();
    let block = theme.secondary;

    h_flex()
        .w_full()
        .p_5()
        .gap_4()
        .items_center()
        .rounded_xl()
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(div().w(px(72.0)).h(px(72.0)).rounded_full().bg(block))
        .child(
            v_flex()
                .gap_2()
                .child(div().w(px(220.0)).h(px(22.0)).rounded_md().bg(block))
                .child(
                    div()
                        .w(px(150.0))
                        .h(px(14.0))
                        .rounded_sm()
                        .bg(block.opacity(0.7)),
                ),
        )
}

fn render_channel_error<V: 'static>(
    state: &Entity<AppState>,
    active_channel_id: Option<ChannelId>,
    err_msg: &str,
    cx: &Context<V>,
) -> AnyElement {
    if let Some(cid) = active_channel_id {
        let state_for_retry = state.clone();
        render_error_banner(
            "channel-error-retry",
            "Failed to load channel",
            err_msg,
            "Retry",
            move |cx| {
                let cid = cid.clone();
                state_for_retry.update(cx, |s, cx| s.open_channel(cid, cx));
            },
            cx,
        )
        .into_any_element()
    } else {
        let state_for_home = state.clone();
        render_error_banner(
            "channel-error-home",
            "Failed to load channel",
            err_msg,
            "Back to Home",
            move |cx| state_for_home.update(cx, |s, cx| s.navigate(Route::Home, cx)),
            cx,
        )
        .into_any_element()
    }
}

pub fn render_watch_later<V: 'static>(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let videos = app.watch_later_videos.clone();
    let resume_map = build_resume_map(&app.watch_history);

    let count_text = format_count_label(
        videos.len(),
        "No saved videos",
        "1 saved video · Click the bookmark button on any card to remove",
        "saved videos · Click the bookmark button on any card to remove",
    );

    let page = render_page_container("watch-later-scroll")
        .child(render_page_header_title("Watch Later", count_text, false, cx));

    if videos.is_empty() {
        page.child(render_empty_state(
            IconName::Bookmark,
            "Your Watch Later list is empty",
            "Click the bookmark icon on any video card to save it here for later viewing.",
            Some(render_route_button(
                "wl-browse-home",
                "Browse Home",
                Route::Home,
                state,
            )),
            cx,
        ))
    } else {
        page.child(render_video_grid(
            state,
            &videos,
            "wl",
            &resume_map,
            window,
            cx,
        ))
    }
}

pub fn render_history<V: 'static>(
    state: &Entity<AppState>,
    _window: &mut Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    let app = state.read(cx);
    let entries = app.watch_history.clone();
    let watch_later_ids = app.watch_later_ids.clone();
    let save_history = app.settings.save_watch_history;
    app.images.ensure_min_capacity(entries.len() + 16);

    let base_count = format_count_label(
        entries.len(),
        "No watch history recorded",
        "1 video watched",
        "videos watched",
    );
    let count_text = if save_history {
        base_count
    } else if entries.is_empty() {
        "Watch history is paused".to_owned()
    } else {
        format!("{base_count} · Paused")
    };

    let mut page = render_page_container("history-scroll").child(render_action_header(
        "Watch History",
        count_text,
        None,
        render_history_header_actions(state, save_history, entries.is_empty()),
        cx,
    ));

    if entries.is_empty() {
        return page.child(render_history_empty_state(state, save_history, cx));
    }

    if !save_history {
        page = page.child(render_history_paused_banner(state, cx));
    }

    let cards: Vec<_> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| {
            let is_saved = watch_later_ids.contains(entry.video_id.as_str());
            render_history_card(state, entry, idx, is_saved, cx)
        })
        .collect();

    page.child(h_flex().w_full().flex_wrap().gap_5().items_start().children(cards))
}

fn render_history_header_actions(
    state: &Entity<AppState>,
    save_history: bool,
    entries_empty: bool,
) -> impl IntoElement {
    let state_for_toggle = state.clone();
    let state_for_clear = state.clone();

    let toggle_btn = Button::new("toggle-history-recording")
        .icon(if save_history {
            IconName::Pause
        } else {
            IconName::Play
        })
        .label(if save_history {
            "Pause History"
        } else {
            "Turn On History"
        })
        .on_click(move |_, _, cx| {
            state_for_toggle.update(cx, |s, cx| s.set_save_watch_history(!save_history, cx));
        });
    let toggle_btn = if save_history {
        toggle_btn.secondary()
    } else {
        toggle_btn.primary()
    };

    let clear_btn = Button::new("clear-history")
        .danger()
        .ghost()
        .icon(IconName::Trash)
        .label("Clear History")
        .disabled(entries_empty)
        .on_click(move |_, _, cx| {
            state_for_clear.update(cx, AppState::clear_history);
        });

    h_flex()
        .flex_shrink_0()
        .gap_2()
        .items_center()
        .child(toggle_btn)
        .child(clear_btn)
}

fn render_history_paused_banner<V: 'static>(
    state: &Entity<AppState>,
    cx: &Context<V>,
) -> impl IntoElement {
    let theme = cx.theme();
    let state_for_enable = state.clone();

    h_flex()
        .debug_selector(|| "history-paused-banner".to_owned())
        .w_full()
        .p_4()
        .gap_3()
        .items_center()
        .justify_between()
        .rounded_xl()
        .bg(rgba(0xf5_9e_0b_1a))
        .border_1()
        .border_color(rgba(0xf5_9e_0b_55))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_3()
                .items_center()
                .child(
                    Icon::new(IconName::Clock)
                        .size(px(18.0))
                        .text_color(rgb(0xf5_9e_0b)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.foreground)
                                .child("Watch history is paused"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child("New videos you play won't be saved until you turn watch history back on."),
                        ),
                ),
        )
        .child(
            div().flex_shrink_0().child(
                Button::new("history-banner-enable")
                    .primary()
                    .small()
                    .icon(IconName::Play)
                    .label("Turn On Watch History")
                    .on_click(move |_, _, cx| {
                        state_for_enable.update(cx, |s, cx| s.set_save_watch_history(true, cx));
                    }),
            ),
        )
}

fn render_history_empty_state<V: 'static>(
    state: &Entity<AppState>,
    save_history: bool,
    cx: &Context<V>,
) -> impl IntoElement {
    if !save_history {
        let state_for_enable = state.clone();
        return render_empty_state(
            IconName::Clock,
            "Watch history is paused",
            "Turn on watch history to keep track of videos you play and pick up where you left off.",
            Some(
                Button::new("history-empty-enable")
                    .primary()
                    .icon(IconName::Play)
                    .label("Turn On Watch History")
                    .on_click(move |_, _, cx| {
                        state_for_enable.update(cx, |s, cx| s.set_save_watch_history(true, cx));
                    }),
            ),
            cx,
        );
    }

    render_empty_state(
        IconName::Clock,
        "No watch history yet",
        "Videos you play will show up here with automatic resume progress.",
        Some(render_route_button(
            "history-browse-home",
            "Discover Videos",
            Route::Home,
            state,
        )),
        cx,
    )
}

fn render_history_thumbnail<V: 'static>(
    state: &Entity<AppState>,
    entry: &WatchHistoryEntry,
    summary: VideoSummary,
    idx: usize,
    has_resume: bool,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let thumb_element = render_thumbnail_box(state, &entry.thumbnail_url, px(300.0), px(168.0), cx);
    let resume_frac = compute_resume_fraction(entry.resume_secs, entry.duration_secs);
    let state_for_thumb = state.clone();

    let mut thumb_box = div()
        .id(SharedString::from(format!("hist-thumb-{idx}")))
        .relative()
        .w(px(300.0))
        .h(px(168.0))
        .rounded_xl()
        .overflow_hidden()
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            let vid = summary.id.clone();
            let s_copy = summary.clone();
            state_for_thumb.update(cx, |s, cx| s.open_video(vid, Some(s_copy), cx));
        })
        .child(thumb_element);

    if has_resume {
        thumb_box = thumb_box.child(
            div()
                .absolute()
                .bottom(px(8.0))
                .left(px(8.0))
                .px_1p5()
                .py(px(2.0))
                .rounded_sm()
                .bg(rgba(0xdc_26_26_eb))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xff_ff_ff))
                .child(format!("Resume {}", format_timecode(entry.resume_secs))),
        );
    }

    if let Some(dur) = entry.duration_secs {
        thumb_box = thumb_box.child(
            div()
                .absolute()
                .bottom(px(8.0))
                .right(px(8.0))
                .px_1p5()
                .py(px(2.0))
                .rounded_sm()
                .bg(rgba(0x09_09_0b_dd))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xff_ff_ff))
                .child(format_duration(dur)),
        );
    }

    if let Some(frac) = resume_frac {
        thumb_box = thumb_box.child(render_resume_progress_bar(frac, px(4.0)));
    }

    thumb_box
}

fn render_history_card<V: 'static>(
    state: &Entity<AppState>,
    entry: &WatchHistoryEntry,
    idx: usize,
    is_saved: bool,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let summary = history_entry_to_summary(entry);
    let has_resume = entry.resume_secs.is_finite() && entry.resume_secs > 1.0;
    let thumb_box = render_history_thumbnail(state, entry, summary.clone(), idx, has_resume, cx);

    let theme = cx.theme();
    let fg = theme.foreground;
    let hover_bg = theme.secondary;

    let state_for_title = state.clone();
    let title_summary = summary.clone();
    let title_for_tooltip = SharedString::from(entry.title.clone());
    let footer = render_history_card_footer(state, entry, summary, idx, is_saved, has_resume, cx);

    v_flex()
        .w(px(300.0))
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
                .child(
                    div()
                        .id(SharedString::from(format!("hist-title-{idx}")))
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
                        .tooltip(move |window, cx| {
                            build_title_tooltip(title_for_tooltip.clone(), window, cx)
                        })
                        .on_click(move |_, _, cx| {
                            let vid = title_summary.id.clone();
                            let s_copy = title_summary.clone();
                            state_for_title.update(cx, |s, cx| s.open_video(vid, Some(s_copy), cx));
                        })
                        .child(entry.title.clone()),
                )
                .child(footer),
        )
}

fn render_history_card_footer<V: 'static>(
    state: &Entity<AppState>,
    entry: &WatchHistoryEntry,
    summary: VideoSummary,
    idx: usize,
    is_saved: bool,
    has_resume: bool,
    cx: &Context<V>,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;
    let channel_el = render_channel_link(
        SharedString::from(format!("hist-ch-{idx}")),
        entry.channel_id.clone(),
        entry.channel_name.clone(),
        state,
        cx,
    );
    let progress_subtext = format_history_progress(entry, has_resume);
    let wl_btn = render_watch_later_button(
        SharedString::from(format!("hist-wl-{idx}")),
        is_saved,
        summary,
        state.clone(),
    );

    let state_for_remove = state.clone();
    let vid_for_remove = entry.video_id.clone();
    let remove_btn = Button::new(SharedString::from(format!("hist-rm-{idx}")))
        .xsmall()
        .ghost()
        .icon(IconName::X)
        .on_click(move |_, _, cx| {
            state_for_remove.update(cx, |s, cx| s.remove_history_item(&vid_for_remove, cx));
        });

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
                        .child(progress_subtext),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .child(wl_btn)
                .child(remove_btn),
        )
}

fn format_history_progress(entry: &WatchHistoryEntry, has_resume: bool) -> String {
    if let Some(dur) = entry.duration_secs
        && has_resume
    {
        format!(
            "{} / {}",
            format_timecode(entry.resume_secs),
            format_duration(dur)
        )
    } else if has_resume {
        format!("Watched to {}", format_timecode(entry.resume_secs))
    } else {
        "Watched".to_owned()
    }
}

fn render_channel_header<V: 'static>(
    state: &Entity<AppState>,
    channel: &ChannelDetails,
    is_subscribed: bool,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let avatar_el = render_channel_avatar(
        state,
        channel.avatar_url.as_deref(),
        &channel.name,
        72.0,
        true,
        cx,
    );
    let meta_line = build_channel_meta_line(channel);
    let sub_btn = render_channel_subscribe_button(state, channel, is_subscribed);
    let description = channel.description.trim().to_owned();

    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    v_flex()
        .debug_selector(|| "channel-header-card".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p_5()
        .gap_4()
        .rounded_xl()
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_4()
                        .items_center()
                        .child(div().flex_shrink_0().child(avatar_el))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .w_full()
                                        .text_2xl()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(fg)
                                        .truncate()
                                        .child(channel.name.clone()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .text_sm()
                                        .text_color(muted)
                                        .truncate()
                                        .child(meta_line),
                                ),
                        ),
                )
                .child(div().flex_shrink_0().child(sub_btn)),
        )
        .when(!description.is_empty(), |card| {
            card.child(
                div()
                    .w_full()
                    .max_h(px(72.0))
                    .overflow_hidden()
                    .text_sm()
                    .line_height(px(20.0))
                    .text_color(muted)
                    .child(description),
            )
        })
}

fn build_channel_meta_line(channel: &ChannelDetails) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(handle) = channel.handle.as_deref().map(str::trim)
        && !handle.is_empty()
    {
        parts.push(handle);
    }
    if let Some(subs_text) = channel.subscriber_count_text.as_deref().map(str::trim)
        && !subs_text.is_empty()
    {
        parts.push(subs_text);
    }
    parts.join(" · ")
}

fn render_channel_subscribe_button(
    state: &Entity<AppState>,
    channel: &ChannelDetails,
    is_subscribed: bool,
) -> Button {
    let state_for_sub = state.clone();
    let cid = channel.id.clone();
    let cname = channel.name.clone();
    let avatar_url = channel.avatar_url.clone();

    let btn = Button::new("channel-toggle-subscribe")
        .icon(if is_subscribed {
            IconName::Check
        } else {
            IconName::Plus
        })
        .label(if is_subscribed {
            "Subscribed"
        } else {
            "Subscribe"
        })
        .on_click(move |_, _, cx| {
            let cid = cid.clone();
            let cname = cname.clone();
            let avatar_url = avatar_url.clone();
            state_for_sub.update(cx, |s, cx| s.toggle_subscribe(cid, cname, avatar_url, cx));
        });
    if is_subscribed {
        btn.secondary()
    } else {
        btn.primary()
    }
}

fn render_channel_avatar<V: 'static>(
    state: &Entity<AppState>,
    avatar_url: Option<&str>,
    name: &str,
    size_px: f32,
    large_text: bool,
    cx: &mut Context<V>,
) -> AnyElement {
    if let Some(url) = avatar_url.filter(|u| !u.is_empty()) {
        return render_rounded_image_box(
            state,
            url,
            px(size_px),
            px(size_px),
            px(size_px * 0.5),
            cx,
        )
        .into_any_element();
    }

    let badge = div()
        .w(px(size_px))
        .h(px(size_px))
        .rounded_full()
        .bg(rgb(0xe5_09_14))
        .flex()
        .items_center()
        .justify_center()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(0xff_ff_ff))
        .child(channel_initial(name));

    if large_text {
        badge.text_2xl().into_any_element()
    } else {
        badge.text_xs().into_any_element()
    }
}

fn render_channel_pills<V: 'static>(
    state: &Entity<AppState>,
    subs: &[Subscription],
    cx: &mut Context<V>,
) -> impl IntoElement {
    let theme = cx.theme();
    let fg = theme.foreground;
    let bg = theme.sidebar;
    let border_color = theme.border;
    let hover_bg = theme.secondary;

    let pills: Vec<_> = subs
        .iter()
        .enumerate()
        .map(|(idx, sub)| {
            let st = state.clone();
            let cid = sub.channel_id.clone();
            let badge = render_channel_avatar(
                state,
                sub.avatar_url.as_deref(),
                &sub.channel_name,
                24.0,
                false,
                cx,
            );

            h_flex()
                .id(SharedString::from(format!("subs-pill-{idx}")))
                .max_w(px(220.0))
                .cursor_pointer()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_full()
                .bg(bg)
                .border_1()
                .border_color(border_color)
                .hover(move |s| s.bg(hover_bg))
                .on_click(move |_, _, cx| {
                    let cid = cid.clone();
                    st.update(cx, |s, cx| s.open_channel(cid, cx));
                })
                .child(div().flex_shrink_0().child(badge))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(sub.channel_name.clone()),
                )
        })
        .collect();

    h_flex().w_full().flex_wrap().gap_2().children(pills)
}

fn render_recent_search_chips<V: 'static>(
    state: &Entity<AppState>,
    queries: &[String],
    id_prefix: &str,
    cx: &Context<V>,
) -> impl IntoElement {
    let muted = cx.theme().muted_foreground;

    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(muted)
                .child(Icon::new(IconName::Search).size(px(12.0)).text_color(muted))
                .child("Recent:"),
        )
        .children(queries.iter().take(10).enumerate().map(|(idx, q)| {
            let st = state.clone();
            let query = q.clone();
            Button::new(SharedString::from(format!("{id_prefix}-{idx}")))
                .secondary()
                .xsmall()
                .label(q.clone())
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| s.submit_search(&query, cx));
                })
        }))
}

fn render_page_container(scroll_id: &'static str) -> Stateful<Div> {
    v_flex()
        .id(scroll_id)
        .debug_selector(move || scroll_id.to_owned())
        .overflow_y_scroll()
        .size_full()
        .p_6()
        .pb_10()
        .gap_5()
}

fn render_page_header_title<V: 'static>(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    truncate_title: bool,
    cx: &Context<V>,
) -> Div {
    let theme = cx.theme();
    let title_el = div()
        .w_full()
        .text_2xl()
        .font_weight(FontWeight::BOLD)
        .text_color(theme.foreground)
        .when(truncate_title, Div::truncate)
        .child(title.into());

    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(title_el)
        .child(
            div()
                .w_full()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(subtitle.into()),
        )
}

fn render_action_header<V: 'static>(
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    debug_id: Option<&'static str>,
    actions: impl IntoElement,
    cx: &Context<V>,
) -> impl IntoElement {
    h_flex()
        .when_some(debug_id, |el, id| el.debug_selector(move || id.to_owned()))
        .w_full()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap_4()
        .child(render_page_header_title(title, subtitle, false, cx))
        .child(actions)
}

fn available_grid_width<V: 'static>(
    state: &Entity<AppState>,
    window: &Window,
    cx: &Context<V>,
) -> f32 {
    let viewport_w = f32::from(window.viewport_size().width);
    let sidebar_w = if state.read(cx).sidebar_collapsed {
        64.0
    } else {
        232.0
    };
    // Subtract sidebar width, horizontal `p_6` page padding (48px), and scrollbar allowance (8px).
    (viewport_w - sidebar_w - 56.0).max(280.0)
}

fn render_home_chips_bar<V: 'static>(
    state: &Entity<AppState>,
    chips: &[HomeFeedChip],
    active_chip: Option<&str>,
    _cx: &Context<V>,
) -> impl IntoElement {
    h_flex()
        .debug_selector(|| "home-topic-chips".to_owned())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .gap_2()
        .children(chips.iter().take(14).enumerate().map(|(idx, chip)| {
            let st = state.clone();
            let label = chip.label.clone();
            let cont = chip.continuation.clone();
            let is_active = match active_chip {
                Some(active) => active.eq_ignore_ascii_case(&chip.label),
                None => chip.selected || chip.continuation.is_none(),
            };
            let btn = Button::new(SharedString::from(format!("home-chip-{idx}")))
                .xsmall()
                .label(chip.label.clone())
                .on_click(move |_, _, cx| {
                    let lbl = label.clone();
                    let tok = cont.clone();
                    st.update(cx, |s, cx| s.select_home_chip(lbl, tok, cx));
                });
            if is_active {
                btn.primary()
            } else {
                btn.secondary()
            }
        }))
}

struct FeedRenderParams<'a> {
    videos: &'a [VideoSummary],
    loading: bool,
    id_prefix: &'static str,
    resume_map: &'a HashMap<String, f32>,
}

fn render_feed_content<V: 'static>(
    state: &Entity<AppState>,
    params: &FeedRenderParams<'_>,
    window: &Window,
    render_empty: impl FnOnce(&mut Context<V>) -> AnyElement,
    cx: &mut Context<V>,
) -> AnyElement {
    if params.loading && params.videos.is_empty() {
        render_skeleton_grid(state, 12, window, cx).into_any_element()
    } else if params.videos.is_empty() {
        render_empty(cx)
    } else {
        render_video_grid(
            state,
            params.videos,
            params.id_prefix,
            params.resume_map,
            window,
            cx,
        )
        .into_any_element()
    }
}

fn render_route_button(
    id: &'static str,
    label: &'static str,
    route: Route,
    state: &Entity<AppState>,
) -> Button {
    let state = state.clone();
    Button::new(id)
        .primary()
        .label(label)
        .on_click(move |_, _, cx| {
            let route = route.clone();
            state.update(cx, |s, cx| s.navigate(route, cx));
        })
}

fn render_video_grid<V: 'static>(
    state: &Entity<AppState>,
    videos: &[VideoSummary],
    id_prefix: &str,
    resume_map: &HashMap<String, f32>,
    window: &Window,
    cx: &mut Context<V>,
) -> impl IntoElement {
    state
        .read(cx)
        .images
        .ensure_min_capacity(videos.len() + 16);
    let grid = compute_responsive_grid(available_grid_width(state, window, cx));
    let cols = grid.columns.max(1);
    let thumb_h = px(grid.thumb_height);

    let rows: Vec<_> = videos
        .chunks(cols)
        .enumerate()
        .map(|(row_idx, row_videos)| {
            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .gap_5()
                .items_start();
            for (col_idx, video) in row_videos.iter().enumerate() {
                let idx = row_idx * cols + col_idx;
                let resume = resume_map.get(video.id.as_str()).copied();
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(render_video_card(
                            state, video, id_prefix, idx, resume, thumb_h, cx,
                        )),
                );
            }
            for _ in row_videos.len()..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            row
        })
        .collect();

    let grid_sel = format!("{id_prefix}-video-grid");
    v_flex()
        .debug_selector(move || grid_sel.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_5()
        .children(rows)
}

fn render_skeleton_grid<V: 'static>(
    state: &Entity<AppState>,
    count: usize,
    window: &Window,
    cx: &Context<V>,
) -> impl IntoElement {
    let grid = compute_responsive_grid(available_grid_width(state, window, cx));
    let cols = grid.columns.max(1);
    let thumb_h = px(grid.thumb_height);
    let row_count = count.div_ceil(cols);

    v_flex()
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .gap_5()
        .children((0..row_count).map(|row_idx| {
            let start = row_idx * cols;
            let items_in_row = (count - start).min(cols);
            let mut row = h_flex()
                .w_full()
                .min_w_0()
                .flex_shrink_0()
                .gap_5()
                .items_start();
            for _ in 0..items_in_row {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(render_skeleton_card(thumb_h, cx)),
                );
            }
            for _ in items_in_row..cols {
                row = row.child(div().flex_1().min_w_0());
            }
            row
        }))
}

fn render_error_banner<F, V>(
    btn_id: &'static str,
    title: &str,
    message: &str,
    action_label: &'static str,
    on_retry: F,
    cx: &Context<V>,
) -> impl IntoElement
where
    F: Fn(&mut gpui::App) + 'static,
    V: 'static,
{
    let fg = cx.theme().foreground;

    h_flex()
        .debug_selector(|| "browse-error-banner".to_owned())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .p_4()
        .gap_4()
        .items_center()
        .justify_between()
        .rounded_xl()
        .bg(rgba(0xdc_26_26_1a))
        .border_1()
        .border_color(rgba(0xef_44_44_66))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xef_44_44))
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .debug_selector(|| "browse-error-message".to_owned())
                        .w_full()
                        .text_xs()
                        .text_color(fg)
                        .child(message.to_owned()),
                ),
        )
        .child(
            div().flex_shrink_0().child(
                Button::new(btn_id)
                    .secondary()
                    .small()
                    .icon(IconName::RefreshCw)
                    .label(action_label)
                    .on_click(move |_, _, cx| on_retry(cx)),
            ),
        )
}

fn render_empty_state<V: 'static>(
    icon: IconName,
    title: &str,
    description: &str,
    action: Option<Button>,
    cx: &Context<V>,
) -> impl IntoElement + use<V> {
    let theme = cx.theme();
    let fg = theme.foreground;
    let muted = theme.muted_foreground;

    v_flex()
        .w_full()
        .min_w_0()
        .py_12()
        .px_6()
        .gap_3()
        .items_center()
        .justify_center()
        .rounded_xl()
        .bg(theme.sidebar)
        .border_1()
        .border_color(theme.border)
        .child(
            div()
                .w(px(48.0))
                .h(px(48.0))
                .rounded_full()
                .bg(theme.secondary)
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(icon).size(px(22.0)).text_color(muted)),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(title.to_owned()),
        )
        .child(
            div()
                .w_full()
                .max_w(px(460.0))
                .text_center()
                .text_sm()
                .text_color(muted)
                .child(description.to_owned()),
        )
        .when_some(action, |el, btn| el.child(div().pt_1().child(btn)))
}

fn format_count_label(count: usize, zero: &str, singular: &str, plural_suffix: &str) -> String {
    match count {
        0 => zero.to_owned(),
        1 => singular.to_owned(),
        n => format!("{n} {plural_suffix}"),
    }
}

fn build_resume_map(entries: &[WatchHistoryEntry]) -> HashMap<String, f32> {
    entries
        .iter()
        .filter_map(|e| {
            let frac = compute_resume_fraction(e.resume_secs, e.duration_secs)?;
            Some((e.video_id.as_str().to_owned(), frac))
        })
        .collect()
}

fn compute_resume_fraction(resume_secs: f64, duration_secs: Option<u64>) -> Option<f32> {
    let dur = duration_secs? as f64;
    if dur <= 0.0 || !resume_secs.is_finite() || resume_secs <= 1.0 {
        return None;
    }
    Some((resume_secs / dur).clamp(0.0, 1.0) as f32)
}

fn history_entry_to_summary(entry: &WatchHistoryEntry) -> VideoSummary {
    VideoSummary {
        id: entry.video_id.clone(),
        title: entry.title.clone(),
        channel_name: entry.channel_name.clone(),
        channel_id: entry.channel_id.clone(),
        channel_avatar_url: None,
        thumbnail_url: entry.thumbnail_url.clone(),
        duration_secs: entry.duration_secs,
        view_count: None,
        published_text: None,
        is_live: false,
        is_short: false,
        is_members_only: false,
    }
}

fn channel_initial(name: &str) -> String {
    name.trim()
        .chars()
        .next()
        .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().to_string())
}
