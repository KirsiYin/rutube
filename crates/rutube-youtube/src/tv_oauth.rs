use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher as _, Hasher as _};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rutube_core::{CoreError, DeviceLoginChallenge, Result, TvOAuthSession};
use serde_json::{Value, json};
use tracing::{debug, info};

use crate::oauth::{
    build_http_client, clear_keychain_entry, load_keychain_json, save_keychain_json, unix_now,
};

const YOUTUBE_TV_URL: &str = "https://www.youtube.com/tv";
const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";
const TV_DEVICE_CODE_URL: &str = "https://www.youtube.com/o/oauth2/device/code";
const TV_TOKEN_URL: &str = "https://www.youtube.com/o/oauth2/token";
const TV_OAUTH_SCOPE: &str =
    "http://gdata.youtube.com https://www.googleapis.com/auth/youtube-paid-content";
const TV_DEVICE_GRANT_TYPE: &str = "http://oauth.net/grant_type/device/1.0";
const TV_DEVICE_MODEL: &str = "ytlr::";
const DEFAULT_VERIFICATION_URL: &str = "https://www.google.com/device";
const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;
const DEFAULT_EXPIRES_IN_SECS: u64 = 1800;
const MAX_POLL_INTERVAL_SECS: u64 = 15;
const MIN_POLL_TIMEOUT_SECS: u64 = 60;
const APPS_GOOGLEUSERCONTENT_SUFFIX: &str = ".apps.googleusercontent.com";
const TV_KEYCHAIN_SERVICE: &str = "com.rutube.app.tv-oauth";
const TV_KEYCHAIN_ACCOUNT: &str = "youtube_tv_session";

pub(crate) const TV_USER_AGENT: &str = "Mozilla/5.0 (SMART-TV; LINUX; Tizen 6.0) \
    AppleWebKit/538.1 (KHTML, like Gecko) Version/6.0 TV Safari/538.1";

/// Dynamically extracted `YouTube` TV OAuth 2.0 client pair from the public TV web app bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvOAuthClientCredentials {
    pub client_id: String,
    pub client_secret: String,
}

/// Result of a single poll against the `YouTube` TV OAuth 2.0 device token endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvDevicePollOutcome {
    Pending,
    SlowDown,
    Authorized(TvOAuthSession),
}

/// Encrypted token storage for `TvOAuthSession` (macOS Keychain, private file fallback elsewhere).
#[derive(Debug, Clone)]
pub struct TvOAuthTokenStore {
    service: String,
    account: String,
}

impl Default for TvOAuthTokenStore {
    fn default() -> Self {
        Self {
            service: TV_KEYCHAIN_SERVICE.to_owned(),
            account: TV_KEYCHAIN_ACCOUNT.to_owned(),
        }
    }
}

impl TvOAuthTokenStore {
    pub fn save(&self, session: &TvOAuthSession) -> Result<()> {
        save_keychain_json(&self.service, &self.account, session)
    }

    pub fn load(&self) -> Result<Option<TvOAuthSession>> {
        load_keychain_json(&self.service, &self.account)
    }

    pub fn clear(&self) -> Result<()> {
        clear_keychain_entry(&self.service, &self.account);
        Ok(())
    }
}

/// Extracts the first `kabuki` TV bundle `<script src="...">` URL from the `youtube.com/tv` HTML.
pub fn extract_kabuki_script_url(html: &str) -> Option<String> {
    const RELATIVE_MARKER: &str = "src=\"/s/_/kabuki/";
    const ABS_MARKER: &str = "src=\"https://www.youtube.com/s/_/kabuki/";

    if let Some(start) = html.find(RELATIVE_MARKER) {
        let rest = &html[start + 5..];
        let end = rest.find('"')?;
        return Some(format!("{YOUTUBE_ORIGIN}{}", &rest[..end]));
    }
    if let Some(start) = html.find(ABS_MARKER) {
        let rest = &html[start + 5..];
        let end = rest.find('"')?;
        return Some(rest[..end].to_owned());
    }
    None
}

/// Extracts candidate `(client_id, client_secret)` pairs from the public `YouTube` TV JS bundle.
///
/// Looks for minified object literals of the form:
/// `{clientId:"<digits>-<chars>.apps.googleusercontent.com",<key>:"<secret>"}`
/// without assuming a fixed minified key name.
pub fn extract_tv_oauth_candidates(js: &str) -> Vec<TvOAuthClientCredentials> {
    let mut results = Vec::new();
    let mut cursor = 0;

    while let Some(rel_pos) = js[cursor..].find(APPS_GOOGLEUSERCONTENT_SUFFIX) {
        let suffix_start = cursor + rel_pos;
        let suffix_end = suffix_start + APPS_GOOGLEUSERCONTENT_SUFFIX.len();
        cursor = suffix_end;

        let Some(quote_char) = js.as_bytes().get(suffix_end).copied() else {
            continue;
        };
        if quote_char != b'"' && quote_char != b'\'' {
            continue;
        }

        let Some(client_id) = extract_quoted_backwards(js, suffix_start, suffix_end, quote_char)
        else {
            continue;
        };
        if !is_valid_oauth_client_id(&client_id) {
            continue;
        }
        if results
            .iter()
            .any(|c: &TvOAuthClientCredentials| c.client_id == client_id)
        {
            continue;
        }

        let window_end = floor_char_boundary(js, (suffix_end + 160).min(js.len()));
        if let Some(client_secret) = extract_adjacent_secret(&js[suffix_end + 1..window_end]) {
            results.push(TvOAuthClientCredentials {
                client_id,
                client_secret,
            });
        }
    }

    results
}

fn floor_char_boundary(s: &str, mut index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    while index > 0 && !s.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(s: &str, mut index: usize) -> usize {
    while index < s.len() && !s.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn extract_quoted_backwards(
    text: &str,
    suffix_start: usize,
    suffix_end: usize,
    quote_char: u8,
) -> Option<String> {
    let lookback_start = ceil_char_boundary(text, suffix_start.saturating_sub(128));
    let prefix = &text[lookback_start..suffix_start];
    let open_rel = prefix.rfind(char::from(quote_char))?;
    let start = lookback_start + open_rel + 1;
    Some(text[start..suffix_end].to_owned())
}

fn is_valid_oauth_client_id(candidate: &str) -> bool {
    let Some(prefix) = candidate.strip_suffix(APPS_GOOGLEUSERCONTENT_SUFFIX) else {
        return false;
    };
    let Some((digits, tail)) = prefix.split_once('-') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && tail.len() >= 8
        && tail
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn extract_adjacent_secret(window: &str) -> Option<String> {
    let bytes = window.as_bytes();
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx] == b'}' {
            break;
        }
        if bytes[idx] == b',' {
            idx += 1;
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            let key_start = idx;
            while idx < bytes.len()
                && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_' || bytes[idx] == b'$')
            {
                idx += 1;
            }
            if idx == key_start || idx >= bytes.len() || bytes[idx] != b':' {
                continue;
            }
            idx += 1;
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if idx >= bytes.len() || (bytes[idx] != b'"' && bytes[idx] != b'\'') {
                continue;
            }
            let quote = bytes[idx];
            let val_start = idx + 1;
            if let Some(rel_end) = window[val_start..].find(char::from(quote)) {
                let candidate = &window[val_start..val_start + rel_end];
                if is_plausible_oauth_secret(candidate) {
                    return Some(candidate.to_owned());
                }
                idx = val_start + rel_end + 1;
                continue;
            }
        }
        idx += 1;
    }

    None
}

fn is_plausible_oauth_secret(candidate: &str) -> bool {
    (16..=64).contains(&candidate.len())
        && !candidate.contains('.')
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parses the JSON returned by `/o/oauth2/token` (device poll or refresh).
///
/// `YouTube` may return `{"error": "authorization_pending"}` with HTTP 200, so callers must
/// inspect the JSON payload regardless of status code.
pub fn parse_tv_token_poll_response(
    json: &Value,
    client_id: &str,
    client_secret: &str,
    existing_refresh: Option<&str>,
    now_unix: i64,
) -> Result<TvDevicePollOutcome> {
    if let Some(err_code) = json.get("error").and_then(Value::as_str) {
        return match err_code {
            "authorization_pending" => Ok(TvDevicePollOutcome::Pending),
            "slow_down" => Ok(TvDevicePollOutcome::SlowDown),
            "expired_token" => Err(CoreError::Network(
                "Sign-in code expired — click Sign in with YouTube to generate a new code"
                    .to_owned(),
            )),
            "access_denied" => Err(CoreError::Network(
                "Sign-in was cancelled on Google".to_owned(),
            )),
            other => {
                let desc = json
                    .get("error_description")
                    .and_then(Value::as_str)
                    .unwrap_or(other);
                Err(CoreError::Network(format!(
                    "YouTube TV sign-in error ({other}): {desc}"
                )))
            }
        };
    }

    let access_token = json
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CoreError::Network("TV OAuth token response missing access_token".to_owned())
        })?;
    let refresh_token = json
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(existing_refresh)
        .map(ToOwned::to_owned);
    let expires_in = json
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);

    Ok(TvDevicePollOutcome::Authorized(TvOAuthSession {
        access_token: access_token.to_owned(),
        refresh_token,
        expires_at_unix: now_unix.saturating_add(expires_in),
        client_id: client_id.to_owned(),
        client_secret: client_secret.to_owned(),
    }))
}

async fn tv_get_text(
    client: &reqwest::Client,
    url: &str,
    referer: Option<&str>,
    label: &str,
) -> Result<String> {
    let mut req = client
        .get(url)
        .header(reqwest::header::USER_AGENT, TV_USER_AGENT);
    if let Some(ref_url) = referer {
        req = req.header(reqwest::header::REFERER, ref_url);
    }
    req.send()
        .await
        .map_err(|e| CoreError::Network(format!("failed to load {label}: {e}")))?
        .text()
        .await
        .map_err(|e| CoreError::Network(format!("failed to read {label}: {e}")))
}

async fn tv_post_json(
    client: &reqwest::Client,
    url: &str,
    payload: &Value,
    label: &str,
) -> Result<reqwest::Response> {
    client
        .post(url)
        .header(reqwest::header::USER_AGENT, TV_USER_AGENT)
        .header(reqwest::header::ORIGIN, YOUTUBE_ORIGIN)
        .header(reqwest::header::REFERER, YOUTUBE_TV_URL)
        .json(payload)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("{label} request failed: {e}")))
}

/// Discovers live `YouTube` TV OAuth credentials and requests a fresh `google.com/device` code.
pub async fn start_tv_device_login() -> Result<DeviceLoginChallenge> {
    let client = build_http_client()?;

    let tv_html = tv_get_text(&client, YOUTUBE_TV_URL, None, "youtube.com/tv").await?;

    let script_url = extract_kabuki_script_url(&tv_html).ok_or_else(|| {
        CoreError::Network("could not locate YouTube TV kabuki script bundle".to_owned())
    })?;
    debug!(url = %script_url, "Fetching YouTube TV JS bundle for dynamic OAuth discovery");

    let js_body =
        tv_get_text(&client, &script_url, Some(YOUTUBE_TV_URL), "YouTube TV bundle").await?;

    let candidates = extract_tv_oauth_candidates(&js_body);
    if candidates.is_empty() {
        return Err(CoreError::Network(
            "no TV OAuth client candidates found in YouTube TV bundle".to_owned(),
        ));
    }

    let device_id = generate_device_uuid();
    for creds in &candidates {
        if let Some(challenge) =
            request_device_code_with_credentials(&client, creds, &device_id).await?
        {
            info!(
                verification_url = %challenge.verification_url,
                expires_in_secs = challenge.expires_in_secs,
                "Generated YouTube TV device sign-in code"
            );
            return Ok(challenge);
        }
    }

    Err(CoreError::Network(
        "YouTube did not accept any discovered TV OAuth client for device sign-in".to_owned(),
    ))
}

async fn request_device_code_with_credentials(
    client: &reqwest::Client,
    creds: &TvOAuthClientCredentials,
    device_id: &str,
) -> Result<Option<DeviceLoginChallenge>> {
    let payload = json!({
        "client_id": creds.client_id,
        "scope": TV_OAUTH_SCOPE,
        "device_id": device_id,
        "device_model": TV_DEVICE_MODEL,
    });

    let resp = tv_post_json(client, TV_DEVICE_CODE_URL, &payload, "device code").await?;

    let status = resp.status();
    if matches!(status.as_u16(), 400 | 401 | 403) {
        debug!(status = %status, "TV OAuth candidate rejected; trying next candidate");
        return Ok(None);
    }
    if !status.is_success() {
        return Err(CoreError::Network(format!(
            "YouTube device code endpoint returned HTTP {}",
            status.as_u16()
        )));
    }

    let body: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("invalid device code JSON: {e}")))?;
    let device_code = body
        .get("device_code")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Network("device code response missing device_code".to_owned()))?;
    let user_code = body
        .get("user_code")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Network("device code response missing user_code".to_owned()))?;

    let verification_url = body
        .get("verification_url")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_VERIFICATION_URL)
        .to_owned();
    let expires_in_secs = body
        .get("expires_in")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_EXPIRES_IN_SECS);
    let interval_secs = body
        .get("interval")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
        .clamp(2, MAX_POLL_INTERVAL_SECS);

    Ok(Some(DeviceLoginChallenge {
        user_code: user_code.to_owned(),
        verification_url,
        device_code: device_code.to_owned(),
        expires_in_secs,
        interval_secs,
        client_id: creds.client_id.clone(),
        client_secret: creds.client_secret.clone(),
    }))
}

/// Polls `/o/oauth2/token` once for the given pending device challenge.
pub async fn poll_tv_device_token_once(
    client: &reqwest::Client,
    challenge: &DeviceLoginChallenge,
) -> Result<TvDevicePollOutcome> {
    let payload = json!({
        "client_id": challenge.client_id,
        "client_secret": challenge.client_secret,
        "code": challenge.device_code,
        "grant_type": TV_DEVICE_GRANT_TYPE,
    });

    let resp = tv_post_json(client, TV_TOKEN_URL, &payload, "TV OAuth token poll").await?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("invalid TV OAuth poll JSON: {e}")))?;

    parse_tv_token_poll_response(
        &body,
        &challenge.client_id,
        &challenge.client_secret,
        None,
        unix_now(),
    )
}

/// Repeatedly polls until the user approves the device code on `google.com/device` or it expires.
pub async fn poll_tv_device_login_until_complete(
    challenge: &DeviceLoginChallenge,
) -> Result<TvOAuthSession> {
    let client = build_http_client()?;
    let timeout_secs = challenge
        .expires_in_secs
        .clamp(MIN_POLL_TIMEOUT_SECS, DEFAULT_EXPIRES_IN_SECS);
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut interval_secs = challenge
        .interval_secs
        .clamp(DEFAULT_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);

    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(interval_secs)).await;
        match poll_tv_device_token_once(&client, challenge).await? {
            TvDevicePollOutcome::Pending => {}
            TvDevicePollOutcome::SlowDown => {
                interval_secs = (interval_secs + 2).min(MAX_POLL_INTERVAL_SECS);
            }
            TvDevicePollOutcome::Authorized(session) => return Ok(session),
        }
    }

    Err(CoreError::Network(
        "Sign-in timed out — click Sign in with YouTube to generate a new code".to_owned(),
    ))
}

/// Refreshes an expired `TvOAuthSession` using its stored `refresh_token`.
pub async fn refresh_tv_oauth_session(session: &TvOAuthSession) -> Result<TvOAuthSession> {
    let refresh_token = session.refresh_token.as_deref().ok_or_else(|| {
        CoreError::Network("TV OAuth session has no refresh token — please sign in again".to_owned())
    })?;

    let client = build_http_client()?;
    let payload = json!({
        "client_id": session.client_id,
        "client_secret": session.client_secret,
        "refresh_token": refresh_token,
        "grant_type": "refresh_token",
    });

    let resp = tv_post_json(&client, TV_TOKEN_URL, &payload, "TV OAuth refresh").await?;

    let body: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("invalid TV OAuth refresh JSON: {e}")))?;

    match parse_tv_token_poll_response(
        &body,
        &session.client_id,
        &session.client_secret,
        Some(refresh_token),
        unix_now(),
    )? {
        TvDevicePollOutcome::Authorized(refreshed) => Ok(refreshed),
        TvDevicePollOutcome::Pending | TvDevicePollOutcome::SlowDown => Err(CoreError::Network(
            "unexpected pending status during TV OAuth token refresh".to_owned(),
        )),
    }
}

fn generate_device_uuid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_u128, |d| d.as_nanos());
    let mut h1 = RandomState::new().build_hasher();
    h1.write_u128(nanos);
    let a = h1.finish();

    let mut h2 = RandomState::new().build_hasher();
    h2.write_u64(a.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let b = h2.finish();

    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_le_bytes());
    bytes[8..].copy_from_slice(&b.to_le_bytes());
    // RFC 4122 version 4 & variant 1 bits
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_kabuki_script_url_handles_relative_and_absolute() {
        let html_rel = r#"<html><script src="/s/_/kabuki/_/js/k=kabuki.base/m=base" defer></script></html>"#;
        assert_eq!(
            extract_kabuki_script_url(html_rel).as_deref(),
            Some("https://www.youtube.com/s/_/kabuki/_/js/k=kabuki.base/m=base")
        );

        let html_abs = r#"<script src="https://www.youtube.com/s/_/kabuki/abc/m=base"></script>"#;
        assert_eq!(
            extract_kabuki_script_url(html_abs).as_deref(),
            Some("https://www.youtube.com/s/_/kabuki/abc/m=base")
        );

        assert!(extract_kabuki_script_url("<html>no tv bundle</html>").is_none());
    }

    #[test]
    fn extract_tv_oauth_candidates_parses_minified_objects_and_deduplicates() {
        let js = r#"
            var a={clientId:"111111111111-aaaaaaaa11111111.apps.googleusercontent.com",p0:"mock_secret_value_000011"};
            var b={clientId:"222222222222-bbbbbbbb22222222.apps.googleusercontent.com",fooBar:"mock_secret_value_000022"};
            var dup={clientId:"111111111111-aaaaaaaa11111111.apps.googleusercontent.com",p0:"mock_secret_value_000011"};
            var invalid={clientId:"not-digits-aaaa.apps.googleusercontent.com",p0:"mock_secret_value_000033"};
        "#;

        let found = extract_tv_oauth_candidates(js);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0].client_id,
            "111111111111-aaaaaaaa11111111.apps.googleusercontent.com"
        );
        assert_eq!(found[0].client_secret, "mock_secret_value_000011");
        assert_eq!(
            found[1].client_id,
            "222222222222-bbbbbbbb22222222.apps.googleusercontent.com"
        );
        assert_eq!(found[1].client_secret, "mock_secret_value_000022");
    }

    #[test]
    fn parse_tv_token_poll_response_handles_pending_slow_down_errors_and_success() {
        let pending = json!({
            "error": "authorization_pending",
            "error_description": "Precondition Required"
        });
        assert_eq!(
            parse_tv_token_poll_response(&pending, "cid", "csec", None, 1_000)
                .unwrap_or_else(|e| panic!("{e}")),
            TvDevicePollOutcome::Pending
        );

        let slow = json!({"error": "slow_down"});
        assert_eq!(
            parse_tv_token_poll_response(&slow, "cid", "csec", None, 1_000)
                .unwrap_or_else(|e| panic!("{e}")),
            TvDevicePollOutcome::SlowDown
        );

        let expired = json!({"error": "expired_token"});
        assert!(parse_tv_token_poll_response(&expired, "cid", "csec", None, 1_000).is_err());

        let ok = json!({
            "access_token": "ya29.mock-access",
            "refresh_token": "1//mock-refresh",
            "expires_in": 3600
        });
        let outcome = parse_tv_token_poll_response(&ok, "cid", "csec", None, 1_000)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            outcome,
            TvDevicePollOutcome::Authorized(TvOAuthSession {
                access_token: "ya29.mock-access".to_owned(),
                refresh_token: Some("1//mock-refresh".to_owned()),
                expires_at_unix: 4_600,
                client_id: "cid".to_owned(),
                client_secret: "csec".to_owned(),
            })
        );

        // Refresh response without a new refresh_token preserves existing_refresh
        let refreshed = json!({
            "access_token": "ya29.refreshed",
            "expires_in": 1800
        });
        let outcome2 =
            parse_tv_token_poll_response(&refreshed, "cid", "csec", Some("1//kept"), 2_000)
                .unwrap_or_else(|e| panic!("{e}"));
        match outcome2 {
            TvDevicePollOutcome::Authorized(session) => {
                assert_eq!(session.refresh_token.as_deref(), Some("1//kept"));
                assert_eq!(session.expires_at_unix, 3_800);
            }
            other => panic!("expected Authorized, got {other:?}"),
        }
    }

    #[test]
    fn generate_device_uuid_produces_rfc4122_v4_shape() {
        let id = generate_device_uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[8], b'-');
        assert_eq!(id.as_bytes()[13], b'-');
        assert_eq!(id.as_bytes()[14], b'4');
        assert_eq!(id.as_bytes()[18], b'-');
        assert_eq!(id.as_bytes()[23], b'-');
    }
}
