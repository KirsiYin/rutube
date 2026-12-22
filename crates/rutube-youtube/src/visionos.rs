//! Fast, PO-Token-free stream resolution through `InnerTube`'s `visionOS` client.
//!
//! The `visionOS` client (as defined by yt-dlp, `INNERTUBE_CLIENTS["visionos"]`) currently
//! returns plain, unciphered stream URLs and an HLS manifest that need neither signature
//! deobfuscation, a JS runtime nor a PO Token. Resolving through it is one HTTPS request
//! (plus the HLS master playlist) instead of spawning `yt-dlp`, which also keeps the
//! request volume that triggers "Sign in to confirm you're not a bot" low.
//!
//! The client is unauthenticated (it does not take cookies), so signed-in-only videos
//! (members-only, age-restricted) and "Made for kids" videos fail here; [`LayeredResolver`]
//! then falls back to `yt-dlp`. Client constants must be kept in step with yt-dlp's
//! definition whenever `YouTube` changes it.
//!
//! Progressive (`adaptiveFormats`) URLs of this client are cut off after 1 MiB on some
//! networks, while its HLS segments keep playing, so HLS variants are used whenever the
//! response has a manifest; adaptive formats are only a fallback.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use parking_lot::RwLock;
use rutube_core::{
    AudioStream, Chapter, CoreError, ResolvedMedia, Result, StreamResolver, SubtitleTrack, VideoId,
    VideoStream,
};
use serde_json::{Value, json};

use crate::parsers::best_thumbnail_url;

const PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const CLIENT_NAME: &str = "VISIONOS";
const CLIENT_NAME_ID: &str = "101";
const CLIENT_VERSION: &str = "1.02";
const DEVICE_MAKE: &str = "Apple";
const DEVICE_MODEL: &str = "RealityDevice17,1";
const OS_NAME: &str = "visionOS";
const OS_VERSION: &str = "26.5.23O471";
/// User agent sent with the player request and with every stream request (mpv).
pub const VISIONOS_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) \
AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
/// Stream URLs live for about six hours; re-resolving well before that is cheap.
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const CACHE_MAX_ENTRIES: usize = 32;

/// Resolver that calls `InnerTube /player` as the `visionOS` client.
#[derive(Debug, Clone)]
pub struct VisionOsResolver {
    client: reqwest::Client,
    player_url: String,
    /// Guest visitor id returned by `YouTube`, reused so requests look like one session.
    visitor_data: Arc<RwLock<Option<String>>>,
    cache: Arc<RwLock<HashMap<String, (Instant, ResolvedMedia)>>>,
}

impl Default for VisionOsResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl VisionOsResolver {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .user_agent(VISIONOS_USER_AGENT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self {
            client,
            player_url: PLAYER_URL.to_owned(),
            visitor_data: Arc::new(RwLock::new(None)),
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Overrides the player endpoint (tests).
    #[must_use]
    pub fn with_player_url(mut self, url: impl Into<String>) -> Self {
        self.player_url = url.into();
        self
    }

    fn cached(&self, id: &str) -> Option<ResolvedMedia> {
        let cache = self.cache.read();
        let (at, media) = cache.get(id)?;
        (at.elapsed() < CACHE_TTL).then(|| media.clone())
    }

    fn remember(&self, id: &str, media: &ResolvedMedia) {
        crate::put_ttl_cached(
            &self.cache,
            id.to_owned(),
            media,
            CACHE_TTL,
            CACHE_MAX_ENTRIES,
        );
    }

    async fn player(&self, id: &VideoId) -> Result<Value> {
        let visitor = self.visitor_data.read().clone();
        let body = player_request_body(id.as_str(), visitor.as_deref());
        let mut req = self
            .client
            .post(&self.player_url)
            .header("X-YouTube-Client-Name", CLIENT_NAME_ID)
            .header("X-YouTube-Client-Version", CLIENT_VERSION)
            .header("Origin", "https://www.youtube.com")
            .json(&body);
        if let Some(v) = &visitor {
            req = req.header("X-Goog-Visitor-Id", v.as_str());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("visionOS player request failed: {e}")))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(CoreError::Extractor(format!(
                "visionOS player returned HTTP {status}"
            )));
        }
        let json: Value = resp
            .json()
            .await
            .map_err(|e| CoreError::Extractor(format!("visionOS player JSON: {e}")))?;
        crate::store_visitor_data(&self.visitor_data, &json);
        Ok(json)
    }

    async fn fetch_text(&self, url: &str) -> Result<String> {
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("HLS manifest request failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(CoreError::Extractor(format!(
                "HLS manifest returned HTTP {}",
                resp.status()
            )));
        }
        resp.text()
            .await
            .map_err(|e| CoreError::Network(format!("HLS manifest read failed: {e}")))
    }
}

#[async_trait]
impl StreamResolver for VisionOsResolver {
    async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia> {
        if let Some(media) = self.cached(id.as_str()) {
            return Ok(media);
        }
        let player = self.player(id).await?;
        check_playability(&player)?;

        let hls = match player
            .pointer("/streamingData/hlsManifestUrl")
            .and_then(Value::as_str)
        {
            Some(url) => match self.fetch_text(url).await {
                Ok(text) => Some(parse_hls_master(&text)),
                Err(err) => {
                    tracing::warn!(
                        "visionOS HLS manifest for {id} unusable ({err}); using adaptive formats"
                    );
                    None
                }
            },
            None => None,
        };

        let media = build_media(id, &player, hls)?;
        let is_live = player
            .pointer("/videoDetails/isLive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !is_live {
            self.remember(id.as_str(), &media);
        }
        Ok(media)
    }
}

/// The `/player` request body for the `visionOS` client.
pub fn player_request_body(video_id: &str, visitor_data: Option<&str>) -> Value {
    let mut client = json!({
        "clientName": CLIENT_NAME,
        "clientVersion": CLIENT_VERSION,
        "deviceMake": DEVICE_MAKE,
        "deviceModel": DEVICE_MODEL,
        "osName": OS_NAME,
        "osVersion": OS_VERSION,
        "userAgent": VISIONOS_USER_AGENT,
        "hl": "en",
        "gl": "US",
    });
    if let (Some(v), Some(obj)) = (visitor_data, client.as_object_mut()) {
        obj.insert("visitorData".to_owned(), Value::String(v.to_owned()));
    }
    json!({
        "context": { "client": client },
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    })
}

/// Fails unless `playabilityStatus.status` is `OK`, carrying `YouTube`'s reason.
fn check_playability(player: &Value) -> Result<()> {
    let status = player
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    if status == "OK" {
        return Ok(());
    }
    let reason = player
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .or_else(|| {
            player
                .pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer/reason/simpleText")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            player
                .pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer/subreason/simpleText")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            player
                .pointer("/playabilityStatus/errorScreen/playerErrorMessageRenderer/subreason/runs/0/text")
                .and_then(Value::as_str)
        })
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("no reason given");
    Err(CoreError::Extractor(format!(
        "visionOS player: {status}: {reason}"
    )))
}

/// Streams found in an HLS master playlist.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HlsMaster {
    pub video: Vec<VideoStream>,
    pub audio: Vec<AudioStream>,
}

struct HlsAudioMedia {
    group: String,
    stream: AudioStream,
    default: bool,
}

fn parse_hls_audio_media(attrs: &HashMap<String, String>) -> Option<HlsAudioMedia> {
    if attrs.get("TYPE").map(String::as_str) != Some("AUDIO") {
        return None;
    }
    let uri = attrs.get("URI").filter(|u| is_http(u))?;
    let group = attrs.get("GROUP-ID").cloned().unwrap_or_default();
    let format_id = itag_of(uri).unwrap_or_else(|| group.clone());
    Some(HlsAudioMedia {
        default: attrs.get("DEFAULT").map(String::as_str) == Some("YES"),
        stream: AudioStream {
            url: uri.clone(),
            codec: "mp4a.40.2".to_owned(),
            bitrate_kbps: hls_audio_kbps(&format_id),
            language: attrs.get("LANGUAGE").cloned(),
            ext: "mp4".to_owned(),
            format_id,
        },
        group,
    })
}

fn parse_hls_video_variant(
    attrs: &HashMap<String, String>,
    url: &str,
    groups_with_uri: &HashSet<&str>,
) -> Option<VideoStream> {
    let (width, height) = attrs
        .get("RESOLUTION")
        .and_then(|r| r.split_once('x'))
        .map_or((None, 0), |(w, h)| (w.parse().ok(), h.parse().unwrap_or(0)));
    if height == 0 {
        return None;
    }
    let codecs = attrs.get("CODECS").map(String::as_str).unwrap_or_default();
    let vcodec = codecs
        .split(',')
        .map(str::trim)
        .find(|c| {
            !c.starts_with("mp4a")
                && !c.starts_with("opus")
                && !c.starts_with("ac-3")
                && !c.starts_with("ec-3")
        })
        .unwrap_or("avc1")
        .to_owned();
    let separate_audio = attrs
        .get("AUDIO")
        .is_some_and(|g| groups_with_uri.contains(g.as_str()));
    Some(VideoStream {
        url: url.to_owned(),
        height,
        width,
        fps: attrs
            .get("FRAME-RATE")
            .and_then(|f| f.parse::<f64>().ok())
            .filter(|f| f.is_finite() && *f > 0.0)
            .map(|f| f.round() as u32),
        codec: vcodec,
        bitrate_kbps: attrs
            .get("AVERAGE-BANDWIDTH")
            .or_else(|| attrs.get("BANDWIDTH"))
            .and_then(|b| b.parse::<u64>().ok())
            .map(|b| (b / 1000) as u32),
        has_audio: !separate_audio && codecs.contains("mp4a"),
        ext: "mp4".to_owned(),
        format_id: itag_of(url).unwrap_or_default(),
    })
}

/// Parses an HLS master playlist into video variants and separate audio renditions.
///
/// A variant that names an `AUDIO` group plays its audio from that group's rendition, so it
/// is video-only here; one without (pre-merged, like the web Safari formats) carries audio.
pub fn parse_hls_master(text: &str) -> HlsMaster {
    let mut medias: Vec<HlsAudioMedia> = Vec::new();
    let mut variants: Vec<(HashMap<String, String>, String)> = Vec::new();
    let mut pending: Option<HashMap<String, String>> = None;

    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            if let Some(media) = parse_hls_audio_media(&parse_attributes(rest)) {
                medias.push(media);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending = Some(parse_attributes(rest));
        } else if !line.starts_with('#')
            && let Some(attrs) = pending.take()
            && is_http(line)
        {
            variants.push((attrs, line.to_owned()));
        }
    }

    let groups_with_uri: HashSet<&str> = medias.iter().map(|m| m.group.as_str()).collect();
    let video = variants
        .iter()
        .filter_map(|(attrs, url)| parse_hls_video_variant(attrs, url, &groups_with_uri))
        .collect();

    // Dubbed videos list one rendition per language; keep the default one(s) so the
    // original track is what plays.
    let any_default = medias.iter().any(|m| m.default);
    let mut seen_urls = HashSet::new();
    let audio: Vec<AudioStream> = medias
        .into_iter()
        .filter(|m| !any_default || m.default)
        .map(|m| m.stream)
        .filter(|s| seen_urls.insert(s.url.clone()))
        .collect();

    HlsMaster { video, audio }
}

/// Splits `KEY=VALUE,KEY="quoted, value"` attribute lists.
fn parse_attributes(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = s;
    while !rest.is_empty() {
        let Some((key, after)) = rest.split_once('=') else {
            break;
        };
        let (value, remaining) = if let Some(quoted) = after.strip_prefix('"') {
            match quoted.split_once('"') {
                Some((v, r)) => (v, r.strip_prefix(',').unwrap_or(r)),
                None => (quoted, ""),
            }
        } else {
            match after.split_once(',') {
                Some((v, r)) => (v, r),
                None => (after, ""),
            }
        };
        out.insert(key.trim().to_owned(), value.to_owned());
        rest = remaining;
    }
    out
}

/// The `itag` in a googlevideo URL (`/itag/234/` or `itag=234`).
fn itag_of(url: &str) -> Option<String> {
    let after = url
        .split_once("/itag/")
        .map(|(_, r)| r)
        .or_else(|| url.split_once("itag=").map(|(_, r)| r))?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

/// HLS audio renditions carry no bitrate; `YouTube`'s itags have fixed ones.
fn hls_audio_kbps(itag: &str) -> Option<u32> {
    match itag {
        "234" => Some(128), // AAC-LC, the same audio as itag 140
        "233" => Some(48),  // HE-AAC
        _ => None,
    }
}

fn is_http(s: &str) -> bool {
    s.starts_with("https://") || s.starts_with("http://")
}

/// Builds [`ResolvedMedia`] from a `/player` response and, when it had one, its HLS master.
pub fn build_media(id: &VideoId, player: &Value, hls: Option<HlsMaster>) -> Result<ResolvedMedia> {
    let details = player.get("videoDetails").unwrap_or(&Value::Null);
    let title = details
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| id.as_str())
        .to_owned();
    let channel_name = details
        .get("author")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Unknown Channel")
        .to_owned();
    let is_live = details
        .get("isLive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let duration_secs = if is_live {
        None
    } else {
        details
            .get("lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|d| *d > 0.0)
    };
    let thumbnail_url = details
        .pointer("/thumbnail/thumbnails")
        .and_then(best_thumbnail_url);

    let (mut video_streams, mut audio_streams) = match hls {
        Some(h) if !h.video.is_empty() => (h.video, h.audio),
        _ => (Vec::new(), Vec::new()),
    };
    // Video variants with separate audio need an audio rendition to pair with.
    let needs_audio = !video_streams.is_empty()
        && video_streams.iter().all(|v| !v.has_audio)
        && audio_streams.is_empty();
    if video_streams.is_empty() || needs_audio {
        let (v, a) = adaptive_streams(player);
        if video_streams.is_empty() {
            video_streams = v;
        }
        audio_streams.extend(a);
    }

    if video_streams.is_empty() && audio_streams.is_empty() {
        return Err(CoreError::Extractor(format!(
            "visionOS player returned no playable streams for {id}"
        )));
    }

    let description = details
        .get("shortDescription")
        .and_then(Value::as_str)
        .unwrap_or_default();

    Ok(ResolvedMedia {
        video_id: id.clone(),
        title,
        channel_name,
        duration_secs,
        thumbnail_url,
        video_streams,
        audio_streams,
        subtitles: parse_caption_tracks(player),
        chapters: parse_description_chapters(description, duration_secs),
        http_headers: vec![("User-Agent".to_owned(), VISIONOS_USER_AGENT.to_owned())],
    })
}

/// `streamingData.adaptiveFormats` with a plain `url` (ciphered ones are skipped).
fn adaptive_streams(player: &Value) -> (Vec<VideoStream>, Vec<AudioStream>) {
    let mut video = Vec::new();
    let mut audio = Vec::new();
    let Some(formats) = player
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
    else {
        return (video, audio);
    };
    for f in formats {
        let Some(url) = f.get("url").and_then(Value::as_str).filter(|u| is_http(u)) else {
            continue;
        };
        if f.get("drmFamilies").is_some() {
            continue;
        }
        let mime = f
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let (kind, codec) = split_mime(mime);
        let itag = f
            .get("itag")
            .and_then(Value::as_u64)
            .map(|i| i.to_string())
            .unwrap_or_default();
        let kbps = f
            .get("averageBitrate")
            .or_else(|| f.get("bitrate"))
            .and_then(Value::as_u64)
            .map(|b| (b / 1000) as u32);
        let ext = if mime.contains("webm") { "webm" } else { "mp4" }.to_owned();
        match kind {
            "video" => {
                let height = f.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                if height == 0 {
                    continue;
                }
                video.push(VideoStream {
                    url: url.to_owned(),
                    height,
                    width: f.get("width").and_then(Value::as_u64).map(|w| w as u32),
                    fps: f.get("fps").and_then(Value::as_u64).map(|x| x as u32),
                    codec,
                    bitrate_kbps: kbps,
                    has_audio: false,
                    ext,
                    format_id: itag,
                });
            }
            "audio" => {
                // Dubbed tracks: keep the original (or default) one only.
                if let Some(track) = f.get("audioTrack")
                    && track.get("audioIsDefault").and_then(Value::as_bool) == Some(false)
                {
                    continue;
                }
                audio.push(AudioStream {
                    url: url.to_owned(),
                    codec,
                    bitrate_kbps: kbps,
                    language: None,
                    ext,
                    format_id: itag,
                });
            }
            _ => {}
        }
    }
    (video, audio)
}

/// `video/mp4; codecs="avc1.640028"` → (`video`, `avc1.640028`).
fn split_mime(mime: &str) -> (&str, String) {
    let kind = mime.split('/').next().unwrap_or_default();
    let codec = mime
        .split_once("codecs=\"")
        .and_then(|(_, r)| r.split('"').next())
        .and_then(|c| c.split(',').next())
        .unwrap_or_default()
        .trim()
        .to_owned();
    (kind, codec)
}

/// `captions.playerCaptionsTracklistRenderer.captionTracks`, as `WebVTT` URLs.
fn parse_caption_tracks(player: &Value) -> Vec<SubtitleTrack> {
    let Some(tracks) = player
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out: Vec<SubtitleTrack> = tracks
        .iter()
        .filter_map(|t| {
            let base = t
                .get("baseUrl")
                .and_then(Value::as_str)
                .filter(|u| is_http(u))?;
            let language_code = t.get("languageCode").and_then(Value::as_str)?.to_owned();
            let label = t
                .pointer("/name/simpleText")
                .or_else(|| t.pointer("/name/runs/0/text"))
                .and_then(Value::as_str)
                .map_or_else(|| language_code.clone(), ToOwned::to_owned);
            let url = if base.contains("fmt=") {
                base.to_owned()
            } else {
                format!("{base}&fmt=vtt")
            };
            Some(SubtitleTrack {
                language_code,
                label,
                url,
                is_auto_generated: t.get("kind").and_then(Value::as_str) == Some("asr"),
                ext: "vtt".to_owned(),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.is_auto_generated
            .cmp(&b.is_auto_generated)
            .then_with(|| a.language_code.cmp(&b.language_code))
    });
    out
}

/// Chapters from description timestamps, by `YouTube`'s own rule: the list starts at 0:00
/// and has at least three entries.
pub fn parse_description_chapters(description: &str, duration: Option<f64>) -> Vec<Chapter> {
    let mut points: Vec<(f64, String)> = Vec::new();
    for line in description.lines() {
        let line = line.trim();
        let Some((secs, rest)) = leading_timestamp(line) else {
            continue;
        };
        let title = rest
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '|' | ')' | ']')
            })
            .trim()
            .to_owned();
        if title.is_empty() {
            continue;
        }
        if duration.is_some_and(|dur| secs >= dur) {
            continue;
        }
        if points.last().is_some_and(|(prev, _)| secs <= *prev) {
            continue;
        }
        points.push((secs, title));
    }
    if points.len() < 3 || points.first().is_none_or(|(s, _)| *s != 0.0) {
        return Vec::new();
    }
    let mut chapters = Vec::with_capacity(points.len());
    for (i, (start, title)) in points.iter().enumerate() {
        let end = points.get(i + 1).map(|(s, _)| *s).or(duration);
        chapters.push(Chapter {
            title: title.clone(),
            start_secs: *start,
            end_secs: end.filter(|e| e > start),
        });
    }
    chapters
}

/// `1:02:03 Title` / `(4:05) Title` / `[0:00] Title` → (seconds, rest of line).
fn leading_timestamp(line: &str) -> Option<(f64, &str)> {
    let s = line.trim_start_matches(['(', '[']);
    let end = s
        .find(|c: char| !(c.is_ascii_digit() || c == ':'))
        .unwrap_or(s.len());
    let stamp = &s[..end];
    let parts: Vec<&str> = stamp.split(':').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let mut secs = 0u64;
    for (i, p) in parts.iter().enumerate() {
        let n: u64 = p.parse().ok()?;
        if i > 0 && (p.len() != 2 || n >= 60) {
            return None;
        }
        secs = secs.checked_mul(60)?.checked_add(n)?;
    }
    Some((secs as f64, &s[end..]))
}

/// Tries a fast primary resolver, falling back to another (`yt-dlp`) when it fails.
pub struct LayeredResolver {
    primary: Option<Arc<dyn StreamResolver>>,
    fallback: Arc<dyn StreamResolver>,
}

impl LayeredResolver {
    /// `primary` is skipped when `RUTUBE_DISABLE_NATIVE_RESOLVER=1` is set (debugging).
    pub fn new(primary: Arc<dyn StreamResolver>, fallback: Arc<dyn StreamResolver>) -> Self {
        let disabled = rutube_core::env_flag_enabled("RUTUBE_DISABLE_NATIVE_RESOLVER");
        Self {
            primary: (!disabled).then_some(primary),
            fallback,
        }
    }
}

/// Formats a user-facing error from `VisionOsResolver`'s playability failure when `yt-dlp`
/// also fails with a generic "no playable streams" error.
fn format_primary_playability_error(primary_err: &CoreError) -> Option<CoreError> {
    let CoreError::Extractor(msg) = primary_err else {
        return None;
    };
    let rest = msg.strip_prefix("visionOS player: ")?;
    let (status, reason) = rest.split_once(": ")?;
    let reason = reason.trim();
    if reason.is_empty() || reason == "no reason given" {
        return None;
    }
    let lower = reason.to_ascii_lowercase();
    let needs_cookies = status == "LOGIN_REQUIRED"
        || lower.contains("members-only")
        || lower.contains("sign in")
        || lower.contains("confirm your age");
    let formatted = if needs_cookies {
        format!("{reason} (Load cookies.txt in Settings if your account has access.)")
    } else {
        reason.to_owned()
    };
    Some(CoreError::Extractor(formatted))
}

#[async_trait]
impl StreamResolver for LayeredResolver {
    async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia> {
        let mut primary_err = None;
        if let Some(primary) = &self.primary {
            match primary.resolve(id).await {
                Ok(media) => {
                    tracing::debug!("Resolved {id} natively (visionOS)");
                    return Ok(media);
                }
                Err(err) => {
                    tracing::info!("Native resolve of {id} failed ({err}); falling back to yt-dlp");
                    primary_err = Some(err);
                }
            }
        }
        match self.fallback.resolve(id).await {
            Ok(media) => Ok(media),
            Err(fallback_err) => {
                let fallback_is_generic = matches!(
                    &fallback_err,
                    CoreError::Extractor(msg)
                        if msg.starts_with("no playable streams found in yt-dlp output")
                );
                if fallback_is_generic
                    && let Some(ref primary) = primary_err
                    && let Some(clear_err) = format_primary_playability_error(primary)
                {
                    return Err(clear_err);
                }
                Err(fallback_err)
            }
        }
    }

    async fn download(
        &self,
        id: &VideoId,
        mode: rutube_core::DownloadMode,
        output_dir: &std::path::Path,
        on_progress: rutube_core::DownloadProgressCallback,
    ) -> Result<std::path::PathBuf> {
        self.fallback
            .download(id, mode, output_dir, on_progress)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rutube_core::StreamQuality;

    const MASTER: &str = r#"#EXTM3U
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:URI="https://manifest.googlevideo.com/api/manifest/hls_playlist/id/x/itag/233/playlist/index.m3u8",TYPE=AUDIO,GROUP-ID="233",NAME="Default",DEFAULT=YES,AUTOSELECT=YES
#EXT-X-MEDIA:URI="https://manifest.googlevideo.com/api/manifest/hls_playlist/id/x/itag/234/playlist/index.m3u8",TYPE=AUDIO,GROUP-ID="234",NAME="Default",DEFAULT=YES,AUTOSELECT=YES
#EXT-X-STREAM-INF:BANDWIDTH=300000,CODECS="avc1.4D400C,mp4a.40.5",RESOLUTION=256x144,FRAME-RATE=30,VIDEO-RANGE=SDR,AUDIO="233",CLOSED-CAPTIONS=NONE
https://manifest.googlevideo.com/api/manifest/hls_playlist/id/x/itag/229/playlist/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4500000,CODECS="avc1.640028,mp4a.40.2",RESOLUTION=1920x1080,FRAME-RATE=60,VIDEO-RANGE=SDR,AUDIO="234",CLOSED-CAPTIONS=NONE
https://manifest.googlevideo.com/api/manifest/hls_playlist/id/x/itag/299/playlist/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=1200000,CODECS="avc1.4D401F,mp4a.40.2",RESOLUTION=1280x720,FRAME-RATE=30
https://manifest.googlevideo.com/api/manifest/hls_playlist/id/x/itag/95/playlist/index.m3u8
"#;

    fn vid() -> VideoId {
        VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn parses_hls_master_variants_and_audio_groups() {
        let m = parse_hls_master(MASTER);
        assert_eq!(m.video.len(), 3);
        assert_eq!(m.audio.len(), 2);

        let v1080 = m
            .video
            .iter()
            .find(|v| v.height == 1080)
            .unwrap_or_else(|| panic!("1080"));
        assert_eq!(v1080.format_id, "299");
        assert_eq!(v1080.fps, Some(60));
        assert_eq!(v1080.width, Some(1920));
        assert_eq!(v1080.codec, "avc1.640028");
        assert_eq!(v1080.bitrate_kbps, Some(4500));
        assert!(
            !v1080.has_audio,
            "variant with an AUDIO group is video-only"
        );

        let muxed = m
            .video
            .iter()
            .find(|v| v.height == 720)
            .unwrap_or_else(|| panic!("720"));
        assert!(
            muxed.has_audio,
            "variant without an AUDIO group carries audio"
        );

        let a234 = m
            .audio
            .iter()
            .find(|a| a.format_id == "234")
            .unwrap_or_else(|| panic!("234"));
        assert_eq!(a234.bitrate_kbps, Some(128));
    }

    #[test]
    fn hls_media_keeps_default_renditions_of_dubbed_videos() {
        let text = r#"#EXTM3U
#EXT-X-MEDIA:URI="https://m.googlevideo.com/itag/234/es",TYPE=AUDIO,GROUP-ID="234",LANGUAGE="es",DEFAULT=NO
#EXT-X-MEDIA:URI="https://m.googlevideo.com/itag/234/en",TYPE=AUDIO,GROUP-ID="234",LANGUAGE="en",DEFAULT=YES
"#;
        let m = parse_hls_master(text);
        assert_eq!(m.audio.len(), 1);
        assert_eq!(m.audio[0].language.as_deref(), Some("en"));
    }

    #[test]
    fn builds_media_preferring_hls_and_selects_1080_with_aac() {
        let player = json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {
                "title": "Test video",
                "author": "Channel",
                "lengthSeconds": "212",
                "isLive": false,
                "shortDescription": "Chapters\n0:00 Intro\n1:05 - Verse\n2:30 Outro\n",
                "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/x/hq.jpg", "width": 480, "height": 360}]}
            },
            "streamingData": {
                "hlsManifestUrl": "https://manifest.googlevideo.com/master.m3u8",
                "adaptiveFormats": [
                    {"itag": 137, "url": "https://rr.googlevideo.com/videoplayback?itag=137", "mimeType": "video/mp4; codecs=\"avc1.640028\"", "height": 2160, "width": 3840}
                ]
            },
            "captions": {"playerCaptionsTracklistRenderer": {"captionTracks": [
                {"baseUrl": "https://www.youtube.com/api/timedtext?v=x&lang=en", "languageCode": "en", "name": {"runs": [{"text": "English"}]}, "kind": "asr"}
            ]}}
        });
        let media = build_media(&vid(), &player, Some(parse_hls_master(MASTER)))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(media.title, "Test video");
        assert_eq!(media.duration_secs, Some(212.0));
        // HLS present: the progressive 2160p (cut off at 1 MiB on some networks) is not used.
        assert!(
            media
                .video_streams
                .iter()
                .all(|v| v.url.contains("hls_playlist"))
        );

        let (v, a) = media
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("streams"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("299"));
        assert_eq!(a.map(|s| s.format_id.as_str()), Some("234"));

        assert_eq!(media.subtitles.len(), 1);
        assert!(media.subtitles[0].url.ends_with("&fmt=vtt"));
        assert!(media.subtitles[0].is_auto_generated);

        assert_eq!(media.chapters.len(), 3);
        assert_eq!(media.chapters[1].title, "Verse");
        assert_eq!(media.chapters[1].start_secs, 65.0);
        assert_eq!(media.chapters[2].end_secs, Some(212.0));
        assert_eq!(media.http_headers[0].1, VISIONOS_USER_AGENT);
    }

    #[test]
    fn falls_back_to_adaptive_formats_without_hls() {
        let player = json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"title": "t", "author": "a", "lengthSeconds": "10"},
            "streamingData": {"adaptiveFormats": [
                {"itag": 136, "url": "https://rr.googlevideo.com/videoplayback?itag=136", "mimeType": "video/mp4; codecs=\"avc1.4d401f\"", "height": 720, "width": 1280, "fps": 30, "bitrate": 1_500_000},
                {"itag": 140, "url": "https://rr.googlevideo.com/videoplayback?itag=140", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "averageBitrate": 129_000},
                {"itag": 251, "signatureCipher": "s=abc&url=https://x", "mimeType": "audio/webm; codecs=\"opus\""}
            ]}
        });
        let media = build_media(&vid(), &player, None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(media.video_streams.len(), 1);
        assert_eq!(media.audio_streams.len(), 1, "ciphered format skipped");
        assert_eq!(media.audio_streams[0].bitrate_kbps, Some(129));
    }

    #[test]
    fn unplayable_status_is_an_error_with_reason() {
        let player = json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"}});
        let err = check_playability(&player)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("LOGIN_REQUIRED"));
        assert!(err.contains("confirm your age"));
    }

    #[test]
    fn request_body_carries_visionos_client_and_visitor() {
        let body = player_request_body("dQw4w9WgXcQ", Some("CgtWSVM"));
        assert_eq!(body["context"]["client"]["clientName"], "VISIONOS");
        assert_eq!(body["context"]["client"]["visitorData"], "CgtWSVM");
        assert_eq!(body["videoId"], "dQw4w9WgXcQ");
        assert_eq!(body["contentCheckOk"], true);
    }

    #[test]
    fn description_chapters_need_zero_start_and_three_entries() {
        assert_eq!(
            parse_description_chapters("1:00 a\n2:00 b\n3:00 c", None),
            Vec::new()
        );
        assert_eq!(
            parse_description_chapters("0:00 a\n2:00 b", None),
            Vec::new()
        );
        let c = parse_description_chapters(
            "(0:00) a\n[1:02:03] b\n1:10:00 c\nnot 12:3 x",
            Some(5000.0),
        );
        assert_eq!(c.len(), 3);
        assert_eq!(c[1].start_secs, 3723.0);
        assert_eq!(c[2].end_secs, Some(5000.0));
    }

    struct Fixed(std::result::Result<&'static str, &'static str>);

    #[async_trait]
    impl StreamResolver for Fixed {
        async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia> {
            match self.0 {
                Ok(title) => Ok(ResolvedMedia {
                    video_id: id.clone(),
                    title: title.to_owned(),
                    channel_name: String::new(),
                    duration_secs: None,
                    thumbnail_url: None,
                    video_streams: Vec::new(),
                    audio_streams: Vec::new(),
                    subtitles: Vec::new(),
                    chapters: Vec::new(),
                    http_headers: Vec::new(),
                }),
                Err(msg) => Err(CoreError::Extractor(msg.to_owned())),
            }
        }
    }

    #[test]
    fn hls_media_deduplicates_non_adjacent_audio_urls() {
        let text = r#"#EXTM3U
#EXT-X-MEDIA:URI="https://m.googlevideo.com/itag/234/a",TYPE=AUDIO,GROUP-ID="234",DEFAULT=YES
#EXT-X-MEDIA:URI="https://m.googlevideo.com/itag/233/b",TYPE=AUDIO,GROUP-ID="233",DEFAULT=YES
#EXT-X-MEDIA:URI="https://m.googlevideo.com/itag/234/a",TYPE=AUDIO,GROUP-ID="234b",DEFAULT=YES
"#;
        let m = parse_hls_master(text);
        assert_eq!(m.audio.len(), 2);
        assert_eq!(m.audio[0].url, "https://m.googlevideo.com/itag/234/a");
        assert_eq!(m.audio[1].url, "https://m.googlevideo.com/itag/233/b");
    }

    #[test]
    fn description_chapters_ignore_overflow_and_past_duration_timestamps() {
        let desc = "0:00 Intro\n1:00 Main\n2:00 Outro\n12:00 PM livestream\n9999999999999999999:00 Big ID\n";
        let chapters = parse_description_chapters(desc, Some(180.0));
        assert_eq!(chapters.len(), 3);
        assert_eq!(chapters[2].title, "Outro");
        assert_eq!(chapters[2].end_secs, Some(180.0));
    }

    #[tokio::test]
    async fn visionos_resolver_caches_vod_skips_live_cache_and_tracks_visitor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let server = tokio::spawn(async move {
            for _ in 0..3 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let is_live_vid = req.contains("live1234567");
                hits_srv.fetch_add(1, Ordering::SeqCst);

                let body = json!({
                    "responseContext": {"visitorData": "CgtWT19URVNU"},
                    "playabilityStatus": {"status": "OK"},
                    "videoDetails": {
                        "title": if is_live_vid { "Live Stream" } else { "VOD Video" },
                        "author": "Tester",
                        "lengthSeconds": if is_live_vid { "0" } else { "120" },
                        "isLive": is_live_vid
                    },
                    "streamingData": {
                        "adaptiveFormats": [
                            {"itag": 136, "url": "https://rr.googlevideo.com/videoplayback?itag=136", "mimeType": "video/mp4; codecs=\"avc1.4d401f\"", "height": 720, "width": 1280},
                            {"itag": 140, "url": "https://rr.googlevideo.com/videoplayback?itag=140", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "averageBitrate": 128_000}
                        ]
                    }
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let resolver = VisionOsResolver::new().with_player_url(format!("http://{addr}/player"));
        let vod_id = vid();
        let first = resolver
            .resolve(&vod_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let second = resolver
            .resolve(&vod_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(first.title, "VOD Video");
        assert_eq!(second.title, "VOD Video");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "second VOD resolve should hit cache"
        );
        assert_eq!(
            resolver.visitor_data.read().as_deref(),
            Some("CgtWT19URVNU")
        );

        let live_id = VideoId::parse("live1234567").unwrap_or_else(|e| panic!("{e}"));
        let _ = resolver
            .resolve(&live_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let _ = resolver
            .resolve(&live_id)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            3,
            "live streams should not be cached for 1 hour"
        );
        server.abort();
    }

    #[tokio::test]
    async fn layered_resolver_falls_back_when_primary_fails() {
        let layered = LayeredResolver {
            primary: Some(Arc::new(Fixed(Err("blocked")))),
            fallback: Arc::new(Fixed(Ok("from yt-dlp"))),
        };
        let media = layered
            .resolve(&vid())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(media.title, "from yt-dlp");

        let layered = LayeredResolver {
            primary: Some(Arc::new(Fixed(Ok("native")))),
            fallback: Arc::new(Fixed(Err("unused"))),
        };
        let media = layered
            .resolve(&vid())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(media.title, "native");

        let members_only = LayeredResolver {
            primary: Some(Arc::new(Fixed(Err(
                "visionOS player: UNPLAYABLE: Join this channel to get access to members-only content.",
            )))),
            fallback: Arc::new(Fixed(Err(
                "no playable streams found in yt-dlp output for bpYRN289LD8",
            ))),
        };
        let err = members_only
            .resolve(&vid())
            .await
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("members-only content"), "got: {err}");
        assert!(err.contains("cookies.txt"), "got: {err}");
    }
}
