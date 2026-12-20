use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use rutube_core::{
    ChannelId, CoreError, OAuthTokens, Result, Subscription, VideoId, VideoRating,
    YouTubeAccountProfile, YouTubePlaylistSummary, YouTubeSyncProvider,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::process::Command;
use url::Url;

const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_YOUTUBE_API_BASE: &str = "https://www.googleapis.com/youtube/v3";
const YOUTUBE_SCOPE: &str = "https://www.googleapis.com/auth/youtube";
const KEYCHAIN_SERVICE: &str = "com.rutube.app.oauth";
const KEYCHAIN_ACCOUNT: &str = "youtube_tokens";
const OAUTH_TIMEOUT: Duration = Duration::from_secs(180);

/// Google OAuth 2.0 client configuration for Desktop PKCE sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub auth_endpoint: String,
    pub token_endpoint: String,
}

impl OAuthConfig {
    pub fn new(client_id: impl Into<String>, client_secret: Option<String>) -> Result<Self> {
        let client_id = client_id.into().trim().to_owned();
        if client_id.is_empty() {
            return Err(CoreError::Extractor(
                "Google OAuth Client ID is required — paste your Desktop OAuth Client ID in Settings"
                    .to_owned(),
            ));
        }
        let client_secret = client_secret
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        Ok(Self {
            client_id,
            client_secret,
            auth_endpoint: GOOGLE_AUTH_ENDPOINT.to_owned(),
            token_endpoint: GOOGLE_TOKEN_ENDPOINT.to_owned(),
        })
    }

    #[must_use]
    pub fn with_token_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.token_endpoint = endpoint.into();
        self
    }
}

/// PKCE (RFC 7636 S256) challenge/verifier pair.
#[derive(Debug, Clone)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

impl PkceChallenge {
    pub fn generate() -> Result<Self> {
        let verifier = base64url_encode(&random_bytes(32)?);
        let challenge = compute_s256_challenge(&verifier);
        let state = base64url_encode(&random_bytes(16)?);
        Ok(Self {
            verifier,
            challenge,
            state,
        })
    }
}

/// Computes `BASE64URL-ENCODE(SHA256(verifier))` per RFC 7636.
pub fn compute_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url_encode(&digest)
}

/// Builds the Google OAuth 2.0 consent URL with PKCE S256 and offline refresh token request.
pub fn build_authorization_url(
    config: &OAuthConfig,
    redirect_uri: &str,
    pkce: &PkceChallenge,
) -> Result<String> {
    let mut url = Url::parse(&config.auth_endpoint)
        .map_err(|e| CoreError::InvalidUrl(format!("invalid OAuth auth endpoint: {e}")))?;
    url.query_pairs_mut()
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", YOUTUBE_SCOPE)
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("code_challenge", &pkce.challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &pkce.state);
    Ok(url.into())
}

/// Runs the interactive Desktop OAuth 2.0 PKCE loopback login flow:
/// 1. Binds an ephemeral `127.0.0.1` HTTP callback listener.
/// 2. Opens Google's consent page in the user's system browser.
/// 3. Awaits the OAuth redirect callback and validates `state`.
/// 4. Exchanges the authorization code + PKCE verifier for access & refresh tokens.
pub async fn run_desktop_oauth_login(config: &OAuthConfig) -> Result<OAuthTokens> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| CoreError::Network(format!("failed to bind OAuth callback listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| CoreError::Network(format!("failed to read OAuth listener port: {e}")))?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}/oauth2callback");

    let pkce = PkceChallenge::generate()?;
    let auth_url = build_authorization_url(config, &redirect_uri, &pkce)?;

    open_in_system_browser(&auth_url).await?;

    let code = tokio::time::timeout(OAUTH_TIMEOUT, await_oauth_callback(&listener, &pkce.state))
        .await
        .map_err(|_| {
            CoreError::Network(
                "timed out waiting for Google sign-in confirmation in browser".to_owned(),
            )
        })??;

    exchange_authorization_code(config, &code, &redirect_uri, &pkce.verifier).await
}

/// Exchanges an OAuth 2.0 authorization code and PKCE verifier for access + refresh tokens.
pub async fn exchange_authorization_code(
    config: &OAuthConfig,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<OAuthTokens> {
    let form = vec![
        ("code", code),
        ("client_id", &config.client_id),
        ("redirect_uri", redirect_uri),
        ("code_verifier", code_verifier),
        ("grant_type", "authorization_code"),
    ];
    post_token_form(config, form, None, "token exchange").await
}

/// Refreshes an expired access token using a stored refresh token.
pub async fn refresh_oauth_token(
    config: &OAuthConfig,
    refresh_token: &str,
) -> Result<OAuthTokens> {
    let form = vec![
        ("client_id", config.client_id.as_str()),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    post_token_form(
        config,
        form,
        Some(refresh_token.to_owned()),
        "token refresh",
    )
    .await
}

async fn post_token_form(
    config: &OAuthConfig,
    mut form: Vec<(&str, &str)>,
    fallback_refresh: Option<String>,
    action: &str,
) -> Result<OAuthTokens> {
    let client = build_http_client()?;
    if let Some(secret) = &config.client_secret {
        form.push(("client_secret", secret));
    }

    let resp = client
        .post(&config.token_endpoint)
        .form(&form)
        .send()
        .await
        .map_err(|e| CoreError::Network(format!("OAuth {action} failed: {e}")))?;

    parse_token_response(resp, fallback_refresh).await
}

async fn decode_json_response(
    resp: reqwest::Response,
    context: &str,
    extract_err: impl FnOnce(&Value) -> Option<&str>,
) -> Result<Value> {
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| CoreError::Network(format!("invalid {context} JSON: {e}")))?;

    if !status.is_success() {
        let err = extract_err(&body).unwrap_or("request failed");
        return Err(CoreError::Network(format!(
            "{context} returned HTTP {status}: {err}"
        )));
    }
    Ok(body)
}

async fn parse_token_response(
    resp: reqwest::Response,
    fallback_refresh: Option<String>,
) -> Result<OAuthTokens> {
    let body = decode_json_response(resp, "Google OAuth", |b| {
        b.get("error_description")
            .or_else(|| b.get("error"))
            .and_then(Value::as_str)
    })
    .await?;

    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| CoreError::Network("OAuth response missing access_token".to_owned()))?
        .to_owned();
    let refresh_token = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or(fallback_refresh);
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let now = unix_now();

    Ok(OAuthTokens {
        access_token,
        refresh_token,
        expires_at_unix: now.saturating_add(expires_in),
    })
}

async fn await_oauth_callback(listener: &TcpListener, expected_state: &str) -> Result<String> {
    let (mut stream, _) = listener
        .accept()
        .await
        .map_err(|e| CoreError::Network(format!("OAuth callback accept failed: {e}")))?;

    let mut buf = [0u8; 4096];
    let n = stream
        .read(&mut buf)
        .await
        .map_err(|e| CoreError::Network(format!("OAuth callback read failed: {e}")))?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let request_line = request.lines().next().unwrap_or_default();
    let path_and_query = request_line.split_whitespace().nth(1).unwrap_or("/");

    let parsed = Url::parse(&format!("http://127.0.0.1{path_and_query}"))
        .map_err(|e| CoreError::InvalidUrl(format!("invalid OAuth callback URL: {e}")))?;

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut error: Option<String> = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            _ => {}
        }
    }

    let (status_line, html, result) = if let Some(err) = error {
        let safe_err = html_escape(&err);
        (
            "HTTP/1.1 400 Bad Request",
            format!(
                "<h2>RuTube sign-in cancelled</h2><p>{safe_err}</p><p>You may close this tab.</p>"
            ),
            Err(CoreError::Network(format!("Google OAuth denied: {err}"))),
        )
    } else if !state
        .as_deref()
        .is_some_and(|s| constant_time_eq(s.as_bytes(), expected_state.as_bytes()))
    {
        (
            "HTTP/1.1 400 Bad Request",
            "<h2>Invalid OAuth state</h2><p>Please try signing in again from RuTube.</p>"
                .to_owned(),
            Err(CoreError::Network(
                "OAuth callback state mismatch (possible CSRF)".to_owned(),
            )),
        )
    } else if let Some(auth_code) = code {
        (
            "HTTP/1.1 200 OK",
            "<h2>Signed in to RuTube</h2><p>You can close this browser tab and return to RuTube.</p>"
                .to_owned(),
            Ok(auth_code),
        )
    } else {
        (
            "HTTP/1.1 400 Bad Request",
            "<h2>Missing authorization code</h2><p>Please try again from RuTube.</p>".to_owned(),
            Err(CoreError::Network(
                "OAuth callback did not contain a code parameter".to_owned(),
            )),
        )
    };

    let response = format!(
        "{status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; sandbox\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
    result
}

async fn open_in_system_browser(url: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    let status = Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .await
        .map_err(|e| CoreError::Network(format!("failed to launch system browser: {e}")))?;

    #[cfg(target_os = "windows")]
    let status = Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .status()
        .await
        .map_err(|e| CoreError::Network(format!("failed to launch system browser: {e}")))?;

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let status = Command::new("xdg-open")
        .arg(url)
        .status()
        .await
        .map_err(|e| CoreError::Network(format!("failed to launch system browser: {e}")))?;

    if !status.success() {
        return Err(CoreError::Network(
            "system browser command returned non-zero status".to_owned(),
        ));
    }
    Ok(())
}

/// Encrypted token storage backed by the macOS Keychain (`/usr/bin/security`),
/// with a private local file fallback on Windows and Linux.
#[derive(Debug, Clone)]
pub struct KeychainTokenStore {
    service: String,
    account: String,
}

impl Default for KeychainTokenStore {
    fn default() -> Self {
        Self {
            service: KEYCHAIN_SERVICE.to_owned(),
            account: KEYCHAIN_ACCOUNT.to_owned(),
        }
    }
}

impl KeychainTokenStore {
    pub fn save(&self, tokens: &OAuthTokens) -> Result<()> {
        save_keychain_json(&self.service, &self.account, tokens)
    }

    pub fn load(&self) -> Result<Option<OAuthTokens>> {
        load_keychain_json(&self.service, &self.account)
    }

    pub fn clear(&self) -> Result<()> {
        clear_keychain_entry(&self.service, &self.account);
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
fn fallback_token_path(service: &str, account: &str) -> Option<std::path::PathBuf> {
    let base = std::env::var_os("APPDATA")
        .or_else(|| std::env::var_os("XDG_DATA_HOME"))
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })?;
    let safe_name = format!(
        "{}_{}.json",
        service.replace(['/', '\\', ' '], "_"),
        account.replace(['/', '\\', ' '], "_")
    );
    Some(base.join("rutube").join("tokens").join(safe_name))
}

pub(crate) fn save_keychain_json<T: Serialize>(
    service: &str,
    account: &str,
    value: &T,
) -> Result<()> {
    let serialized = serde_json::to_string(value)
        .map_err(|e| CoreError::Storage(format!("failed to serialize OAuth tokens: {e}")))?;

    #[cfg(target_os = "macos")]
    {
        use std::io::Write as _;
        use std::process::Stdio;

        let hex_secret = hex_encode(serialized.as_bytes());
        let mut child = std::process::Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| CoreError::Storage(format!("macOS Keychain save failed: {e}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            let cmd_line =
                format!("add-generic-password -U -s {service} -a {account} -X {hex_secret}\n");
            stdin.write_all(cmd_line.as_bytes()).map_err(|e| {
                CoreError::Storage(format!("macOS Keychain stdin write failed: {e}"))
            })?;
        }

        let status = child
            .wait()
            .map_err(|e| CoreError::Storage(format!("macOS Keychain wait failed: {e}")))?;
        if !status.success() {
            return Err(CoreError::Storage(
                "macOS Keychain rejected OAuth token save".to_owned(),
            ));
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(path) = fallback_token_path(service, account) {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CoreError::Storage(format!("failed to create token dir: {e}"))
                })?;
            }
            std::fs::write(&path, serialized)
                .map_err(|e| CoreError::Storage(format!("failed to write token file: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
        Ok(())
    }
}

pub(crate) fn load_keychain_json<T: DeserializeOwned>(
    service: &str,
    account: &str,
) -> Result<Option<T>> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                service,
                "-a",
                account,
                "-w",
            ])
            .output()
            .map_err(|e| CoreError::Storage(format!("macOS Keychain load failed: {e}")))?;

        if !output.status.success() {
            return Ok(None);
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if raw.is_empty() {
            return Ok(None);
        }
        let decoded: T = serde_json::from_str(&raw).map_err(|e| {
            CoreError::Storage(format!("invalid OAuth token JSON in Keychain: {e}"))
        })?;
        Ok(Some(decoded))
    }

    #[cfg(not(target_os = "macos"))]
    {
        let Some(path) = fallback_token_path(service, account) else {
            return Ok(None);
        };
        if !path.exists() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| CoreError::Storage(format!("failed to read token file: {e}")))?;
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let decoded: T = serde_json::from_str(raw.trim()).map_err(|e| {
            CoreError::Storage(format!("invalid OAuth token JSON in token file: {e}"))
        })?;
        Ok(Some(decoded))
    }
}

pub(crate) fn clear_keychain_entry(service: &str, account: &str) {
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", service, "-a", account])
            .output();
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(path) = fallback_token_path(service, account)
            && path.exists()
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Official `YouTube Data API v3` client authenticated with an OAuth 2.0 Bearer access token.
#[derive(Debug, Clone)]
pub struct YouTubeDataApiClient {
    client: reqwest::Client,
    base_url: String,
}

impl Default for YouTubeDataApiClient {
    fn default() -> Self {
        Self::new()
    }
}

impl YouTubeDataApiClient {
    pub fn new() -> Self {
        Self {
            client: build_http_client().unwrap_or_default(),
            base_url: DEFAULT_YOUTUBE_API_BASE.to_owned(),
        }
    }

    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        base_url
            .into()
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }

    fn build_api_url(&self, path: &str, params: &[(&str, &str)]) -> Result<Url> {
        let mut url = Url::parse(&format!("{}{path}", self.base_url))
            .map_err(|e| CoreError::InvalidUrl(format!("invalid YouTube API URL: {e}")))?;
        if !params.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for &(k, v) in params {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    async fn send_authenticated_request(
        &self,
        req: reqwest::RequestBuilder,
        access_token: &str,
        action: &str,
    ) -> Result<reqwest::Response> {
        req.bearer_auth(access_token)
            .send()
            .await
            .map_err(|e| CoreError::Network(format!("YouTube {action} failed: {e}")))
    }

    async fn ensure_success_status(resp: reqwest::Response, action: &str) -> Result<()> {
        if !resp.status().is_success() {
            let status = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            return Err(CoreError::Network(format!(
                "YouTube {action} returned HTTP {status}: {txt}"
            )));
        }
        Ok(())
    }

    async fn get_json(
        &self,
        access_token: &str,
        path: &str,
        params: &[(&str, &str)],
    ) -> Result<Value> {
        let url = self.build_api_url(path, params)?;
        let resp = self
            .send_authenticated_request(self.client.get(url), access_token, "Data API GET")
            .await?;
        decode_json_response(resp, "YouTube Data API", |body| {
            body.pointer("/error/message").and_then(Value::as_str)
        })
        .await
    }
}

#[async_trait]
impl YouTubeSyncProvider for YouTubeDataApiClient {
    async fn fetch_profile(&self, access_token: &str) -> Result<YouTubeAccountProfile> {
        let json = self
            .get_json(access_token, "/channels", &[("part", "snippet"), ("mine", "true")])
            .await?;
        let item = json
            .pointer("/items/0")
            .ok_or_else(|| {
                CoreError::NotFound("no YouTube channel found on Google account".to_owned())
            })?;

        let channel_id = item
            .get("id")
            .and_then(Value::as_str)
            .and_then(|s| ChannelId::new(s).ok());
        let display_name = item
            .pointer("/snippet/title")
            .and_then(Value::as_str)
            .unwrap_or("YouTube Account")
            .to_owned();
        let handle = item
            .pointer("/snippet/customUrl")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let avatar_url = item
            .pointer("/snippet/thumbnails/medium/url")
            .or_else(|| item.pointer("/snippet/thumbnails/default/url"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        Ok(YouTubeAccountProfile {
            channel_id,
            display_name,
            handle,
            avatar_url,
        })
    }

    async fn list_subscriptions(&self, access_token: &str) -> Result<Vec<Subscription>> {
        let mut results = Vec::new();
        let mut page_token: Option<String> = None;
        let now = unix_now();

        for _ in 0..10 {
            let mut params = vec![("part", "snippet"), ("mine", "true"), ("maxResults", "50")];
            if let Some(tok) = page_token.as_deref() {
                params.push(("pageToken", tok));
            }
            let json = self.get_json(access_token, "/subscriptions", &params).await?;

            if let Some(items) = json.get("items").and_then(Value::as_array) {
                for item in items {
                    let Some(cid_str) = item
                        .pointer("/snippet/resourceId/channelId")
                        .and_then(Value::as_str)
                    else {
                        continue;
                    };
                    let Ok(channel_id) = ChannelId::new(cid_str) else {
                        continue;
                    };
                    let channel_name = item
                        .pointer("/snippet/title")
                        .and_then(Value::as_str)
                        .unwrap_or(cid_str)
                        .to_owned();
                    let avatar_url = item
                        .pointer("/snippet/thumbnails/default/url")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    results.push(Subscription {
                        channel_id,
                        channel_name,
                        avatar_url,
                        subscribed_at: now,
                    });
                }
            }

            page_token = json
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            if page_token.is_none() {
                break;
            }
        }

        Ok(results)
    }

    async fn subscribe(&self, access_token: &str, channel_id: &ChannelId) -> Result<()> {
        let url = self.build_api_url("/subscriptions", &[("part", "snippet")])?;
        let payload = json!({
            "snippet": {
                "resourceId": {
                    "kind": "youtube#channel",
                    "channelId": channel_id.as_str(),
                }
            }
        });
        let resp = self
            .send_authenticated_request(
                self.client.post(url).json(&payload),
                access_token,
                "subscribe",
            )
            .await?;
        Self::ensure_success_status(resp, "subscribe").await
    }

    async fn unsubscribe(&self, access_token: &str, channel_id: &ChannelId) -> Result<()> {
        let lookup = self
            .get_json(
                access_token,
                "/subscriptions",
                &[
                    ("part", "id"),
                    ("mine", "true"),
                    ("forChannelId", channel_id.as_str()),
                ],
            )
            .await?;
        let Some(sub_id) = lookup.pointer("/items/0/id").and_then(Value::as_str) else {
            return Ok(());
        };

        let url = self.build_api_url("/subscriptions", &[("id", sub_id)])?;
        let resp = self
            .send_authenticated_request(self.client.delete(url), access_token, "unsubscribe")
            .await?;
        Self::ensure_success_status(resp, "unsubscribe").await
    }

    async fn list_playlists(&self, access_token: &str) -> Result<Vec<YouTubePlaylistSummary>> {
        let json = self
            .get_json(
                access_token,
                "/playlists",
                &[
                    ("part", "snippet,contentDetails"),
                    ("mine", "true"),
                    ("maxResults", "50"),
                ],
            )
            .await?;

        let mut playlists = Vec::new();
        if let Some(items) = json.get("items").and_then(Value::as_array) {
            for item in items {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let title = item
                    .pointer("/snippet/title")
                    .and_then(Value::as_str)
                    .unwrap_or("Untitled Playlist")
                    .to_owned();
                let item_count = item
                    .pointer("/contentDetails/itemCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                let thumbnail_url = item
                    .pointer("/snippet/thumbnails/medium/url")
                    .or_else(|| item.pointer("/snippet/thumbnails/default/url"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                playlists.push(YouTubePlaylistSummary {
                    id: id.to_owned(),
                    title,
                    item_count,
                    thumbnail_url,
                });
            }
        }
        Ok(playlists)
    }

    async fn rate_video(
        &self,
        access_token: &str,
        video_id: &VideoId,
        rating: VideoRating,
    ) -> Result<()> {
        let url = self.build_api_url(
            "/videos/rate",
            &[("id", video_id.as_str()), ("rating", rating.api_str())],
        )?;
        let resp = self
            .send_authenticated_request(
                self.client
                    .post(url)
                    .header(reqwest::header::CONTENT_LENGTH, 0),
                access_token,
                "rate_video",
            )
            .await?;
        Self::ensure_success_status(resp, "rate_video").await
    }
}

pub(crate) fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| CoreError::Network(format!("failed to build OAuth HTTP client: {e}")))
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn random_bytes(len: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/dev/urandom")
        .map_err(|e| CoreError::Network(format!("failed to read OS entropy: {e}")))?;
    let mut out = vec![0u8; len];
    file.read_exact(&mut out)
        .map_err(|e| CoreError::Network(format!("failed to generate PKCE randomness: {e}")))?;
    Ok(out)
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(any(target_os = "macos", test))]
fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// RFC 4648 URL-safe Base64 encoding without padding (`=`).
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map_or(0, u32::from);
        let b2 = chunk.get(2).copied().map_or(0, u32::from);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc_7636_appendix_b_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(compute_s256_challenge(verifier), expected);
    }

    #[test]
    fn builds_valid_google_oauth_consent_url() {
        let cfg = OAuthConfig::new("test-client-id.apps.googleusercontent.com", None)
            .unwrap_or_else(|e| panic!("{e}"));
        let pkce = PkceChallenge {
            verifier: "v".to_owned(),
            challenge: "c".to_owned(),
            state: "st123".to_owned(),
        };
        let url = build_authorization_url(&cfg, "http://127.0.0.1:4321/oauth2callback", &pkce)
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(url.contains("code_challenge=c"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("state=st123"));
        assert!(url.contains("access_type=offline"));
    }

    #[test]
    fn html_escapes_special_characters() {
        assert_eq!(
            html_escape("<script>alert(\"x\" & 'y')</script>"),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &#x27;y&#x27;)&lt;/script&gt;"
        );
        assert_eq!(html_escape("access_denied"), "access_denied");
    }

    #[test]
    fn constant_time_eq_compares_byte_slices_accurately() {
        assert!(constant_time_eq(b"state_abc123", b"state_abc123"));
        assert!(!constant_time_eq(b"state_abc123", b"state_abc124"));
        assert!(!constant_time_eq(b"short", b"longer"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn hex_encodes_bytes_as_lowercase_hex() {
        assert_eq!(hex_encode(b""), "");
        assert_eq!(hex_encode(b"Hi\x00\xff"), "486900ff");
        assert_eq!(hex_encode(br#"{"a":1}"#), "7b2261223a317d");
    }
}
