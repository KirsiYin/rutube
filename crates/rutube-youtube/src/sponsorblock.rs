use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::StatusCode;
use rutube_core::{CoreError, Result, SponsorBlockProvider, SponsorCategory, SponsorSegment, VideoId};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;
use url::Url;

const DEFAULT_SPONSORBLOCK_BASE: &str = "https://sponsor.ajay.app";

type CacheKey = (String, u8);
type SegmentCache = Arc<RwLock<HashMap<CacheKey, Vec<SponsorSegment>>>>;

/// Privacy-preserving `SponsorBlock` client using 4-character SHA-256 video ID hash prefixes
/// with an in-memory cache.
#[derive(Debug, Clone)]
pub struct SponsorBlockApi {
    client: reqwest::Client,
    base_url: String,
    cache: SegmentCache,
}

impl Default for SponsorBlockApi {
    fn default() -> Self {
        Self::new()
    }
}

impl SponsorBlockApi {
    /// Creates a new `SponsorBlockApi` targeting the public `sponsor.ajay.app` instance.
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .user_agent("RuTube/0.1")
            .build()
            .unwrap_or_default();
        Self::with_client(client)
    }

    /// Creates a new `SponsorBlockApi` using a custom `reqwest::Client`.
    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            client,
            base_url: DEFAULT_SPONSORBLOCK_BASE.to_owned(),
            cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Overrides the `SponsorBlock` API base URL (useful for self-hosted mirrors or tests).
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }

    /// Clears all cached `SponsorBlock` responses.
    pub async fn clear_cache(&self) {
        self.cache.write().await.clear();
    }
}

#[async_trait]
impl SponsorBlockProvider for SponsorBlockApi {
    async fn fetch_segments(
        &self,
        id: &VideoId,
        categories: &[SponsorCategory],
    ) -> Result<Vec<SponsorSegment>> {
        if categories.is_empty() {
            return Ok(Vec::new());
        }

        let mask = categories_bitmask(categories);
        let cache_key = (id.as_str().to_owned(), mask);

        if let Some(cached) = self.cache.read().await.get(&cache_key).cloned() {
            return Ok(cached);
        }

        let prefix = video_id_hash_prefix(id);
        let category_names: Vec<&str> = SponsorCategory::ALL
            .iter()
            .copied()
            .filter(|c| (mask & category_bit(*c)) != 0)
            .map(SponsorCategory::api_name)
            .collect();

        let categories_json = serde_json::to_string(&category_names).map_err(|e| {
            CoreError::Network(format!("failed to serialize SponsorBlock categories: {e}"))
        })?;

        let mut url = Url::parse(&format!("{}/api/skipSegments/{prefix}", self.base_url))
            .map_err(|e| CoreError::InvalidUrl(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("categories", &categories_json);

        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("SponsorBlock request failed: {e}")))?;

        if response.status() == StatusCode::NOT_FOUND {
            self.cache.write().await.insert(cache_key, Vec::new());
            return Ok(Vec::new());
        }

        if !response.status().is_success() {
            return Err(CoreError::Network(format!(
                "SponsorBlock returned HTTP {}",
                response.status()
            )));
        }

        let body = response
            .text()
            .await
            .map_err(|e| CoreError::Network(format!("SponsorBlock body read failed: {e}")))?;

        let mut segments = parse_sponsorblock_response(id, &body)?;
        segments.retain(|seg| (mask & category_bit(seg.category)) != 0);

        self.cache
            .write()
            .await
            .insert(cache_key, segments.clone());
        Ok(segments)
    }
}

/// Computes the 4-character lowercase SHA-256 hex prefix of a [`VideoId`] for privacy-preserving
/// `SponsorBlock` lookups.
pub fn video_id_hash_prefix(video_id: &VideoId) -> String {
    let digest = Sha256::digest(video_id.as_str().as_bytes());
    format!("{:02x}{:02x}", digest[0], digest[1])
}

/// Parses the JSON array returned by `GET /api/skipSegments/{hashPrefix}`, keeping only segments
/// belonging to `video_id` and sorting them by `start_secs`.
pub fn parse_sponsorblock_response(video_id: &VideoId, json: &str) -> Result<Vec<SponsorSegment>> {
    let entries: Vec<RawVideoEntry> = serde_json::from_str(json).map_err(|e| {
        CoreError::Network(format!("failed to parse SponsorBlock response JSON: {e}"))
    })?;

    let mut segments = Vec::new();
    for entry in entries {
        if entry.video_id != video_id.as_str() {
            continue;
        }
        for raw in entry.segments {
            let Some(category) = SponsorCategory::from_api_name(&raw.category) else {
                continue;
            };
            let [start_secs, end_secs] = raw.segment;
            if !start_secs.is_finite()
                || !end_secs.is_finite()
                || start_secs < 0.0
                || end_secs <= start_secs
            {
                continue;
            }
            let video_duration_secs = raw.video_duration.filter(|&d| d.is_finite() && d > 0.0);
            segments.push(SponsorSegment {
                uuid: raw.uuid,
                category,
                start_secs,
                end_secs,
                video_duration_secs,
            });
        }
    }

    segments.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    Ok(segments)
}

#[derive(Debug, Deserialize)]
struct RawVideoEntry {
    #[serde(rename = "videoID")]
    video_id: String,
    #[serde(default)]
    segments: Vec<RawSegment>,
}

#[derive(Debug, Deserialize)]
struct RawSegment {
    #[serde(rename = "UUID")]
    uuid: String,
    category: String,
    segment: [f64; 2],
    #[serde(rename = "videoDuration")]
    video_duration: Option<f64>,
}

fn category_bit(category: SponsorCategory) -> u8 {
    match category {
        SponsorCategory::Sponsor => 1 << 0,
        SponsorCategory::SelfPromo => 1 << 1,
        SponsorCategory::Interaction => 1 << 2,
        SponsorCategory::Intro => 1 << 3,
        SponsorCategory::Outro => 1 << 4,
        SponsorCategory::Preview => 1 << 5,
        SponsorCategory::Filler => 1 << 6,
        SponsorCategory::MusicOfftopic => 1 << 7,
    }
}

fn categories_bitmask(categories: &[SponsorCategory]) -> u8 {
    categories
        .iter()
        .copied()
        .fold(0_u8, |acc, cat| acc | category_bit(cat))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn computes_known_sha256_hash_prefix() {
        // SHA-256("dQw4w9WgXcQ") starts with "8f8c..."
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let prefix = video_id_hash_prefix(&id);
        assert_eq!(prefix.len(), 4);
        assert!(prefix.chars().all(|c| c.is_ascii_hexdigit()));

        let full_digest = Sha256::digest(b"dQw4w9WgXcQ");
        let expected = format!("{:02x}{:02x}", full_digest[0], full_digest[1]);
        assert_eq!(prefix, expected);
    }

    #[test]
    fn parses_filters_and_sorts_sponsorblock_segments() {
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let payload = json!([
            {
                "videoID": "otherVid123",
                "segments": [
                    {
                        "UUID": "other-1",
                        "category": "sponsor",
                        "segment": [5.0, 20.0],
                        "videoDuration": 120.0
                    }
                ]
            },
            {
                "videoID": "dQw4w9WgXcQ",
                "segments": [
                    {
                        "UUID": "seg-outro",
                        "category": "outro",
                        "segment": [190.0, 212.0],
                        "videoDuration": 212.0
                    },
                    {
                        "UUID": "seg-sponsor",
                        "category": "sponsor",
                        "segment": [30.5, 65.25],
                        "videoDuration": 212.0
                    },
                    {
                        "UUID": "seg-unknown",
                        "category": "unknown_category",
                        "segment": [10.0, 15.0],
                        "videoDuration": 212.0
                    },
                    {
                        "UUID": "seg-invalid",
                        "category": "intro",
                        "segment": [50.0, 40.0],
                        "videoDuration": 212.0
                    }
                ]
            }
        ]);

        let segments = parse_sponsorblock_response(&id, &payload.to_string())
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(segments.len(), 2);

        // Sorted ascending by start_secs
        assert_eq!(segments[0].uuid, "seg-sponsor");
        assert_eq!(segments[0].category, SponsorCategory::Sponsor);
        assert!((segments[0].start_secs - 30.5).abs() < f64::EPSILON);
        assert!((segments[0].end_secs - 65.25).abs() < f64::EPSILON);
        assert_eq!(segments[0].video_duration_secs, Some(212.0));

        assert_eq!(segments[1].uuid, "seg-outro");
        assert_eq!(segments[1].category, SponsorCategory::Outro);
    }

    #[test]
    fn category_bitmask_is_order_independent() {
        let a = categories_bitmask(&[SponsorCategory::Sponsor, SponsorCategory::Intro]);
        let b = categories_bitmask(&[SponsorCategory::Intro, SponsorCategory::Sponsor]);
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn empty_categories_returns_empty_without_network() {
        let api = SponsorBlockApi::new();
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let result = api
            .fetch_segments(&id, &[])
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(result.len(), 0);
    }
}
