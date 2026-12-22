//! In-app updates from GitHub Releases.
//!
//! The release workflow publishes one portable archive per platform
//! (`RuTube-<tag>-macos-arm64.zip` with `RuTube.app`, `RuTube-<tag>-windows-x86_64.zip`
//! and `RuTube-<tag>-linux-x86_64.tar.gz` with the executable and its sidecars) plus
//! `SHA256SUMS.txt`. Updating is:
//!
//! 1. [`fetch_latest`]: read `releases/latest` and pick this platform's archive.
//! 2. [`download_asset`]: stream it to a temp file and check its SHA-256 against the
//!    digest GitHub's API gives (or `SHA256SUMS.txt`); a mismatch is never unpacked.
//! 3. [`stage`]: unpack it with the system's own tool (`ditto` / `tar`) into a hidden
//!    `.rutube-update` folder next to the install, so every later move is a same-volume
//!    rename (and a folder the user cannot write to is found out before anything moves).
//! 4. [`apply`]: move each installed file (or the `.app`) aside into that folder and the
//!    new one into its place. A running executable or loaded DLL can be renamed on every
//!    platform, so this works while the app runs; any failure moves everything back.
//! 5. [`relaunch`] the new copy; the caller then quits. The next start removes the
//!    staging folder with the old files ([`cleanup_previous_update`]).
//!
//! Development builds (run from `target/`) never update themselves unless
//! `RUTUBE_UPDATE_FORCE=1` is set.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context as _, anyhow, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const REPO: &str = "KirsiYin/rutube";
const STAGING_DIR: &str = ".rutube-update";
const OLD_DIR: &str = "old";
const SUMS_ASSET: &str = "SHA256SUMS.txt";
const DOWNLOAD_SUBDIR: &str = "update";
const DOWNLOAD_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// What the Settings › Updates row shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
        downloaded: u64,
    },
    Ready {
        release: ReleaseInfo,
        staged: PathBuf,
    },
    Installing,
    /// A newer release exists but this copy cannot replace itself (development build, no
    /// archive for this platform, or a folder it cannot write to): link to the release page.
    Manual {
        release: ReleaseInfo,
        reason: String,
    },
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub page_url: String,
    pub asset: Option<AssetInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssetInfo {
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lowercase hex SHA-256, from the API's `digest` or `SHA256SUMS.txt`.
    pub sha256: Option<String>,
}

/// This build's archive suffix, as `release.yml` names it.
pub fn target_suffix() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some("macos-arm64.zip")
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some("windows-x86_64.zip")
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some("linux-x86_64.tar.gz")
    } else {
        None
    }
}

pub fn expected_asset_name(tag: &str, suffix: &str) -> String {
    format!("RuTube-{tag}-{suffix}")
}

/// `v1.2.3` / `1.2.3-beta.1` → numeric parts and whether it is a prerelease.
fn parse_version(s: &str) -> Option<(Vec<u64>, bool)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match s.split_once(['-', '+']) {
        Some((c, rest)) => (c, !rest.is_empty() && s.as_bytes()[c.len()] == b'-'),
        None => (s, false),
    };
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    let mut parts = parts.filter(|p| !p.is_empty())?;
    while parts.len() < 3 {
        parts.push(0);
    }
    Some((parts, pre))
}

/// Whether `candidate` is a newer version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let (Some((a, a_pre)), Some((b, b_pre))) = (parse_version(candidate), parse_version(current))
    else {
        return false;
    };
    match a.cmp(&b) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        // Same numbers: a release is newer than its prerelease.
        std::cmp::Ordering::Equal => b_pre && !a_pre,
    }
}

/// Picks the release's version, notes and this platform's archive from the API's JSON.
pub fn parse_release(json: &Value, suffix: Option<&str>) -> Option<ReleaseInfo> {
    let tag = json.get("tag_name")?.as_str()?.to_owned();
    if json.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let version = tag.trim_start_matches(['v', 'V']).to_owned();
    let asset = suffix.and_then(|suffix| {
        let wanted = expected_asset_name(&tag, suffix);
        json.get("assets")?
            .as_array()?
            .iter()
            .find(|a| a.get("name").and_then(Value::as_str) == Some(wanted.as_str()))
            .and_then(|a| {
                Some(AssetInfo {
                    name: wanted.clone(),
                    url: a.get("browser_download_url")?.as_str()?.to_owned(),
                    size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
                    sha256: a
                        .get("digest")
                        .and_then(Value::as_str)
                        .and_then(|d| d.strip_prefix("sha256:"))
                        .filter(|h| is_sha256_hex(h))
                        .map(str::to_ascii_lowercase),
                })
            })
    });
    Some(ReleaseInfo {
        version,
        tag,
        notes: json
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        page_url: json.get("html_url").and_then(Value::as_str).map_or_else(
            || format!("https://github.com/{REPO}/releases/latest"),
            ToOwned::to_owned,
        ),
        asset,
    })
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The hash of `name` in `sha256sum` output (`<hex>  <name>` or `<hex> *<name>`).
pub fn parse_sha256sums(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && is_sha256_hex(hash)).then(|| hash.to_ascii_lowercase())
    })
}

fn http_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("RuTube-Updater/{}", current_version()))
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(DOWNLOAD_READ_TIMEOUT)
        .build()
        .context("building HTTP client")
}

/// Reads the latest published release (drafts and prereleases are not `latest`).
pub async fn fetch_latest() -> anyhow::Result<ReleaseInfo> {
    let client = http_client()?;
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .timeout(API_TIMEOUT)
        .send()
        .await
        .context("contacting GitHub")?;
    let status = resp.status();
    if status.as_u16() == 403 || status.as_u16() == 429 {
        bail!("GitHub rate limit reached; try again later");
    }
    if status.as_u16() == 404 {
        bail!("no published release found");
    }
    if !status.is_success() {
        bail!("GitHub returned HTTP {status}");
    }
    let json: Value = resp.json().await.context("reading release info")?;
    let mut release = parse_release(&json, target_suffix())
        .ok_or_else(|| anyhow!("unexpected release format"))?;

    // Assets uploaded before GitHub computed digests have none: use SHA256SUMS.txt.
    if let Some(asset) = release.asset.as_mut()
        && asset.sha256.is_none()
        && let Some(sums_url) = json
            .get("assets")
            .and_then(Value::as_array)
            .and_then(|a| {
                a.iter()
                    .find(|x| x.get("name").and_then(Value::as_str) == Some(SUMS_ASSET))
            })
            .and_then(|x| x.get("browser_download_url"))
            .and_then(Value::as_str)
    {
        let text = client
            .get(sums_url)
            .timeout(API_TIMEOUT)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        asset.sha256 = parse_sha256sums(&text, &asset.name);
    }
    Ok(release)
}

/// Per-user private directory where downloaded release archives are stored before staging.
fn download_dir() -> PathBuf {
    if let Some(dirs) = directories::ProjectDirs::from("dev", "rutube", "RuTube") {
        dirs.cache_dir().join(DOWNLOAD_SUBDIR)
    } else {
        std::env::temp_dir().join(format!("rutube-update-{}", std::process::id()))
    }
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// Downloads `asset` into the user's private cache folder, verifying its SHA-256.
/// `progress` counts downloaded bytes.
pub async fn download_asset(
    asset: &AssetInfo,
    progress: Arc<AtomicU64>,
) -> anyhow::Result<PathBuf> {
    use std::io::Write as _;

    let expected = asset.sha256.clone().ok_or_else(|| {
        anyhow!(
            "the release has no checksum for {}; not installing it",
            asset.name
        )
    })?;
    let dir = download_dir();
    create_private_dir(&dir)?;
    let file_name = Path::new(&asset.name)
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| anyhow!("bad asset name"))?;
    let dest = dir.join(file_name);
    let part = dir.join(format!("{file_name}.part"));

    let client = http_client()?;
    let mut resp = client
        .get(&asset.url)
        .send()
        .await
        .context("starting download")?
        .error_for_status()
        .context("downloading update")?;
    let mut file = std::fs::File::create(&part)?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let stream_res: anyhow::Result<()> = async {
        while let Some(chunk) = resp.chunk().await.context("downloading update")? {
            hasher.update(&chunk);
            file.write_all(&chunk)?;
            total += chunk.len() as u64;
            progress.store(total, Ordering::Relaxed);
        }
        file.sync_all()?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(err) = stream_res {
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }

    let actual = hex(&hasher.finalize());
    if actual != expected {
        let _ = std::fs::remove_file(&part);
        bail!(
            "checksum mismatch for {} (expected {expected}, got {actual})",
            asset.name
        );
    }
    std::fs::rename(&part, &dest)?;
    Ok(dest)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// How this copy is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallLayout {
    /// `…/RuTube.app/Contents/MacOS/<exe>`: the whole bundle is replaced.
    MacBundle { bundle: PathBuf, exe_name: String },
    /// A folder with the executable and its sidecars (`libmpv-2.dll`, `yt-dlp`).
    Portable { dir: PathBuf, exe_name: String },
}

impl InstallLayout {
    /// The folder the staging area goes in: beside the install, on the same volume.
    fn staging_dir(&self) -> PathBuf {
        match self {
            Self::MacBundle { bundle, .. } => bundle
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(STAGING_DIR),
            Self::Portable { dir, .. } => dir.join(STAGING_DIR),
        }
    }
}

/// Strips Windows' `\\?\` extended-length prefix from canonicalized drive paths
/// (`\\?\C:\...` → `C:\...`) so external tools like `tar.exe` and `current_dir` accept them.
fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    if let Some(rest) = s.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
        && rest.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(rest);
    }
    path
}

/// Works out the layout from the running executable, refusing development builds.
pub fn detect_layout() -> Result<InstallLayout, String> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map(strip_windows_verbatim_prefix)
        .map_err(|e| format!("cannot locate the running app: {e}"))?;
    let forced = rutube_core::env_flag_enabled("RUTUBE_UPDATE_FORCE");
    layout_for(&exe, forced)
}

fn layout_for(exe: &Path, forced: bool) -> Result<InstallLayout, String> {
    let names: Vec<String> = exe
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let in_target = names
        .windows(2)
        .any(|w| w[0] == "target" && matches!(w[1].as_str(), "debug" | "release"));
    if in_target && !forced {
        return Err("development build (run from target/); download releases manually".to_owned());
    }
    let exe_name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "cannot read the executable name".to_owned())?;
    let dir = exe
        .parent()
        .ok_or_else(|| "cannot read the install folder".to_owned())?;

    if cfg!(target_os = "macos") || forced {
        let contents = dir.parent();
        let bundle = contents.and_then(Path::parent);
        if dir.file_name().is_some_and(|n| n == "MacOS")
            && contents
                .and_then(Path::file_name)
                .is_some_and(|n| n == "Contents")
            && let Some(bundle) = bundle.filter(|b| b.extension().is_some_and(|e| e == "app"))
        {
            return Ok(InstallLayout::MacBundle {
                bundle: bundle.to_path_buf(),
                exe_name,
            });
        }
    }
    if cfg!(target_os = "macos") && !forced {
        return Err("not running from an .app bundle".to_owned());
    }
    Ok(InstallLayout::Portable {
        dir: dir.to_path_buf(),
        exe_name,
    })
}

/// Unpacks `archive` into the staging folder beside the install. Returns that folder.
pub fn stage(archive: &Path, layout: &InstallLayout) -> anyhow::Result<PathBuf> {
    let staging = layout.staging_dir();
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .with_context(|| format!("clearing {}", staging.display()))?;
    }
    std::fs::create_dir_all(&staging).with_context(|| {
        format!(
            "cannot write next to the app ({}); move it to a folder you own or update manually",
            staging.display()
        )
    })?;

    let status = extract_command(archive, &staging)
        .status()
        .context("running the unpack tool")?;
    if !status.success() {
        bail!("unpacking the update failed ({status})");
    }

    // The new copy must have what we are about to replace.
    let main = match layout {
        InstallLayout::MacBundle { bundle, exe_name } => {
            let app = bundle
                .file_name()
                .ok_or_else(|| anyhow!("bad bundle path"))?;
            let staged_app = staged_bundle(&staging, app)?;
            staged_app.join("Contents").join("MacOS").join(exe_name)
        }
        InstallLayout::Portable { exe_name, .. } => staging.join(exe_name),
    };
    if !main.is_file() {
        bail!("the update archive does not contain {}", main.display());
    }
    Ok(staging)
}

/// The `.app` in the staging folder: the same name as the installed one, or the only one.
fn staged_bundle(staging: &Path, app_name: &std::ffi::OsStr) -> anyhow::Result<PathBuf> {
    let same = staging.join(app_name);
    if same.is_dir() {
        return Ok(same);
    }
    let apps: Vec<PathBuf> = std::fs::read_dir(staging)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "app") && p.is_dir())
        .collect();
    match apps.as_slice() {
        [one] => Ok(one.clone()),
        _ => bail!("the update archive has no app bundle"),
    }
}

fn extract_command(archive: &Path, dest: &Path) -> Command {
    if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/ditto");
        c.arg("-x").arg("-k").arg(archive).arg(dest);
        c
    } else if cfg!(windows) {
        // Windows 10+ ships bsdtar, which reads .zip; a `tar` earlier in PATH (Git's GNU
        // tar) would not, so the system one is named in full.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut c = Command::new(PathBuf::from(root).join("System32").join("tar.exe"));
        c.arg("-xf").arg(archive).arg("-C").arg(dest);
        c
    } else {
        let mut c = Command::new("tar");
        c.arg("-xzf").arg(archive).arg("-C").arg(dest);
        c
    }
}

/// Swaps the staged copy in. On any error every file is moved back.
pub fn apply(layout: &InstallLayout, staging: &Path) -> anyhow::Result<()> {
    let old = staging.join(OLD_DIR);
    std::fs::create_dir_all(&old)?;
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new(); // (from, to) done so far
    let result = match layout {
        InstallLayout::MacBundle { bundle, .. } => (|| {
            let app = bundle
                .file_name()
                .ok_or_else(|| anyhow!("bad bundle path"))?;
            let staged = staged_bundle(staging, app)?;
            let aside = old.join(app);
            rename_logged(bundle, &aside, &mut moves)?;
            rename_logged(&staged, bundle, &mut moves)?;
            Ok(())
        })(),
        InstallLayout::Portable { dir, .. } => (|| {
            for entry in std::fs::read_dir(staging)? {
                let path = entry?.path();
                if !path.is_file() {
                    continue; // only top-level files: the executable and its sidecars
                }
                let Some(name) = path.file_name() else {
                    continue;
                };
                let target = dir.join(name);
                if target.exists() {
                    rename_logged(&target, &old.join(name), &mut moves)?;
                }
                rename_logged(&path, &target, &mut moves)?;
            }
            Ok(())
        })(),
    };
    if let Err(err) = result {
        for (from, to) in moves.iter().rev() {
            if let Err(e) = std::fs::rename(to, from) {
                tracing::error!("update rollback: could not move {} back: {e}", to.display());
            }
        }
        return Err(err);
    }
    Ok(())
}

fn rename_logged(
    from: &Path,
    to: &Path,
    moves: &mut Vec<(PathBuf, PathBuf)>,
) -> anyhow::Result<()> {
    std::fs::rename(from, to)
        .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
    moves.push((from.to_path_buf(), to.to_path_buf()));
    Ok(())
}

/// Starts the copy now installed. The caller quits right after.
pub fn relaunch(layout: &InstallLayout) -> anyhow::Result<()> {
    match layout {
        InstallLayout::MacBundle { bundle, .. } => {
            Command::new("/usr/bin/open")
                .arg("-n")
                .arg(bundle)
                .spawn()
                .context("starting the new version")?;
        }
        InstallLayout::Portable { dir, exe_name } => {
            Command::new(dir.join(exe_name))
                .current_dir(dir)
                .spawn()
                .context("starting the new version")?;
        }
    }
    Ok(())
}

/// Removes what an earlier update left behind (the staging folder with the old files) and
/// the downloaded archives.
pub fn cleanup_previous_update() {
    if let Ok(layout) = detect_layout() {
        let staging = layout.staging_dir();
        if staging.exists()
            && let Err(e) = std::fs::remove_dir_all(&staging)
        {
            // On Windows the previous process may still be exiting; next start tries again.
            tracing::debug!("could not remove {}: {e}", staging.display());
        }
    }
    let _ = std::fs::remove_dir_all(download_dir());
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("rutube-update"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compares_versions() {
        assert!(is_newer("v0.1.4", "0.1.3"));
        assert!(is_newer("0.2.0", "0.1.99"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("v0.1.3", "0.1.3"));
        assert!(!is_newer("0.1.2", "0.1.3"));
        assert!(is_newer("0.1.3", "0.1.3-beta.2"));
        assert!(!is_newer("0.1.3-beta.2", "0.1.3"));
        assert!(!is_newer("garbage", "0.1.3"));
    }

    fn release_json() -> Value {
        json!({
            "tag_name": "v0.1.4",
            "html_url": "https://github.com/KirsiYin/rutube/releases/tag/v0.1.4",
            "body": "Fixes",
            "draft": false,
            "assets": [
                {"name": "RuTube-v0.1.4-macos-arm64.zip", "size": 10, "browser_download_url": "https://example.com/mac.zip",
                 "digest": "sha256:ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789"},
                {"name": "RuTube-v0.1.4-linux-x86_64.tar.gz", "size": 20, "browser_download_url": "https://example.com/linux.tgz", "digest": null},
                {"name": "SHA256SUMS.txt", "size": 1, "browser_download_url": "https://example.com/sums"}
            ]
        })
    }

    #[test]
    fn parses_release_and_picks_platform_asset() {
        let r = parse_release(&release_json(), Some("macos-arm64.zip"))
            .unwrap_or_else(|| panic!("release"));
        assert_eq!(r.version, "0.1.4");
        assert_eq!(r.notes, "Fixes");
        let a = r.asset.unwrap_or_else(|| panic!("asset"));
        assert_eq!(a.url, "https://example.com/mac.zip");
        assert_eq!(
            a.sha256.as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );

        let linux = parse_release(&release_json(), Some("linux-x86_64.tar.gz"))
            .unwrap_or_else(|| panic!("release"));
        assert_eq!(
            linux.asset.and_then(|a| a.sha256),
            None,
            "null digest → SHA256SUMS fallback"
        );

        let none = parse_release(&release_json(), Some("windows-x86_64.zip"))
            .unwrap_or_else(|| panic!("release"));
        assert_eq!(none.asset, None);
    }

    #[test]
    fn skips_draft_releases() {
        let mut j = release_json();
        j["draft"] = json!(true);
        assert_eq!(parse_release(&j, None), None);
    }

    #[test]
    fn reads_sha256sums_lines() {
        let h = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let text = format!("{h}  RuTube-v0.1.4-linux-x86_64.tar.gz\n{h} *other.zip\n");
        assert_eq!(
            parse_sha256sums(&text, "RuTube-v0.1.4-linux-x86_64.tar.gz").as_deref(),
            Some(h)
        );
        assert_eq!(parse_sha256sums(&text, "other.zip").as_deref(), Some(h));
        assert_eq!(parse_sha256sums(&text, "missing"), None);
    }

    #[test]
    fn refuses_development_builds() {
        let exe = Path::new("/home/u/rutube/target/release/rutube-app");
        assert!(layout_for(exe, false).is_err());
    }

    #[test]
    fn detects_mac_bundle_layout() {
        let exe = Path::new("/Applications/RuTube.app/Contents/MacOS/rutube-app");
        // `forced` lets the bundle check run on any OS in tests.
        assert_eq!(
            layout_for(exe, true),
            Ok(InstallLayout::MacBundle {
                bundle: PathBuf::from("/Applications/RuTube.app"),
                exe_name: "rutube-app".to_owned(),
            })
        );
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rutube-upd-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap_or_else(|e| panic!("{e}"));
        d
    }

    #[test]
    fn applies_portable_update_and_keeps_old_files_aside() {
        let dir = scratch("apply");
        std::fs::write(dir.join("rutube-app"), b"old").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("yt-dlp"), b"old-ytdlp").unwrap_or_else(|e| panic!("{e}"));
        let layout = InstallLayout::Portable {
            dir: dir.clone(),
            exe_name: "rutube-app".to_owned(),
        };
        let staging = layout.staging_dir();
        std::fs::create_dir_all(&staging).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(staging.join("rutube-app"), b"new").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(staging.join("yt-dlp"), b"new-ytdlp").unwrap_or_else(|e| panic!("{e}"));

        apply(&layout, &staging).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            std::fs::read(dir.join("rutube-app")).ok().as_deref(),
            Some(&b"new"[..])
        );
        assert_eq!(
            std::fs::read(dir.join("yt-dlp")).ok().as_deref(),
            Some(&b"new-ytdlp"[..])
        );
        assert_eq!(
            std::fs::read(staging.join(OLD_DIR).join("rutube-app"))
                .ok()
                .as_deref(),
            Some(&b"old"[..])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_flag_rejects_falsy_values() {
        assert!(rutube_core::is_truthy_env_value("1"));
        assert!(rutube_core::is_truthy_env_value("true"));
        assert!(rutube_core::is_truthy_env_value("YES"));
        assert!(!rutube_core::is_truthy_env_value(""));
        assert!(!rutube_core::is_truthy_env_value("   "));
        assert!(!rutube_core::is_truthy_env_value("0"));
        assert!(!rutube_core::is_truthy_env_value("false"));
        assert!(!rutube_core::is_truthy_env_value("NO"));
        assert!(!rutube_core::is_truthy_env_value("off"));
    }

    #[test]
    fn strips_windows_verbatim_drive_prefix_only() {
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\me\RuTube\rutube-app.exe")),
            PathBuf::from(r"C:\Users\me\RuTube\rutube-app.exe")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\rutube-app.exe")),
            PathBuf::from(r"\\?\UNC\server\share\rutube-app.exe")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from("/Applications/RuTube.app")),
            PathBuf::from("/Applications/RuTube.app")
        );
    }

    #[test]
    fn applies_mac_bundle_update_and_preserves_custom_bundle_name() {
        let work = scratch("mac-apply");
        let installed = work.join("MyRuTube.app");
        let installed_exe = installed.join("Contents").join("MacOS").join("rutube-app");
        std::fs::create_dir_all(installed_exe.parent().unwrap_or(&installed))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&installed_exe, b"old-mac").unwrap_or_else(|e| panic!("{e}"));

        let layout = InstallLayout::MacBundle {
            bundle: installed.clone(),
            exe_name: "rutube-app".to_owned(),
        };
        let staging = layout.staging_dir();
        let staged_exe = staging
            .join("RuTube.app")
            .join("Contents")
            .join("MacOS")
            .join("rutube-app");
        std::fs::create_dir_all(staged_exe.parent().unwrap_or(&staging))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&staged_exe, b"new-mac").unwrap_or_else(|e| panic!("{e}"));

        apply(&layout, &staging).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            std::fs::read(&installed_exe).ok().as_deref(),
            Some(&b"new-mac"[..])
        );
        assert_eq!(
            std::fs::read(
                staging
                    .join(OLD_DIR)
                    .join("MyRuTube.app")
                    .join("Contents")
                    .join("MacOS")
                    .join("rutube-app")
            )
            .ok()
            .as_deref(),
            Some(&b"old-mac"[..])
        );
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn rolls_back_portable_update_when_a_move_fails() {
        let dir = scratch("rollback");
        let layout = InstallLayout::Portable {
            dir: dir.clone(),
            exe_name: "f0".to_owned(),
        };
        let staging = layout.staging_dir();
        std::fs::create_dir_all(&staging).unwrap_or_else(|e| panic!("{e}"));

        // Multiple files ensure earlier moves succeed before the blocked move fails.
        for i in 0..8 {
            let name = format!("f{i}");
            std::fs::write(dir.join(&name), format!("old-{i}")).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(staging.join(&name), format!("new-{i}"))
                .unwrap_or_else(|e| panic!("{e}"));
        }
        // Pre-create a non-empty directory at `old/f4` so renaming file `dir/f4` onto it fails.
        let blocker = staging.join(OLD_DIR).join("f4");
        std::fs::create_dir_all(&blocker).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(blocker.join("keep"), b"x").unwrap_or_else(|e| panic!("{e}"));

        assert!(apply(&layout, &staging).is_err());
        for i in 0..8 {
            let name = format!("f{i}");
            assert_eq!(
                std::fs::read_to_string(dir.join(&name)).ok().as_deref(),
                Some(format!("old-{i}").as_str()),
                "{name} must be rolled back to its original contents"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stages_a_macos_zip_bundle_and_checks_its_contents() {
        let work = scratch("stage-mac");
        let src_app = work.join("src").join("RuTube.app");
        let src_exe = src_app.join("Contents").join("MacOS").join("rutube-app");
        std::fs::create_dir_all(src_exe.parent().unwrap_or(&src_app))
            .unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(&src_exe, b"new-bin").unwrap_or_else(|e| panic!("{e}"));

        let archive = work.join("RuTube.zip");
        let ok = Command::new("/usr/bin/ditto")
            .arg("-c")
            .arg("-k")
            .arg("--keepParent")
            .arg(&src_app)
            .arg(&archive)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);

        let install_bundle = work.join("install").join("RuTube.app");
        std::fs::create_dir_all(&install_bundle).unwrap_or_else(|e| panic!("{e}"));
        let good = InstallLayout::MacBundle {
            bundle: install_bundle.clone(),
            exe_name: "rutube-app".to_owned(),
        };
        let staging = stage(&archive, &good).unwrap_or_else(|e| panic!("{e}"));
        assert!(
            staging
                .join("RuTube.app")
                .join("Contents")
                .join("MacOS")
                .join("rutube-app")
                .is_file()
        );

        let wrong = InstallLayout::MacBundle {
            bundle: install_bundle,
            exe_name: "other-app".to_owned(),
        };
        assert!(stage(&archive, &wrong).is_err());
        let _ = std::fs::remove_dir_all(&work);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn stages_a_tarball_and_checks_its_contents() {
        let work = scratch("stage");
        let src = work.join("src");
        std::fs::create_dir_all(&src).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(src.join("rutube-app"), b"new").unwrap_or_else(|e| panic!("{e}"));
        let archive = work.join("a.tar.gz");
        let ok = Command::new("tar")
            .arg("-C")
            .arg(&src)
            .arg("-czf")
            .arg(&archive)
            .arg("rutube-app")
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok);

        let install = work.join("install");
        std::fs::create_dir_all(&install).unwrap_or_else(|e| panic!("{e}"));
        let good = InstallLayout::Portable {
            dir: install.clone(),
            exe_name: "rutube-app".to_owned(),
        };
        let staging = stage(&archive, &good).unwrap_or_else(|e| panic!("{e}"));
        assert!(staging.join("rutube-app").is_file());

        let wrong = InstallLayout::Portable {
            dir: install,
            exe_name: "other-app".to_owned(),
        };
        assert!(stage(&archive, &wrong).is_err());
        let _ = std::fs::remove_dir_all(&work);
    }
}
