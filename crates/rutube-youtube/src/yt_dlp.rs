use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use parking_lot::RwLock;
use rutube_core::{
    AudioStream, Chapter, CoreError, DownloadMode, DownloadProgress, DownloadProgressCallback,
    ResolvedMedia, Result, StreamResolver, SubtitleTrack, VideoId, VideoStream,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::Command;

use crate::cookies::CookieSource;
use crate::parsers::best_thumbnail_url;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(45);
const RESOLVED_CACHE_TTL: Duration = Duration::from_secs(600);
const RESOLVED_CACHE_MAX_ENTRIES: usize = 32;
const MAX_AVAILABLE_AT_WAIT_SECS: u64 = 30;
const AVAILABLE_AT_SAFETY_BUFFER: Duration = Duration::from_millis(500);
const DOWNLOAD_PROGRESS_PREFIX: &str = "RUTUBE_PROG:";
const DOWNLOAD_FILE_PREFIX: &str = "RUTUBE_FILE:";
const HOMEBREW_ARM_YT_DLP: &str = "/opt/homebrew/bin/yt-dlp";
const HOMEBREW_INTEL_YT_DLP: &str = "/usr/local/bin/yt-dlp";

/// Ad-free `YouTube` stream resolver backed by the local `yt-dlp` CLI.
#[derive(Debug, Clone)]
pub struct YtDlpResolver {
    custom_path: Option<PathBuf>,
    timeout: Duration,
    cookie_source: Arc<RwLock<CookieSource>>,
    resolved_cache: Arc<RwLock<HashMap<String, (Instant, ResolvedMedia)>>>,
}

impl Default for YtDlpResolver {
    fn default() -> Self {
        Self::new(None)
    }
}

impl YtDlpResolver {
    /// Creates a new `YtDlpResolver`, optionally overriding the `yt-dlp` binary path.
    pub fn new(custom_path: Option<PathBuf>) -> Self {
        let custom_path = custom_path.filter(|p| !p.as_os_str().is_empty());
        Self {
            custom_path,
            timeout: DEFAULT_TIMEOUT,
            cookie_source: Arc::new(RwLock::new(CookieSource::None)),
            resolved_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Shares the cookie source handle so callers can update browser/file cookies dynamically.
    #[must_use]
    pub fn with_cookie_source_handle(mut self, handle: Arc<RwLock<CookieSource>>) -> Self {
        self.cookie_source = handle;
        self
    }

    /// Updates the active cookie source used by `yt-dlp`.
    pub fn set_cookie_source(&self, source: CookieSource) {
        *self.cookie_source.write() = source;
        self.resolved_cache.write().clear();
    }

    /// Returns a clone of the shared cookie source handle.
    pub fn cookie_source_handle(&self) -> Arc<RwLock<CookieSource>> {
        Arc::clone(&self.cookie_source)
    }

    /// Sets the maximum time to wait for `yt-dlp` metadata extraction.
    #[must_use]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Resolves the `yt-dlp` executable path according to:
    /// 1. Configured custom path (if set)
    /// 2. Fast native system install (`/opt/homebrew/bin/yt-dlp`, `/usr/local/bin/yt-dlp`,
    ///    or `PATH`) to avoid `PyInstaller` single-file decompression overhead (~3.5s/launch)
    /// 3. Bundled standalone sidecar next to the current executable (`Contents/MacOS/yt-dlp`,
    ///    `yt-dlp.exe`, or `Contents/Resources/bin/yt-dlp`) as zero-install fallback
    pub fn discover_binary(&self) -> Result<PathBuf> {
        if let Some(custom) = &self.custom_path {
            if custom.components().count() > 1 {
                if is_executable_file(custom) {
                    return Ok(custom.clone());
                }
                return Err(CoreError::Extractor(format!(
                    "configured yt-dlp binary not found at `{}`",
                    custom.display()
                )));
            }
            if let Some(found) = find_in_path(custom) {
                return Ok(found);
            }
            return Err(CoreError::Extractor(format!(
                "configured yt-dlp binary `{}` not found in PATH",
                custom.display()
            )));
        }

        for candidate in [HOMEBREW_ARM_YT_DLP, HOMEBREW_INTEL_YT_DLP] {
            let path = Path::new(candidate);
            if is_executable_file(path) {
                return Ok(path.to_path_buf());
            }
        }

        if let Some(found) = find_in_path(Path::new("yt-dlp")) {
            return Ok(found);
        }

        if let Ok(exe) = std::env::current_exe() {
            for candidate in bundled_yt_dlp_candidates(&exe) {
                if is_executable_file(&candidate) {
                    return Ok(candidate);
                }
            }
        }

        Err(CoreError::Extractor(
            "yt-dlp binary not found; install with `brew install yt-dlp` or configure its path in Settings"
                .to_owned(),
        ))
    }

    fn get_cached_media(&self, cache_key: &str) -> Option<ResolvedMedia> {
        let cache = self.resolved_cache.read();
        let (cached_at, media) = cache.get(cache_key)?;
        (cached_at.elapsed() < RESOLVED_CACHE_TTL).then(|| media.clone())
    }

    fn put_cached_media(&self, cache_key: String, media: &ResolvedMedia) {
        crate::put_ttl_cached(
            &self.resolved_cache,
            cache_key,
            media,
            RESOLVED_CACHE_TTL,
            RESOLVED_CACHE_MAX_ENTRIES,
        );
    }
}

fn bundled_yt_dlp_candidates(exe_path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(exe_dir) = exe_path.parent() {
        #[cfg(target_os = "windows")]
        out.push(exe_dir.join("yt-dlp.exe"));
        // Standalone macOS `.app` bundle or Linux release directory: `<exe_dir>/yt-dlp`
        out.push(exe_dir.join("yt-dlp"));
        // Alternate bundle resources layout: `RuTube.app/Contents/Resources/bin/yt-dlp`
        if let Some(contents_dir) = exe_dir.parent() {
            out.push(contents_dir.join("Resources").join("bin").join("yt-dlp"));
        }
    }
    out
}

const JS_RUNTIMES: [(&str, &str); 4] = [
    ("deno", "deno"),
    ("quickjs", "qjs"),
    ("node", "node"),
    ("bun", "bun"),
];

fn js_runtime_candidates_in_dir(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    for (runtime, bin) in JS_RUNTIMES {
        #[cfg(target_os = "windows")]
        out.push((runtime, dir.join(format!("{bin}.exe"))));
        out.push((runtime, dir.join(bin)));
    }
    out
}

fn well_known_js_runtime_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(not(target_os = "windows"))]
    {
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
        if let Ok(home) = std::env::var("HOME") {
            let home_path = PathBuf::from(home);
            dirs.push(home_path.join(".deno/bin"));
            dirs.push(home_path.join(".bun/bin"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let home = PathBuf::from(profile);
            dirs.push(home.join(".deno").join("bin"));
            dirs.push(home.join(".bun").join("bin"));
        }
        if let Ok(program_files) = std::env::var("ProgramFiles") {
            dirs.push(PathBuf::from(program_files).join("nodejs"));
        }
    }
    dirs
}

/// Discovers a JavaScript runtime (`deno`, `quickjs`, `node`, or `bun`) for `yt-dlp`'s
/// `YouTube` EJS challenge solver, including Homebrew/user paths invisible to macOS GUI `PATH`.
fn discover_js_runtime(yt_dlp_path: &Path) -> Option<(&'static str, PathBuf)> {
    if let Some(dir) = yt_dlp_path.parent() {
        for (runtime, candidate) in js_runtime_candidates_in_dir(dir) {
            if is_executable_file(&candidate) {
                return Some((runtime, candidate));
            }
        }
    }
    for dir in well_known_js_runtime_dirs() {
        for (runtime, candidate) in js_runtime_candidates_in_dir(&dir) {
            if is_executable_file(&candidate) {
                return Some((runtime, candidate));
            }
        }
    }
    for (runtime, bin) in JS_RUNTIMES {
        if let Some(found) = find_in_path(Path::new(bin)) {
            return Some((runtime, found));
        }
    }
    None
}

fn format_js_runtime_arg(runtime: &str, path: &Path) -> String {
    format!("{runtime}:{}", path.display())
}

#[async_trait]
impl StreamResolver for YtDlpResolver {
    async fn resolve(&self, id: &VideoId) -> Result<ResolvedMedia> {
        let active_cookies = self.cookie_source.read().clone();
        let cache_key = format!("{}|{}", id.as_str(), active_cookies.is_enabled());
        if let Some(cached) = self.get_cached_media(&cache_key) {
            tracing::debug!("Resolved {id} from in-memory stream cache");
            return Ok(cached);
        }

        let binary = self.discover_binary()?;
        let watch_url = id.watch_url();

        let stdout = match self
            .run_yt_dlp(&binary, &watch_url, id, &active_cookies)
            .await
        {
            Ok(stdout) => stdout,
            Err(err) if active_cookies.is_enabled() && is_cookie_extraction_error(&err) => {
                tracing::warn!(
                    "yt-dlp cookie error ({err}); retrying stream resolution without cookies"
                );
                self.run_yt_dlp(&binary, &watch_url, id, &CookieSource::None)
                    .await?
            }
            Err(err) => return Err(err),
        };

        let media = parse_yt_dlp_json(id, &stdout)?;
        if let Some(wait) = extract_available_at_delay(&stdout) {
            tracing::info!(
                "Waiting {:.1}s for stream availability window on {id}",
                wait.as_secs_f64()
            );
            tokio::time::sleep(wait).await;
        }
        self.put_cached_media(cache_key, &media);
        Ok(media)
    }

    async fn download(
        &self,
        id: &VideoId,
        mode: DownloadMode,
        output_dir: &Path,
        on_progress: DownloadProgressCallback,
    ) -> Result<PathBuf> {
        let binary = self.discover_binary()?;
        let watch_url = id.watch_url();
        let active_cookies = self.cookie_source.read().clone();

        std::fs::create_dir_all(output_dir).map_err(|e| {
            CoreError::Extractor(format!(
                "failed to create download directory `{}`: {e}",
                output_dir.display()
            ))
        })?;

        match self
            .run_yt_dlp_download(
                &binary,
                &watch_url,
                mode,
                output_dir,
                &active_cookies,
                &on_progress,
            )
            .await
        {
            Ok(path) => Ok(path),
            Err(err) if active_cookies.is_enabled() && is_cookie_extraction_error(&err) => {
                tracing::warn!(
                    "yt-dlp cookie error during download ({err}); retrying without cookies"
                );
                self.run_yt_dlp_download(
                    &binary,
                    &watch_url,
                    mode,
                    output_dir,
                    &CookieSource::None,
                    &on_progress,
                )
                .await
            }
            Err(err) => Err(err),
        }
    }
}

impl YtDlpResolver {
    async fn run_yt_dlp_download(
        &self,
        binary: &Path,
        watch_url: &str,
        mode: DownloadMode,
        output_dir: &Path,
        cookies: &CookieSource,
        on_progress: &DownloadProgressCallback,
    ) -> Result<PathBuf> {
        let mut cmd = Command::new(binary);
        cmd.args([
            "--no-playlist",
            "--newline",
            "--no-warnings",
            "--windows-filenames",
            "--extractor-args",
            "youtube:player_client=web_safari,default;skip=translated_subs",
            "--progress-template",
            "download:RUTUBE_PROG:%(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s",
            "--print",
            "after_move:RUTUBE_FILE:%(filepath)s",
            "-f",
            mode.format_spec(),
            "-o",
            "%(title).120B [%(id)s].%(ext)s",
        ]);
        cmd.arg("-P").arg(output_dir);
        let _cookie_guard = apply_runtime_and_cookie_args(&mut cmd, binary, cookies);
        cmd.arg("--")
            .arg(watch_url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            CoreError::Extractor(format!(
                "failed to spawn yt-dlp at `{}`: {e}",
                binary.display()
            ))
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            CoreError::Extractor("failed to capture yt-dlp stdout for download".to_owned())
        })?;
        let stderr = child.stderr.take();
        let stderr_task = tokio::spawn(async move {
            let mut buf = String::new();
            if let Some(mut err_pipe) = stderr {
                let _ = err_pipe.read_to_string(&mut buf).await;
            }
            buf
        });

        let mut saved_path: Option<PathBuf> = None;
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(progress) = parse_download_progress_line(&line) {
                on_progress(progress);
            } else if let Some(raw_path) = line.strip_prefix(DOWNLOAD_FILE_PREFIX) {
                let trimmed = raw_path.trim();
                if !trimmed.is_empty() {
                    saved_path = Some(PathBuf::from(trimmed));
                }
            }
        }

        let status = child
            .wait()
            .await
            .map_err(|e| CoreError::Extractor(format!("yt-dlp wait failed: {e}")))?;
        let stderr_text = stderr_task.await.unwrap_or_default();

        if !status.success() {
            let msg = stderr_text.trim();
            return Err(CoreError::Extractor(format!(
                "yt-dlp download failed ({status}): {}",
                if msg.is_empty() {
                    "unknown download error"
                } else {
                    msg
                }
            )));
        }

        Ok(saved_path.unwrap_or_else(|| output_dir.to_path_buf()))
    }
    async fn run_yt_dlp(
        &self,
        binary: &Path,
        watch_url: &str,
        id: &VideoId,
        cookies: &CookieSource,
    ) -> Result<String> {
        let mut cmd = Command::new(binary);
        cmd.args([
            "--dump-single-json",
            "--no-playlist",
            "--no-warnings",
            "--skip-download",
            "--ignore-no-formats-error",
            "--extractor-args",
            "youtube:player_client=web_safari,default;skip=translated_subs",
        ]);
        let _cookie_guard = apply_runtime_and_cookie_args(&mut cmd, binary, cookies);
        cmd.arg("--").arg(watch_url).kill_on_drop(true);

        let output = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| {
                CoreError::Extractor(format!(
                    "yt-dlp timed out after {}s resolving {}",
                    self.timeout.as_secs(),
                    id
                ))
            })?
            .map_err(|e| {
                CoreError::Extractor(format!(
                    "failed to spawn yt-dlp at `{}`: {e}",
                    binary.display()
                ))
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let msg = stderr.trim();
            return Err(CoreError::Extractor(format!(
                "yt-dlp exited with {}: {}",
                output.status,
                if msg.is_empty() {
                    "unknown extraction error"
                } else {
                    msg
                }
            )));
        }

        String::from_utf8(output.stdout).map_err(|e| {
            CoreError::Extractor(format!("yt-dlp output was not valid UTF-8: {e}"))
        })
    }
}

struct ScopedCookieSnapshot(PathBuf);

impl Drop for ScopedCookieSnapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn create_cookie_snapshot(src: &Path) -> Option<ScopedCookieSnapshot> {
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dst = std::env::temp_dir().join(format!(
        "rutube-ytdlp-cookies-{}-{n}.txt",
        std::process::id()
    ));
    let bytes = std::fs::read(src).ok()?;
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(&dst).ok()?;
    std::io::Write::write_all(&mut file, &bytes).ok()?;
    Some(ScopedCookieSnapshot(dst))
}

/// Attaches JS runtime and cookie flags to a `yt-dlp` command.
///
/// For `CookieSource::File`, passes an isolated temporary copy so `yt-dlp`'s automatic
/// `Set-Cookie` writeback on exit can never overwrite or corrupt the user's cookie jar.
fn apply_runtime_and_cookie_args(
    cmd: &mut Command,
    binary: &Path,
    cookies: &CookieSource,
) -> Option<ScopedCookieSnapshot> {
    if let Some((runtime, runtime_path)) = discover_js_runtime(binary) {
        cmd.arg("--js-runtimes")
            .arg(format_js_runtime_arg(runtime, &runtime_path));
    }
    match cookies {
        CookieSource::None => None,
        CookieSource::Browser { .. } => {
            if let Some(spec) = cookies.yt_dlp_browser_spec() {
                cmd.args(["--cookies-from-browser", &spec]);
            }
            None
        }
        CookieSource::File(path) => {
            if !path.is_file() {
                return None;
            }
            if let Some(snapshot) = create_cookie_snapshot(path) {
                cmd.arg("--cookies").arg(&snapshot.0);
                Some(snapshot)
            } else {
                cmd.arg("--cookies").arg(path);
                None
            }
        }
    }
}

fn clean_progress_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.is_empty()
        || matches!(lower.as_str(), "na" | "n/a" | "none")
        || lower.starts_with("unknown")
    {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Parses a `RUTUBE_PROG:<percent>|<speed>|<eta>` stdout line emitted by `yt-dlp`.
pub fn parse_download_progress_line(line: &str) -> Option<DownloadProgress> {
    let payload = line.trim().strip_prefix(DOWNLOAD_PROGRESS_PREFIX)?;
    let mut parts = payload.splitn(3, '|');
    let pct_str = parts.next()?.trim().trim_end_matches('%').trim();
    let percent = pct_str
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0));
    let speed = parts.next().and_then(clean_progress_field);
    let eta = parts.next().and_then(clean_progress_field);
    Some(DownloadProgress {
        percent,
        speed,
        eta,
    })
}

fn is_cookie_extraction_error(err: &CoreError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("cookie")
        || lower.contains("operation not permitted")
        || lower.contains("keychain")
        || lower.contains("permission denied")
}

fn extract_available_at_delay(json: &str) -> Option<Duration> {
    let root: Value = serde_json::from_str(json).ok()?;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    available_at_wait_duration(&root, now_unix)
}

fn available_at_wait_duration(root: &Value, now_unix: i64) -> Option<Duration> {
    let mut earliest_future: Option<i64> = None;
    let mut has_immediate_playable = false;

    if let Some(formats) = root.get("formats").and_then(Value::as_array) {
        for fmt in formats {
            if parse_format_context(fmt).is_none() {
                continue;
            }
            match fmt.get("available_at").and_then(Value::as_i64) {
                Some(ts) if ts > now_unix => {
                    earliest_future = Some(earliest_future.map_or(ts, |prev| prev.min(ts)));
                }
                _ => {
                    has_immediate_playable = true;
                }
            }
        }
    } else if let Some(ts) = root.get("available_at").and_then(Value::as_i64)
        && ts > now_unix
    {
        earliest_future = Some(ts);
    }

    if has_immediate_playable {
        return None;
    }

    let delta = earliest_future?.saturating_sub(now_unix);
    if delta <= 0 {
        return None;
    }
    let clamped_secs = u64::try_from(delta)
        .unwrap_or(MAX_AVAILABLE_AT_WAIT_SECS)
        .min(MAX_AVAILABLE_AT_WAIT_SECS);
    Some(Duration::from_secs(clamped_secs) + AVAILABLE_AT_SAFETY_BUFFER)
}

/// Pure parser for `yt-dlp --dump-single-json` output into [`ResolvedMedia`].
pub fn parse_yt_dlp_json(video_id: &VideoId, json: &str) -> Result<ResolvedMedia> {
    let root: Value = serde_json::from_str(json)
        .map_err(|e| CoreError::Extractor(format!("failed to parse yt-dlp JSON: {e}")))?;

    let title = root
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| video_id.as_str())
        .to_owned();

    let channel_name = root
        .get("channel")
        .or_else(|| root.get("uploader"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Unknown Channel")
        .to_owned();

    let duration_secs = root.get("duration").and_then(Value::as_f64);

    let thumbnail_url = root
        .get("thumbnail")
        .and_then(Value::as_str)
        .filter(|s| is_http_url(s))
        .map(ToOwned::to_owned)
        .or_else(|| root.get("thumbnails").and_then(best_thumbnail_url));

    let mut http_headers = extract_headers(root.get("http_headers"));

    let mut video_streams = Vec::new();
    let mut audio_streams = Vec::new();

    if let Some(formats) = root.get("formats").and_then(Value::as_array) {
        for fmt in formats {
            if http_headers.is_empty() {
                http_headers = extract_headers(fmt.get("http_headers"));
            }
            classify_format(fmt, &mut video_streams, &mut audio_streams);
        }
    }

    // Fallback: some single-format yt-dlp outputs place the stream URL at the root level.
    if video_streams.is_empty() && audio_streams.is_empty() {
        classify_format(&root, &mut video_streams, &mut audio_streams);
    }

    if video_streams.is_empty() && audio_streams.is_empty() {
        return Err(CoreError::Extractor(describe_missing_streams_error(
            &root, video_id,
        )));
    }

    let mut subtitles = Vec::new();
    if let Some(manual) = root.get("subtitles") {
        subtitles.extend(parse_subtitle_map(manual, false));
    }
    if let Some(auto) = root.get("automatic_captions") {
        subtitles.extend(parse_subtitle_map(auto, true));
    }
    subtitles.sort_by(|a, b| {
        a.is_auto_generated
            .cmp(&b.is_auto_generated)
            .then_with(|| a.language_code.cmp(&b.language_code))
    });

    let chapters = parse_chapters(root.get("chapters"));

    Ok(ResolvedMedia {
        video_id: video_id.clone(),
        title,
        channel_name,
        duration_secs,
        thumbnail_url,
        video_streams,
        audio_streams,
        subtitles,
        chapters,
        http_headers,
    })
}

fn describe_missing_streams_error(root: &Value, video_id: &VideoId) -> String {
    match root.get("availability").and_then(Value::as_str) {
        Some("subscriber_only") => {
            return "Members-only video: join this channel on YouTube and load cookies.txt in Settings to play it.".to_owned();
        }
        Some("premium_only") => {
            return "YouTube Premium video: load cookies.txt from a Premium account in Settings to play it.".to_owned();
        }
        Some("private") => {
            return "This video is private and cannot be played without access.".to_owned();
        }
        Some("needs_auth") => {
            return "Sign-in required (e.g. age-restricted video): load cookies.txt in Settings to play it.".to_owned();
        }
        _ => {}
    }
    if root.get("live_status").and_then(Value::as_str) == Some("is_upcoming") {
        return "This live stream or premiere has not started yet.".to_owned();
    }
    format!("no playable streams found in yt-dlp output for {video_id}")
}

struct FormatContext<'a> {
    fmt: &'a Value,
    url: &'a str,
    protocol: String,
    ext: String,
    format_note: String,
    vcodec: &'a str,
    acodec: &'a str,
    format_id: String,
}

fn parse_format_context(fmt: &Value) -> Option<FormatContext<'_>> {
    let url = fmt.get("url").and_then(Value::as_str)?;
    if !is_http_url(url) {
        return None;
    }

    if fmt
        .get("has_drm")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }

    let protocol = lowercase_str_field(fmt, "protocol");
    let ext = lowercase_str_field(fmt, "ext");
    let format_note = lowercase_str_field(fmt, "format_note");
    let vcodec = fmt.get("vcodec").and_then(Value::as_str).unwrap_or("none");
    let acodec = fmt.get("acodec").and_then(Value::as_str).unwrap_or("none");

    let is_skipped = protocol.contains("drm")
        || protocol == "mhtml"
        || ext == "mhtml"
        || format_note.contains("storyboard")
        || vcodec.eq_ignore_ascii_case("images");
    if is_skipped {
        return None;
    }

    let format_id = fmt
        .get("format_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();

    Some(FormatContext {
        fmt,
        url,
        protocol,
        ext,
        format_note,
        vcodec,
        acodec,
        format_id,
    })
}

fn lowercase_str_field(obj: &Value, key: &str) -> String {
    obj.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn build_video_stream(ctx: &FormatContext<'_>, height: u32, has_audio: bool) -> VideoStream {
    let width = ctx
        .fmt
        .get("width")
        .and_then(Value::as_u64)
        .map(|w| w as u32);
    let fps = ctx
        .fmt
        .get("fps")
        .and_then(Value::as_f64)
        .filter(|&f| f > 0.0 && f.is_finite())
        .map(|f| f.round() as u32);
    let bitrate_kbps = json_kbps(ctx.fmt.get("vbr")).or_else(|| json_kbps(ctx.fmt.get("tbr")));
    let ext = if ctx.ext.is_empty() {
        "mp4".to_owned()
    } else {
        ctx.ext.clone()
    };

    VideoStream {
        url: ctx.url.to_owned(),
        height,
        width,
        fps,
        codec: ctx.vcodec.to_owned(),
        bitrate_kbps,
        has_audio,
        ext,
        format_id: ctx.format_id.clone(),
    }
}

fn infer_audio_bitrate(ctx: &FormatContext<'_>, is_hls_audio_only: bool) -> Option<u32> {
    json_kbps(ctx.fmt.get("abr"))
        .or_else(|| json_kbps(ctx.fmt.get("tbr")))
        .or_else(|| {
            if !is_hls_audio_only {
                return None;
            }
            if ctx.format_note.contains("high") || ctx.format_id == "234" {
                Some(160)
            } else if ctx.format_note.contains("low") || ctx.format_id == "233" {
                Some(64)
            } else {
                Some(128)
            }
        })
}

fn build_audio_stream(
    ctx: &FormatContext<'_>,
    has_audio: bool,
    is_hls_audio_only: bool,
) -> AudioStream {
    let language = ctx
        .fmt
        .get("language")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let codec = if has_audio {
        ctx.acodec.to_owned()
    } else {
        "mp4a.hls".to_owned()
    };
    let ext = if ctx.ext.is_empty() {
        "m4a".to_owned()
    } else {
        ctx.ext.clone()
    };

    AudioStream {
        url: ctx.url.to_owned(),
        codec,
        bitrate_kbps: infer_audio_bitrate(ctx, is_hls_audio_only),
        language,
        ext,
        format_id: ctx.format_id.clone(),
    }
}

fn is_hls_audio_only_format(ctx: &FormatContext<'_>, has_video: bool, height: u32) -> bool {
    let acodec_explicitly_none = ctx
        .fmt
        .get("acodec")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("none"));
    let audio_ext_present = ctx
        .fmt
        .get("audio_ext")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));
    !has_video
        && !acodec_explicitly_none
        && height == 0
        && (ctx.protocol.contains("m3u8") || audio_ext_present)
}

fn classify_format(
    fmt: &Value,
    video_streams: &mut Vec<VideoStream>,
    audio_streams: &mut Vec<AudioStream>,
) {
    let Some(ctx) = parse_format_context(fmt) else {
        return;
    };

    let has_video = !ctx.vcodec.is_empty() && !ctx.vcodec.eq_ignore_ascii_case("none");
    let has_audio = !ctx.acodec.is_empty() && !ctx.acodec.eq_ignore_ascii_case("none");
    let height = fmt
        .get("height")
        .and_then(Value::as_u64)
        .map_or(0, |h| h as u32);
    let is_hls_audio_only = is_hls_audio_only_format(&ctx, has_video, height);

    if has_video && height > 0 {
        video_streams.push(build_video_stream(&ctx, height, has_audio));
    } else if (has_audio || is_hls_audio_only) && !has_video {
        audio_streams.push(build_audio_stream(&ctx, has_audio, is_hls_audio_only));
    }
}

fn parse_subtitle_map(map: &Value, is_auto_generated: bool) -> Vec<SubtitleTrack> {
    let Some(obj) = map.as_object() else {
        return Vec::new();
    };

    let mut tracks = Vec::new();
    for (lang_code, formats_val) in obj {
        let Some(formats) = formats_val.as_array() else {
            continue;
        };

        let chosen = pick_best_subtitle_format(formats);
        if let Some((ext, url, label)) = chosen {
            // Skip 150+ machine-translated `&tlang=` duplicates in `automatic_captions`
            // (keep original ASR captions plus English/Vietnamese convenience tracks).
            if is_auto_generated
                && url.contains("tlang=")
                && !matches!(lang_code.as_str(), "en" | "en-orig" | "vi")
            {
                continue;
            }
            tracks.push(SubtitleTrack {
                language_code: lang_code.clone(),
                label: label.unwrap_or_else(|| lang_code.clone()),
                url,
                is_auto_generated,
                ext,
            });
        }
    }

    tracks
}

fn pick_best_subtitle_format(formats: &[Value]) -> Option<(String, String, Option<String>)> {
    let mut best: Option<(u8, String, String, Option<String>)> = None;

    for item in formats {
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            continue;
        };
        if !is_http_url(url) {
            continue;
        }
        let ext = item
            .get("ext")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();

        let priority = match ext.as_str() {
            "vtt" => 3,
            "srt" => 2,
            "ttml" | "srv3" => 1,
            _ => 0,
        };
        if priority == 0 {
            continue;
        }

        let label = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned);

        match &best {
            None => best = Some((priority, ext, url.to_owned(), label)),
            Some((best_prio, _, _, _)) if priority > *best_prio => {
                best = Some((priority, ext, url.to_owned(), label));
            }
            _ => {}
        }
    }

    best.map(|(_, ext, url, label)| (ext, url, label))
}

fn parse_chapters(value: Option<&Value>) -> Vec<Chapter> {
    let Some(arr) = value.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut chapters = Vec::new();
    for item in arr {
        let Some(start_secs) = item.get("start_time").and_then(Value::as_f64) else {
            continue;
        };
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if title.is_empty() {
            continue;
        }
        let end_secs = item
            .get("end_time")
            .and_then(Value::as_f64)
            .filter(|&end| end > start_secs);
        chapters.push(Chapter {
            title,
            start_secs,
            end_secs,
        });
    }

    chapters.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    chapters
}

fn extract_headers(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(obj) = value.and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut headers: Vec<(String, String)> = obj
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|val| (k.clone(), val.to_owned())))
        .collect();
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    headers
}

fn json_kbps(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(Value::as_f64)
        .filter(|&v| v > 0.0 && v.is_finite())
        .map(|v| v.round() as u32)
}

fn is_http_url(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

fn find_in_path(binary: &Path) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(target_os = "windows")]
        if binary.extension().is_none() {
            let exe_candidate = dir.join(binary.with_extension("exe"));
            if is_executable_file(&exe_candidate) {
                return Some(exe_candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use rutube_core::StreamQuality;
    use serde_json::json;

    fn sample_yt_dlp_full_json() -> Value {
        json!({
            "id": "dQw4w9WgXcQ",
            "title": "Never Gonna Give You Up",
            "channel": "Rick Astley",
            "duration": 212.5,
            "thumbnail": "https://i.ytimg.com/vi/dQw4w9WgXcQ/maxresdefault.jpg",
            "http_headers": {
                "User-Agent": "Mozilla/5.0",
                "Accept-Language": "en-US"
            },
            "formats": [
                {
                    "format_id": "sb0",
                    "ext": "mhtml",
                    "vcodec": "images",
                    "acodec": "none",
                    "format_note": "storyboard",
                    "url": "https://i.ytimg.com/sb/dQw4w9WgXcQ/storyboard.mhtml"
                },
                {
                    "format_id": "drm_999",
                    "ext": "mp4",
                    "vcodec": "avc1.640028",
                    "acodec": "none",
                    "height": 1080,
                    "has_drm": true,
                    "url": "https://example.com/drm.mp4"
                },
                {
                    "format_id": "22",
                    "ext": "mp4",
                    "vcodec": "avc1.64001F",
                    "acodec": "mp4a.40.2",
                    "height": 720,
                    "width": 1280,
                    "fps": 30.0,
                    "tbr": 1950.4,
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=22"
                },
                {
                    "format_id": "299",
                    "ext": "mp4",
                    "vcodec": "avc1.64002a",
                    "acodec": "none",
                    "height": 1080,
                    "width": 1920,
                    "fps": 60.0,
                    "vbr": 4200.0,
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=299"
                },
                {
                    "format_id": "251",
                    "ext": "webm",
                    "vcodec": "none",
                    "acodec": "opus",
                    "abr": 160.2,
                    "language": "en",
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=251"
                }
            ],
            "subtitles": {
                "en": [
                    { "ext": "json3", "url": "https://example.com/en.json3", "name": "English" },
                    { "ext": "vtt", "url": "https://example.com/en.vtt", "name": "English" },
                    { "ext": "srt", "url": "https://example.com/en.srt", "name": "English" }
                ]
            },
            "automatic_captions": {
                "vi": [
                    { "ext": "srt", "url": "https://example.com/vi.srt", "name": "Vietnamese" }
                ]
            },
            "chapters": [
                { "title": "Intro", "start_time": 0.0, "end_time": 18.0 },
                { "title": "Chorus", "start_time": 18.0, "end_time": 60.0 }
            ]
        })
    }

    #[test]
    fn parses_yt_dlp_json_formats_subtitles_chapters_and_headers() {
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let sample = sample_yt_dlp_full_json();

        let resolved =
            parse_yt_dlp_json(&id, &sample.to_string()).unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(resolved.video_id, id);
        assert_eq!(resolved.title, "Never Gonna Give You Up");
        assert_eq!(resolved.channel_name, "Rick Astley");
        assert_eq!(resolved.duration_secs, Some(212.5));

        // Storyboard & DRM formats must be filtered out
        assert_eq!(resolved.video_streams.len(), 2);
        assert_eq!(resolved.audio_streams.len(), 1);

        let (v, a) = resolved
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected 1080p stream"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("299"));
        assert_eq!(a.map(|s| s.format_id.as_str()), Some("251"));

        // Subtitles prefer vtt over srt, manual sorted before auto
        assert_eq!(resolved.subtitles.len(), 2);
        assert_eq!(resolved.subtitles[0].language_code, "en");
        assert_eq!(resolved.subtitles[0].ext, "vtt");
        assert!(!resolved.subtitles[0].is_auto_generated);
        assert_eq!(resolved.subtitles[1].language_code, "vi");
        assert_eq!(resolved.subtitles[1].ext, "srt");
        assert!(resolved.subtitles[1].is_auto_generated);

        // Chapters
        assert_eq!(resolved.chapters.len(), 2);
        assert_eq!(resolved.chapters[0].title, "Intro");
        assert_eq!(resolved.chapters[1].end_secs, Some(60.0));

        // Headers
        assert_eq!(
            resolved.http_headers,
            vec![
                ("Accept-Language".to_owned(), "en-US".to_owned()),
                ("User-Agent".to_owned(), "Mozilla/5.0".to_owned()),
            ]
        );
    }

    #[test]
    fn rejects_yt_dlp_json_with_no_playable_streams() {
        let id = VideoId::parse("dQw4w9WgXcQ").unwrap_or_else(|e| panic!("{e}"));
        let sample = json!({
            "title": "Broken",
            "formats": [
                {
                    "format_id": "sb0",
                    "ext": "mhtml",
                    "vcodec": "images",
                    "url": "https://example.com/sb.mhtml"
                }
            ]
        });

        let err = parse_yt_dlp_json(&id, &sample.to_string());
        assert!(err.is_err());
    }

    #[test]
    fn custom_nonexistent_binary_path_returns_extractor_error() {
        let resolver = YtDlpResolver::new(Some(PathBuf::from("/nonexistent/path/to/yt-dlp")));
        assert!(resolver.discover_binary().is_err());
    }

    #[test]
    fn parses_hls_audio_with_null_acodec_and_filters_auto_translated_subtitles() {
        let id = VideoId::parse("sTmgaP2gYsk").unwrap_or_else(|e| panic!("{e}"));
        let sample = json!({
            "title": "HLS Audio + Subtitle Spam Test",
            "uploader": "Music Channel",
            "duration": 3600.0,
            "formats": [
                {
                    "format_id": "233",
                    "ext": "mp4",
                    "protocol": "m3u8_native",
                    "vcodec": "none",
                    "acodec": null,
                    "format_note": "Default, low",
                    "url": "https://manifest.googlevideo.com/api/manifest/hls_playlist/233/file/index.m3u8"
                },
                {
                    "format_id": "234",
                    "ext": "mp4",
                    "protocol": "m3u8_native",
                    "vcodec": "none",
                    "acodec": null,
                    "format_note": "Default, high",
                    "url": "https://manifest.googlevideo.com/api/manifest/hls_playlist/234/file/index.m3u8"
                },
                {
                    "format_id": "251",
                    "ext": "webm",
                    "protocol": "https",
                    "vcodec": "none",
                    "acodec": "opus",
                    "abr": 133.8,
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=251&c=TVHTML5"
                },
                {
                    "format_id": "270",
                    "ext": "mp4",
                    "protocol": "m3u8_native",
                    "height": 1080,
                    "width": 1920,
                    "fps": 30,
                    "vcodec": "avc1.640028",
                    "acodec": "none",
                    "tbr": 4700.0,
                    "url": "https://manifest.googlevideo.com/api/manifest/hls_playlist/270/file/index.m3u8"
                },
                {
                    "format_id": "137",
                    "ext": "mp4",
                    "protocol": "https",
                    "height": 1080,
                    "width": 1920,
                    "fps": 30,
                    "vcodec": "avc1.640028",
                    "acodec": "none",
                    "tbr": 1237.0,
                    "url": "https://rr1.googlevideo.com/videoplayback?itag=137&c=TVHTML5"
                }
            ],
            "automatic_captions": {
                "en-orig": [
                    { "ext": "vtt", "name": "English (Original)", "url": "https://www.youtube.com/api/timedtext?v=sTmgaP2gYsk&lang=en&fmt=vtt" }
                ],
                "vi": [
                    { "ext": "vtt", "name": "Vietnamese", "url": "https://www.youtube.com/api/timedtext?v=sTmgaP2gYsk&lang=en&tlang=vi&fmt=vtt" }
                ],
                "xh": [
                    { "ext": "vtt", "name": "Xhosa", "url": "https://www.youtube.com/api/timedtext?v=sTmgaP2gYsk&lang=en&tlang=xh&fmt=vtt" }
                ],
                "uz": [
                    { "ext": "vtt", "name": "Uzbek", "url": "https://www.youtube.com/api/timedtext?v=sTmgaP2gYsk&lang=en&tlang=uz&fmt=vtt" }
                ]
            }
        });

        let resolved =
            parse_yt_dlp_json(&id, &sample.to_string()).unwrap_or_else(|e| panic!("{e}"));

        // Must capture both HLS audio tracks (233 & 234) plus 251
        assert_eq!(resolved.audio_streams.len(), 3);

        // Selection must prefer HLS video (270) + high-quality HLS audio (234) over c=TVHTML5 251!
        let (v, a) = resolved
            .select_streams(StreamQuality::P1080)
            .unwrap_or_else(|| panic!("expected HLS video+audio pair"));
        assert_eq!(v.map(|s| s.format_id.as_str()), Some("270"));
        assert_eq!(a.map(|s| s.format_id.as_str()), Some("234"));

        // Machine-translated `xh` and `uz` must be filtered out; `en-orig` and `vi` kept
        let langs: Vec<&str> = resolved
            .subtitles
            .iter()
            .map(|s| s.language_code.as_str())
            .collect();
        assert_eq!(langs, vec!["en-orig", "vi"]);
    }

    #[test]
    fn describes_members_only_and_private_yt_dlp_outputs_clearly() {
        let vid = VideoId::parse("bpYRN289LD8").unwrap_or_else(|e| panic!("{e}"));
        let members = r#"{"title":"Members","availability":"subscriber_only","formats":[]}"#;
        let err = parse_yt_dlp_json(&vid, members)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("Members-only"), "got: {err}");
        assert!(err.contains("cookies.txt"), "got: {err}");

        let upcoming = r#"{"title":"Premiere","live_status":"is_upcoming","formats":[]}"#;
        let err = parse_yt_dlp_json(&vid, upcoming)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("has not started yet"), "got: {err}");
    }

    #[test]
    fn computes_bundled_macos_app_sidecar_candidates() {
        let exe = Path::new("/Applications/RuTube.app/Contents/MacOS/rutube-app");
        let candidates = bundled_yt_dlp_candidates(exe);
        assert_eq!(
            candidates,
            vec![
                PathBuf::from("/Applications/RuTube.app/Contents/MacOS/yt-dlp"),
                PathBuf::from("/Applications/RuTube.app/Contents/Resources/bin/yt-dlp"),
            ]
        );
    }

    #[test]
    fn discovers_js_runtime_sidecar_next_to_yt_dlp() {
        let dir = std::env::temp_dir().join(format!("rutube-jsrt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let yt_dlp = dir.join("yt-dlp");
        let qjs = dir.join("qjs");
        std::fs::write(&yt_dlp, b"").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&qjs, b"").unwrap_or_else(|e| panic!("{e}"));

        let found = discover_js_runtime(&yt_dlp);
        assert_eq!(found, Some(("quickjs", qjs.clone())));
        assert_eq!(
            format_js_runtime_arg("quickjs", &qjs),
            format!("quickjs:{}", qjs.display())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn computes_available_at_wait_duration_for_delayed_streams() {
        let now = 1_797_706_638_i64;
        let delayed = json!({
            "formats": [
                { "format_id": "sb0", "protocol": "mhtml", "ext": "mhtml", "url": "https://i.ytimg.com/sb" },
                { "format_id": "96", "protocol": "m3u8_native", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "url": "https://manifest.googlevideo.com/index.m3u8", "available_at": now + 5 }
            ]
        });
        assert_eq!(
            available_at_wait_duration(&delayed, now),
            Some(Duration::from_millis(5_500))
        );

        let immediate = json!({
            "formats": [
                { "format_id": "96", "protocol": "m3u8_native", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "url": "https://manifest.googlevideo.com/index.m3u8" },
                { "format_id": "137", "protocol": "https", "ext": "mp4", "vcodec": "avc1", "acodec": "none", "url": "https://rr1.googlevideo.com/v", "available_at": now + 6 }
            ]
        });
        assert_eq!(available_at_wait_duration(&immediate, now), None);

        let expired = json!({
            "formats": [
                { "format_id": "96", "protocol": "m3u8_native", "ext": "mp4", "vcodec": "avc1", "acodec": "mp4a", "url": "https://manifest.googlevideo.com/index.m3u8", "available_at": now - 2 }
            ]
        });
        assert_eq!(available_at_wait_duration(&expired, now), None);
    }

    #[test]
    fn parses_yt_dlp_download_progress_lines() {
        let mid = parse_download_progress_line("RUTUBE_PROG:  42.5%| 5.20MiB/s|00:12")
            .unwrap_or_else(|| panic!("expected progress"));
        assert_eq!(mid.percent, Some(42.5));
        assert_eq!(mid.speed.as_deref(), Some("5.20MiB/s"));
        assert_eq!(mid.eta.as_deref(), Some("00:12"));

        let na = parse_download_progress_line("RUTUBE_PROG: 100.0%|Unknown B/s|NA")
            .unwrap_or_else(|| panic!("expected 100% progress"));
        assert_eq!(na.percent, Some(100.0));
        assert_eq!(na.speed, None);
        assert_eq!(na.eta, None);

        assert_eq!(parse_download_progress_line("[download] Destination: video.mp4"), None);
    }
}
