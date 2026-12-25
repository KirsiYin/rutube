use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rutube_core::{
    ChannelId, CoreError, SponsorBlockProvider, SponsorCategory, VideoId, YouTubeCatalog,
};
use rutube_youtube::{InnerTubeClient, SponsorBlockApi, YouTubeServices, video_id_hash_prefix};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
struct RecordedRequest {
    method: String,
    target: String,
    body: String,
}

impl RecordedRequest {
    fn json_body(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON request body `{}`: {e}", self.body))
    }
}

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    request_count: Arc<AtomicUsize>,
    handle: JoinHandle<()>,
}

impl MockServer {
    async fn start<F>(handler: F) -> Self
    where
        F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("failed to bind mock TcpListener: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("failed to get local_addr: {e}"));

        let requests = Arc::new(Mutex::new(Vec::new()));
        let request_count = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);

        let srv_requests = Arc::clone(&requests);
        let srv_count = Arc::clone(&request_count);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let reqs = Arc::clone(&srv_requests);
                let count = Arc::clone(&srv_count);
                let h = Arc::clone(&handler);
                tokio::spawn(async move {
                    handle_connection(stream, reqs, count, h).await;
                });
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            requests,
            request_count,
            handle,
        }
    }

    fn count(&self) -> usize {
        self.request_count.load(Ordering::SeqCst)
    }

    async fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().await.clone()
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn handle_connection<F>(
    mut stream: TcpStream,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    request_count: Arc<AtomicUsize>,
    handler: Arc<F>,
) where
    F: Fn(&RecordedRequest) -> (u16, String) + Send + Sync + 'static,
{
    let Some(req) = read_http_request(&mut stream).await else {
        return;
    };

    request_count.fetch_add(1, Ordering::SeqCst);
    requests.lock().await.push(req.clone());

    let (status, body) = handler(&req);
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Status",
    };

    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n\
         {body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read_http_request(stream: &mut TcpStream) -> Option<RecordedRequest> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0_u8; 1024];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();

    let mut content_length: usize = 0;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
            && let Ok(parsed) = value.trim().parse::<usize>()
        {
            content_length = parsed;
        }
    }

    let body_start = header_end + 4;
    while buf.len() < body_start + content_length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    let body_end = (body_start + content_length).min(buf.len());
    let body = String::from_utf8_lossy(&buf[body_start..body_end]).into_owned();

    Some(RecordedRequest {
        method,
        target,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn video_renderer_json(video_id: &str, title: &str, channel: &str) -> Value {
    json!({
        "videoRenderer": {
            "videoId": video_id,
            "title": { "runs": [{ "text": title }] },
            "ownerText": {
                "runs": [{
                    "text": channel,
                    "navigationEndpoint": {
                        "browseEndpoint": { "browseId": "UC0000000000000001" }
                    }
                }]
            },
            "lengthText": { "simpleText": "4:20" },
            "viewCountText": { "simpleText": "12,345 views" }
        }
    })
}

#[tokio::test]
async fn innertube_trending_primary_browse_success() {
    let server = MockServer::start(|req| {
        assert_eq!(req.method, "POST");
        assert!(req.target.starts_with("/browse"));
        let body = req.json_body();
        assert_eq!(body.get("browseId").and_then(Value::as_str), Some("FEtrending"));

        let resp = json!({
            "contents": {
                "items": [
                    video_renderer_json("dQw4w9WgXcQ", "Trending Hit", "Top Creator")
                ]
            }
        });
        (200, resp.to_string())
    })
    .await;

    let client = InnerTubeClient::new().with_base_url(&server.base_url);
    let items = client
        .trending()
        .await
        .unwrap_or_else(|e| panic!("trending failed: {e}"));

    assert_eq!(server.count(), 1);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id.as_str(), "dQw4w9WgXcQ");
    assert_eq!(items[0].title, "Trending Hit");
}

#[tokio::test]
async fn innertube_trending_falls_back_to_fe_what_to_watch() {
    let server = MockServer::start(|req| {
        let body = req.json_body();
        match body.get("browseId").and_then(Value::as_str) {
            Some("FEtrending") => (200, json!({ "contents": {} }).to_string()),
            Some("FEwhat_to_watch") => (
                200,
                json!({
                    "contents": [
                        video_renderer_json("9bZkp7q19f0", "Home Feed Video", "Home Channel")
                    ]
                })
                .to_string(),
            ),
            other => panic!("unexpected browseId: {other:?}"),
        }
    })
    .await;

    let client = InnerTubeClient::new().with_base_url(&server.base_url);
    let items = client
        .trending()
        .await
        .unwrap_or_else(|e| panic!("trending fallback failed: {e}"));

    assert_eq!(server.count(), 2);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id.as_str(), "9bZkp7q19f0");
    assert_eq!(items[0].title, "Home Feed Video");
}

#[tokio::test]
async fn innertube_trending_falls_back_to_search_when_browse_empty() {
    let server = MockServer::start(|req| {
        if req.target.starts_with("/browse") {
            (200, json!({}).to_string())
        } else if req.target.starts_with("/search") {
            let body = req.json_body();
            assert!(body.get("query").and_then(Value::as_str).is_some());
            (
                200,
                json!({
                    "contents": [
                        video_renderer_json("jNQXAC9IVRw", "Search Fallback Video", "Fallback Ch")
                    ]
                })
                .to_string(),
            )
        } else {
            panic!("unexpected path: {}", req.target);
        }
    })
    .await;

    let client = InnerTubeClient::new().with_base_url(&server.base_url);
    let items = client
        .trending()
        .await
        .unwrap_or_else(|e| panic!("trending search fallback failed: {e}"));

    assert_eq!(server.count(), 3);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id.as_str(), "jNQXAC9IVRw");
    assert_eq!(items[0].title, "Search Fallback Video");
}

#[tokio::test]
async fn innertube_search_with_query_and_continuation_skips_ads() {
    let server = MockServer::start(|req| {
        assert!(req.target.starts_with("/search"));
        let body = req.json_body();
        assert!(body.pointer("/context/client/clientName").is_some());

        if let Some(q) = body.get("query").and_then(Value::as_str) {
            assert_eq!(q, "rust gpui");
            assert!(body.get("continuation").is_none());
            (
                200,
                json!({
                    "contents": [
                        {
                            "adSlotRenderer": {
                                "videoRenderer": {
                                    "videoId": "adSkip12345",
                                    "title": { "simpleText": "Buy Now Ad" }
                                }
                            }
                        },
                        {
                            "promotedVideoRenderer": {
                                "videoId": "promoSkip12",
                                "title": { "simpleText": "Promoted Video" }
                            }
                        },
                        video_renderer_json("rustPage1Id", "GPUI Tutorial Part 1", "Rust Dev"),
                        {
                            "continuationItemRenderer": {
                                "continuationEndpoint": {
                                    "continuationCommand": { "token": "PAGE_2_TOKEN" }
                                }
                            }
                        }
                    ]
                })
                .to_string(),
            )
        } else {
            assert_eq!(
                body.get("continuation").and_then(Value::as_str),
                Some("PAGE_2_TOKEN")
            );
            assert!(body.get("query").is_none());
            (
                200,
                json!({
                    "onResponseReceivedCommands": [
                        video_renderer_json("rustPage2Id", "GPUI Tutorial Part 2", "Rust Dev")
                    ]
                })
                .to_string(),
            )
        }
    })
    .await;

    let client = InnerTubeClient::new()
        .with_base_url(&server.base_url)
        .with_locale("en", "US");

    let page1 = client
        .search("rust gpui", None)
        .await
        .unwrap_or_else(|e| panic!("search page 1 failed: {e}"));
    assert_eq!(page1.query, "rust gpui");
    assert_eq!(page1.items.len(), 1);
    assert_eq!(page1.items[0].id.as_str(), "rustPage1Id");
    assert_eq!(page1.continuation.as_deref(), Some("PAGE_2_TOKEN"));

    let page2 = client
        .search("rust gpui", page1.continuation.as_deref())
        .await
        .unwrap_or_else(|e| panic!("search page 2 failed: {e}"));
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].id.as_str(), "rustPage2Id");
    assert!(page2.continuation.is_none());
    assert_eq!(server.count(), 2);
}

#[tokio::test]
async fn innertube_video_details_hits_next_and_player_concurrently() {
    let server = MockServer::start(|req| {
        let body = req.json_body();
        assert_eq!(
            body.get("videoId").and_then(Value::as_str),
            Some("dQw4w9WgXcQ")
        );

        if req.target.starts_with("/next") {
            let next_json = json!({
                "contents": {
                    "twoColumnWatchNextResults": {
                        "results": {
                            "results": {
                                "contents": [
                                    {
                                        "videoPrimaryInfoRenderer": {
                                            "title": { "runs": [{ "text": "Mocked Video Title" }] },
                                            "viewCount": {
                                                "videoViewCountRenderer": {
                                                    "viewCount": { "simpleText": "123,456 views" }
                                                }
                                            },
                                            "videoActions": {
                                                "menuRenderer": {
                                                    "topLevelButtons": [{
                                                        "segmentedLikeDislikeButtonViewModel": {
                                                            "likeButtonViewModel": {
                                                                "likeButtonViewModel": {
                                                                    "toggleButtonViewModel": {
                                                                        "toggleButtonViewModel": {
                                                                            "defaultButtonViewModel": {
                                                                                "buttonViewModel": {
                                                                                    "title": "4.5K"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }]
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "videoSecondaryInfoRenderer": {
                                            "owner": {
                                                "videoOwnerRenderer": {
                                                    "title": { "runs": [{ "text": "Mock Creator" }] },
                                                    "subscriberCountText": { "simpleText": "50K subscribers" },
                                                    "navigationEndpoint": {
                                                        "browseEndpoint": { "browseId": "UCmockCreator00001" }
                                                    }
                                                }
                                            },
                                            "attributedDescription": {
                                                "content": "Video description\n0:00 Intro\n1:00 Demo\n3:00 Summary"
                                            }
                                        }
                                    }
                                ]
                            }
                        },
                        "secondaryResults": {
                            "secondaryResults": {
                                "results": [
                                    {
                                        "compactVideoRenderer": {
                                            "videoId": "relVid12345",
                                            "title": { "simpleText": "Next Up Video" },
                                            "longBylineText": { "runs": [{ "text": "Related Ch" }] }
                                        }
                                    }
                                ]
                            }
                        }
                    }
                }
            });
            (200, next_json.to_string())
        } else if req.target.starts_with("/player") {
            let player_json = json!({
                "videoDetails": {
                    "lengthSeconds": "240",
                    "keywords": ["rust", "integration"]
                }
            });
            (200, player_json.to_string())
        } else {
            panic!("unexpected path: {}", req.target);
        }
    })
    .await;

    let client = InnerTubeClient::new().with_base_url(&server.base_url);
    let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    let details = client
        .video_details(&id)
        .await
        .unwrap_or_else(|e| panic!("video_details failed: {e}"));

    assert_eq!(server.count(), 2);
    let recorded = server.recorded_requests().await;
    assert!(recorded.iter().any(|r| r.target.starts_with("/next")));
    assert!(recorded.iter().any(|r| r.target.starts_with("/player")));

    assert_eq!(details.summary.title, "Mocked Video Title");
    assert_eq!(details.summary.channel_name, "Mock Creator");
    assert_eq!(details.summary.duration_secs, Some(240));
    assert_eq!(details.summary.view_count, Some(123_456));
    assert_eq!(details.like_count, Some(4_500));
    assert_eq!(
        details.description,
        "Video description\n0:00 Intro\n1:00 Demo\n3:00 Summary"
    );
    assert_eq!(details.chapters.len(), 3);
    assert_eq!(details.chapters[0].title, "Intro");
    assert_eq!(details.chapters[2].end_secs, Some(240.0));
    assert_eq!(details.related.len(), 1);
    assert_eq!(details.related[0].id.as_str(), "relVid12345");
    assert_eq!(details.keywords, vec!["rust", "integration"]);
}

#[tokio::test]
async fn innertube_search_filtered_sends_filter_params_and_parses_channels() {
    let server = MockServer::start(|req| {
        assert!(req.target.starts_with("/search"));
        let body = req.json_body();
        assert_eq!(body.get("query").and_then(Value::as_str), Some("dr nho"));
        assert_eq!(
            body.get("params").and_then(Value::as_str),
            rutube_core::SearchFilter::Live.yt_params()
        );
        (
            200,
            json!({
                "contents": [
                    {
                        "channelRenderer": {
                            "channelId": "UCi9EpcD2GHmF8kDyyhx_aIg",
                            "title": { "simpleText": "DrNho" },
                            "subscriberCountText": { "simpleText": "@DrNhoSwGaming" },
                            "videoCountText": { "simpleText": "20.9K subscribers" }
                        }
                    },
                    {
                        "videoRenderer": {
                            "videoId": "myQmj1_s_tM",
                            "title": { "simpleText": "Live Stream Now" },
                            "badges": [
                                { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                            ]
                        }
                    }
                ]
            })
            .to_string(),
        )
    })
    .await;

    let client = InnerTubeClient::new()
        .with_base_url(&server.base_url)
        .with_locale("en", "VN");
    let page = client
        .search_filtered("dr nho", rutube_core::SearchFilter::Live, None)
        .await
        .unwrap_or_else(|e| panic!("search_filtered failed: {e}"));

    assert_eq!(page.channels.len(), 1);
    assert_eq!(page.channels[0].name, "DrNho");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id.as_str(), "myQmj1_s_tM");
    assert!(page.items[0].is_live);
}

#[tokio::test]
async fn innertube_default_search_pins_active_livestream_of_matched_channel_only() {
    let server = MockServer::start(|req| {
        assert!(req.target.starts_with("/search"));
        let body = req.json_body();
        if body.get("params").and_then(Value::as_str) == rutube_core::SearchFilter::Live.yt_params()
        {
            (
                200,
                json!({
                    "contents": [
                        {
                            "videoRenderer": {
                                "videoId": "myQmj1_s_tM",
                                "title": { "simpleText": "Light vam + Artamiel in Spec" },
                                "ownerText": {
                                    "runs": [{
                                        "text": "DrNho",
                                        "navigationEndpoint": {
                                            "browseEndpoint": { "browseId": "UCi9EpcD2GHmF8kDyyhx_aIg" }
                                        }
                                    }]
                                },
                                "badges": [
                                    { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                                ]
                            }
                        },
                        {
                            "videoRenderer": {
                                "videoId": "unrelated01",
                                "title": { "simpleText": "Unrelated Live Stream" },
                                "ownerText": {
                                    "runs": [{
                                        "text": "Other Channel",
                                        "navigationEndpoint": {
                                            "browseEndpoint": { "browseId": "UCotherChannel000000001" }
                                        }
                                    }]
                                },
                                "badges": [
                                    { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                                ]
                            }
                        }
                    ]
                })
                .to_string(),
            )
        } else {
            (
                200,
                json!({
                    "contents": [
                        {
                            "channelRenderer": {
                                "channelId": "UCi9EpcD2GHmF8kDyyhx_aIg",
                                "title": { "simpleText": "DrNho - Summoners war - Gamer" }
                            }
                        },
                        video_renderer_json("TvJBjV28cTI", "Old Dr Nho Video", "DrNho")
                    ]
                })
                .to_string(),
            )
        }
    })
    .await;

    let client = InnerTubeClient::new()
        .with_base_url(&server.base_url)
        .with_locale("en", "VN");
    let page = client
        .search("dr nhọ", None)
        .await
        .unwrap_or_else(|e| panic!("default search failed: {e}"));

    assert_eq!(server.count(), 2);
    assert_eq!(page.channels.len(), 1);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].id.as_str(), "myQmj1_s_tM");
    assert!(page.items[0].is_live);
    assert_eq!(page.items[1].id.as_str(), "TvJBjV28cTI");
}

#[tokio::test]
async fn innertube_channel_details_supports_uc_id_and_handle_resolution() {
    let server = MockServer::start(|req| {
        let body = req.json_body();
        if req.target.starts_with("/navigation/resolve_url") {
            assert_eq!(
                body.get("url").and_then(Value::as_str),
                Some("https://www.youtube.com/@rustlang")
            );
            (
                200,
                json!({
                    "endpoint": {
                        "browseEndpoint": {
                            "browseId": "UCaYhcUwRBNscFNUKTjgPFiA"
                        }
                    }
                })
                .to_string(),
            )
        } else if req.target.starts_with("/browse") {
            assert_eq!(
                body.get("browseId").and_then(Value::as_str),
                Some("UCaYhcUwRBNscFNUKTjgPFiA")
            );
            let is_streams_tab =
                body.get("params").and_then(Value::as_str) == Some("EgdzdHJlYW1z8gYECgJ6AA==");
            let contents = if is_streams_tab {
                json!([
                    {
                        "videoRenderer": {
                            "videoId": "rustLiveNow",
                            "title": { "simpleText": "RustConf Live Q&A" },
                            "badges": [
                                { "metadataBadgeRenderer": { "style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE" } }
                            ]
                        }
                    }
                ])
            } else {
                json!([video_renderer_json("rustKeynote", "RustConf Talk", "")])
            };
            (
                200,
                json!({
                    "metadata": {
                        "channelMetadataRenderer": {
                            "externalId": "UCaYhcUwRBNscFNUKTjgPFiA",
                            "title": "Rust",
                            "description": "Official Rust channel",
                            "vanityChannelUrl": "https://www.youtube.com/@rustlang"
                        }
                    },
                    "contents": contents
                })
                .to_string(),
            )
        } else {
            panic!("unexpected path: {}", req.target);
        }
    })
    .await;

    let client = InnerTubeClient::new().with_base_url(&server.base_url);

    // 1. Direct UC... ID skips /navigation/resolve_url and fetches Videos + Live tabs concurrently
    let uc_id = ChannelId::new("UCaYhcUwRBNscFNUKTjgPFiA").unwrap_or_else(|e| panic!("{e}"));
    let uc_details = client
        .channel_details(&uc_id)
        .await
        .unwrap_or_else(|e| panic!("channel_details(UC) failed: {e}"));
    assert_eq!(server.count(), 2);
    assert_eq!(uc_details.id, uc_id);
    assert_eq!(uc_details.name, "Rust");
    assert_eq!(uc_details.handle.as_deref(), Some("@rustlang"));
    assert_eq!(uc_details.videos.len(), 2);
    assert_eq!(uc_details.videos[0].id.as_str(), "rustLiveNow");
    assert!(uc_details.videos[0].is_live);
    assert_eq!(uc_details.videos[0].channel_name, "Rust");
    assert_eq!(uc_details.videos[1].id.as_str(), "rustKeynote");
    assert_eq!(uc_details.videos[1].channel_name, "Rust");

    // 2. @handle resolves via /navigation/resolve_url first, then calls Videos + Live /browse
    let handle_id = ChannelId::new("@rustlang").unwrap_or_else(|e| panic!("{e}"));
    let handle_details = client
        .channel_details(&handle_id)
        .await
        .unwrap_or_else(|e| panic!("channel_details(@handle) failed: {e}"));
    assert_eq!(server.count(), 5);
    assert_eq!(handle_details.id.as_str(), "UCaYhcUwRBNscFNUKTjgPFiA");
    assert_eq!(handle_details.name, "Rust");
    assert_eq!(handle_details.videos.len(), 2);
    assert!(handle_details.videos[0].is_live);

    let recorded = server.recorded_requests().await;
    assert!(
        recorded[2]
            .target
            .starts_with("/navigation/resolve_url")
    );
    assert!(recorded[3].target.starts_with("/browse"));
    assert!(recorded[4].target.starts_with("/browse"));
}

#[tokio::test]
async fn innertube_http_500_propagates_network_error() {
    let server = MockServer::start(|_| (500, "internal failure".to_owned())).await;
    let client = InnerTubeClient::new().with_base_url(&server.base_url);

    let search_err = client.search("anything", None).await;
    assert!(
        matches!(search_err, Err(CoreError::Network(ref msg)) if msg.contains("500")),
        "expected CoreError::Network with 500, got {search_err:?}"
    );

    let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    let details_err = client.video_details(&id).await;
    assert!(
        matches!(details_err, Err(CoreError::Network(_))),
        "expected CoreError::Network when /next and /player both fail, got {details_err:?}"
    );
}

#[tokio::test]
async fn sponsorblock_http_200_filters_sorts_caches_and_clears_cache() {
    let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    let expected_prefix = video_id_hash_prefix(&id);
    let expected_path = format!("/api/skipSegments/{expected_prefix}");

    let server = MockServer::start(move |req| {
        assert_eq!(req.method, "GET");
        assert!(
            req.target.starts_with(&expected_path),
            "unexpected SponsorBlock path: {}",
            req.target
        );
        assert!(req.target.contains("categories="));

        let payload = json!([
            {
                "videoID": "otherVid999",
                "segments": [
                    { "UUID": "other", "category": "sponsor", "segment": [1.0, 5.0], "videoDuration": 100.0 }
                ]
            },
            {
                "videoID": "dQw4w9WgXcQ",
                "segments": [
                    { "UUID": "seg-outro", "category": "outro", "segment": [180.0, 210.0], "videoDuration": 212.0 },
                    { "UUID": "seg-filler-filtered", "category": "filler", "segment": [90.0, 110.0], "videoDuration": 212.0 },
                    { "UUID": "seg-sponsor", "category": "sponsor", "segment": [15.0, 45.0], "videoDuration": 212.0 }
                ]
            }
        ]);
        (200, payload.to_string())
    })
    .await;

    let api = SponsorBlockApi::new().with_base_url(&server.base_url);
    let categories = [SponsorCategory::Sponsor, SponsorCategory::Outro];

    // First call hits HTTP server and returns filtered & sorted segments.
    let first = api
        .fetch_segments(&id, &categories)
        .await
        .unwrap_or_else(|e| panic!("first fetch failed: {e}"));
    assert_eq!(server.count(), 1);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].uuid, "seg-sponsor");
    assert_eq!(first[1].uuid, "seg-outro");

    // Second call hits in-memory cache (server count remains 1).
    let second = api
        .fetch_segments(&id, &[SponsorCategory::Outro, SponsorCategory::Sponsor])
        .await
        .unwrap_or_else(|e| panic!("cached fetch failed: {e}"));
    assert_eq!(server.count(), 1);
    assert_eq!(second, first);

    // Clearing cache forces a fresh HTTP request (server count becomes 2).
    api.clear_cache().await;
    let third = api
        .fetch_segments(&id, &categories)
        .await
        .unwrap_or_else(|e| panic!("post-clear fetch failed: {e}"));
    assert_eq!(server.count(), 2);
    assert_eq!(third, first);
}

#[tokio::test]
async fn sponsorblock_http_404_returns_empty_and_caches() {
    let server = MockServer::start(|_| (404, "Not Found".to_owned())).await;
    let api = SponsorBlockApi::new().with_base_url(&server.base_url);
    let id = VideoId::parse("jNQXAC9IVRw").unwrap_or_else(|e| panic!("{e}"));

    let segs = api
        .fetch_segments(&id, &[SponsorCategory::Sponsor])
        .await
        .unwrap_or_else(|e| panic!("404 should return Ok(empty): {e}"));
    assert_eq!(segs, Vec::new());
    assert_eq!(server.count(), 1);

    // Cached empty result avoids hitting server again.
    let segs2 = api
        .fetch_segments(&id, &[SponsorCategory::Sponsor])
        .await
        .unwrap_or_else(|e| panic!("cached 404 failed: {e}"));
    assert_eq!(segs2, Vec::new());
    assert_eq!(server.count(), 1);
}

#[tokio::test]
async fn sponsorblock_http_500_returns_network_error() {
    let server = MockServer::start(|_| (500, "server boom".to_owned())).await;
    let api = SponsorBlockApi::new().with_base_url(&server.base_url);
    let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));

    let err = api
        .fetch_segments(&id, &[SponsorCategory::Sponsor])
        .await;
    assert!(
        matches!(err, Err(CoreError::Network(ref msg)) if msg.contains("500")),
        "expected CoreError::Network(500), got {err:?}"
    );
}

#[test]
fn youtube_services_new_and_with_yt_dlp_path() {
    let default_services = YouTubeServices::new(None);
    let custom_path = PathBuf::from("/nonexistent/custom/yt-dlp");
    let custom_services = default_services.with_yt_dlp_path(Some(custom_path.clone()));

    let err = custom_services.resolver.discover_binary();
    assert!(
        matches!(err, Err(CoreError::Extractor(ref msg)) if msg.contains("/nonexistent/custom/yt-dlp")),
        "expected Extractor error mentioning custom path, got {err:?}"
    );

    let direct_custom = YouTubeServices::new(Some(custom_path));
    assert!(matches!(
        direct_custom.resolver.discover_binary(),
        Err(CoreError::Extractor(_))
    ));
}

#[tokio::test]
async fn oauth_data_api_client_profile_subscriptions_playlists_and_rating() {
    use rutube_core::{VideoRating, YouTubeSyncProvider as _};
    use rutube_youtube::YouTubeDataApiClient;

    let server = MockServer::start(|req| {
        if req.target.starts_with("/channels") {
            (
                200,
                json!({
                    "items": [{
                        "id": "UC_me_123",
                        "snippet": {
                            "title": "Amber Dev",
                            "customUrl": "@amberdev",
                            "thumbnails": {"default": {"url": "https://img/a.jpg"}}
                        }
                    }]
                })
                .to_string(),
            )
        } else if req.target.starts_with("/subscriptions") && req.method == "GET" {
            (
                200,
                json!({
                    "items": [{
                        "id": "sub_res_1",
                        "snippet": {
                            "title": "Rust Foundation",
                            "resourceId": {"channelId": "UC_rust_01"},
                            "thumbnails": {"default": {"url": "https://img/r.jpg"}}
                        }
                    }]
                })
                .to_string(),
            )
        } else if req.target.starts_with("/playlists") {
            (
                200,
                json!({
                    "items": [{
                        "id": "PL_rust_1",
                        "snippet": {"title": "Rust Talks"},
                        "contentDetails": {"itemCount": 14}
                    }]
                })
                .to_string(),
            )
        } else {
            (204, String::new())
        }
    })
    .await;

    let api = YouTubeDataApiClient::new().with_base_url(&server.base_url);
    let profile = api
        .fetch_profile("tok123")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(profile.display_name, "Amber Dev");
    assert_eq!(profile.handle.as_deref(), Some("@amberdev"));

    let subs = api
        .list_subscriptions("tok123")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0].channel_name, "Rust Foundation");

    let playlists = api
        .list_playlists("tok123")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].title, "Rust Talks");
    assert_eq!(playlists[0].item_count, 14);

    let vid = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
    api.rate_video("tok123", &vid, VideoRating::Like)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

#[tokio::test]
async fn innertube_prefers_personalized_home_and_fetches_vlwl_when_cookies_active() {
    use rutube_youtube::YouTubeCookieJar;

    let server = MockServer::start(|req| {
        let body = req.json_body();
        let browse_id = body
            .get("browseId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let vid_id = match browse_id {
            "FEwhat_to_watch" => "persHome001",
            "VLWL" => "watchLat001",
            "FEhistory" => "histItem001",
            "FEsubscriptions" => "subFeed0001",
            _ => "otherVid001",
        };
        let payload = json!({
            "contents": {
                "videoRenderer": {
                    "videoId": vid_id,
                    "title": {"runs": [{"text": format!("Video {browse_id}")}]},
                    "ownerText": {"runs": [{"text": "Creator"}]}
                }
            }
        });
        (200, payload.to_string())
    })
    .await;

    let jar = YouTubeCookieJar::from_netscape_str(
        ".youtube.com\tTRUE\t/\tTRUE\t2147483647\tSAPISID\ttest_cookie_sapisid\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let client = InnerTubeClient::new().with_base_url(&server.base_url);
    client.set_cookie_jar(Some(jar));
    assert!(client.has_authenticated_cookies());

    let home = client.trending().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(home[0].id.as_str(), "persHome001");

    let wl = client
        .authenticated_watch_later()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(wl[0].id.as_str(), "watchLat001");

    let hist = client
        .authenticated_history()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(hist[0].id.as_str(), "histItem001");

    let subs_feed = client
        .authenticated_subscriptions_feed()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(subs_feed[0].id.as_str(), "subFeed0001");
}
