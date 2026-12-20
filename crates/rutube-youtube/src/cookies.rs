use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rutube_core::{CookieBrowser, CoreError, Result};
use tokio::process::Command;

const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";
const COOKIE_EXPORT_TIMEOUT: Duration = Duration::from_secs(30);

/// Active cookie source passed to `yt-dlp` and used to build `InnerTube` session headers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CookieSource {
    #[default]
    None,
    Browser {
        browser: CookieBrowser,
        profile: Option<String>,
    },
    File(PathBuf),
}

impl CookieSource {
    pub fn from_settings(
        browser: CookieBrowser,
        profile: Option<&str>,
        custom_file: Option<&str>,
    ) -> Self {
        match browser {
            CookieBrowser::None => Self::None,
            CookieBrowser::CustomFile => custom_file
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or(Self::None, |s| Self::File(expand_tilde_path(s))),
            other => Self::Browser {
                browser: other,
                profile: profile
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
            },
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Formats the `--cookies-from-browser` value (e.g. `chrome` or `chrome:Profile 1`).
    pub fn yt_dlp_browser_spec(&self) -> Option<String> {
        match self {
            Self::Browser { browser, profile } => {
                let base = browser.yt_dlp_arg()?;
                match profile.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(prof) => sanitize_profile_name(prof)
                        .ok()
                        .map(|safe| format!("{base}:{safe}")),
                    None => Some(base.to_owned()),
                }
            }
            Self::None | Self::File(_) => None,
        }
    }
}

/// Validates and normalizes a browser profile name for safe use in `yt-dlp --cookies-from-browser`.
pub fn sanitize_profile_name(profile: &str) -> Result<String> {
    let trimmed = profile.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '+' | '/' | '\\' | '\0'))
    {
        return Err(CoreError::Extractor(format!(
            "invalid browser profile name: `{trimmed}`"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Parsed `YouTube` session cookies capable of authenticating `InnerTube` requests.
#[derive(Debug, Clone, Default)]
pub struct YouTubeCookieJar {
    cookies: BTreeMap<String, String>,
    source_path: Option<PathBuf>,
}

impl YouTubeCookieJar {
    /// Parses a standard Netscape `cookies.txt` file and keeps `YouTube`-scoped cookies.
    pub fn from_netscape_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).map_err(|e| {
            CoreError::Extractor(format!("failed to read cookies file `{}`: {e}", path.display()))
        })?;
        let mut jar = Self::from_netscape_str(&raw)?;
        jar.source_path = Some(path.to_path_buf());
        Ok(jar)
    }

    /// Parses Netscape `cookies.txt` content into a `YouTubeCookieJar`.
    pub fn from_netscape_str(contents: &str) -> Result<Self> {
        let mut cookies = BTreeMap::new();
        for line in contents.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Support `#HttpOnly_` prefixed Netscape cookie lines used by curl / yt-dlp.
            let effective = if let Some(rest) = trimmed.strip_prefix("#HttpOnly_") {
                rest
            } else if trimmed.starts_with('#') {
                continue;
            } else {
                trimmed
            };

            let parts: Vec<&str> = effective.split('\t').collect();
            if parts.len() < 7 {
                continue;
            }
            let domain = parts[0].trim().to_ascii_lowercase();
            let path = parts[2].trim();
            let name = parts[5].trim();
            let value = parts[6].trim();
            if name.is_empty() || value.is_empty() {
                continue;
            }
            let root_path = path.is_empty() || path == "/";
            if is_youtube_domain(&domain) && root_path && !name.starts_with("ST-") {
                cookies.insert(name.to_owned(), value.to_owned());
            }
        }

        if cookies.is_empty() {
            return Err(CoreError::Extractor(
                "no YouTube cookies found in cookie file (make sure you are signed in to youtube.com)"
                    .to_owned(),
            ));
        }

        Ok(Self {
            cookies,
            source_path: None,
        })
    }

    /// Returns the number of parsed `YouTube` cookies.
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// Returns the `SAPISID` (or `__Secure-3PAPISID`) token required for `SAPISIDHASH`.
    pub fn sapisid(&self) -> Option<&str> {
        self.cookies
            .get("SAPISID")
            .or_else(|| self.cookies.get("__Secure-3PAPISID"))
            .or_else(|| self.cookies.get("__Secure-1PAPISID"))
            .map(String::as_str)
    }

    /// Returns `true` when the cookie jar contains a signed-in Google/YouTube `SAPISID`.
    pub fn is_authenticated(&self) -> bool {
        self.sapisid().is_some()
    }

    /// Formats the `Cookie` HTTP header value.
    pub fn cookie_header(&self) -> String {
        self.cookies
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// Builds the `Authorization` header value for `InnerTube` (`SAPISIDHASH`, `SAPISID1PHASH`,
    /// `SAPISID3PHASH`).
    pub fn sapisidhash_header(&self) -> Option<String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        compute_sapisid_authorization(
            now,
            self.cookies.get("SAPISID").map(String::as_str),
            self.cookies.get("__Secure-1PAPISID").map(String::as_str),
            self.cookies.get("__Secure-3PAPISID").map(String::as_str),
            YOUTUBE_ORIGIN,
        )
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }
}

/// Computes `SAPISIDHASH <timestamp>_<sha1_hex>` per `YouTube` web auth convention.
pub fn compute_sapisidhash(timestamp_secs: u64, sapisid: &str, origin: &str) -> String {
    format_sapisid_token("SAPISIDHASH", timestamp_secs, sapisid, origin)
}

/// Computes the combined `YouTube` Web `Authorization` header value containing `SAPISIDHASH`,
/// `SAPISID1PHASH`, and `SAPISID3PHASH` tokens for whichever cookies are present.
pub fn compute_sapisid_authorization(
    timestamp_secs: u64,
    sapisid: Option<&str>,
    p1_sapisid: Option<&str>,
    p3_sapisid: Option<&str>,
    origin: &str,
) -> Option<String> {
    let primary = sapisid.or(p3_sapisid).or(p1_sapisid)?;
    let mut tokens = vec![format_sapisid_token("SAPISIDHASH", timestamp_secs, primary, origin)];
    if let Some(p1) = p1_sapisid {
        tokens.push(format_sapisid_token("SAPISID1PHASH", timestamp_secs, p1, origin));
    }
    if let Some(p3) = p3_sapisid {
        tokens.push(format_sapisid_token("SAPISID3PHASH", timestamp_secs, p3, origin));
    }
    Some(tokens.join(" "))
}

fn format_sapisid_token(scheme: &str, timestamp_secs: u64, secret: &str, origin: &str) -> String {
    let payload = format!("{timestamp_secs} {secret} {origin}");
    let digest = sha1_hex(payload.as_bytes());
    format!("{scheme} {timestamp_secs}_{digest}")
}

/// Checks whether the current process has macOS permission to read a browser's cookie directory.
///
/// On modern macOS, reading another app's data directory (`Google/Chrome`, `Safari`, etc.)
/// without Full Disk Access fails with `PermissionDenied` (`Operation not permitted`), which
/// `yt-dlp` otherwise reports as a confusing "could not find cookies database" error.
pub fn diagnose_browser_cookie_access(browser: CookieBrowser) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let Ok(home) = std::env::var("HOME") else {
            return Ok(());
        };
        let home_path = PathBuf::from(home);
        let dir = match browser {
            CookieBrowser::Chrome => home_path.join("Library/Application Support/Google/Chrome"),
            CookieBrowser::Brave => {
                home_path.join("Library/Application Support/BraveSoftware/Brave-Browser")
            }
            CookieBrowser::Firefox => home_path.join("Library/Application Support/Firefox/Profiles"),
            CookieBrowser::Edge => home_path.join("Library/Application Support/Microsoft Edge"),
            CookieBrowser::Safari => {
                home_path.join("Library/Containers/com.apple.Safari/Data/Library/Cookies")
            }
            CookieBrowser::None | CookieBrowser::CustomFile => return Ok(()),
        };

        match std::fs::read_dir(&dir) {
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(CoreError::Extractor(format!(
                    "macOS blocked access to {} cookies (Full Disk Access required). Click \"Open macOS Privacy Settings\" in Settings to allow RuTube (then reopen RuTube), or use a cookies.txt file instead.",
                    browser.label()
                )))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(CoreError::Extractor(
                format!(
                    "{} profile directory not found at `{}` — make sure {} is installed and you have signed in to youtube.com.",
                    browser.label(),
                    dir.display(),
                    browser.label()
                ),
            )),
            Ok(_) | Err(_) => Ok(()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = browser;
        Ok(())
    }
}

/// Exports `YouTube` session cookies from a local browser using `yt-dlp --cookies-from-browser`
/// into a private Netscape cookie file (`0600` permissions on Unix) and parses it.
pub async fn export_browser_cookies(
    yt_dlp_binary: &Path,
    browser: CookieBrowser,
    profile: Option<&str>,
    dest_file: &Path,
) -> Result<YouTubeCookieJar> {
    let browser_base = browser.yt_dlp_arg().ok_or_else(|| {
        CoreError::Extractor(format!(
            "browser `{}` does not support automatic cookie export",
            browser.label()
        ))
    })?;
    diagnose_browser_cookie_access(browser)?;

    let browser_spec = match profile.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prof) => {
            let safe = sanitize_profile_name(prof)?;
            format!("{browser_base}:{safe}")
        }
        None => browser_base.to_owned(),
    };

    if let Some(parent) = dest_file.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            CoreError::Extractor(format!(
                "failed to create cookie directory `{}`: {e}",
                parent.display()
            ))
        })?;
    }

    precreate_private_file(dest_file)?;

    let mut cmd = Command::new(yt_dlp_binary);
    cmd.args([
        "--cookies-from-browser",
        &browser_spec,
        "--cookies",
        &dest_file.to_string_lossy(),
        "--skip-download",
        "--no-warnings",
        "--quiet",
        "--",
        "https://www.youtube.com/robots.txt",
    ]);

    let output = tokio::time::timeout(COOKIE_EXPORT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            CoreError::Extractor(format!(
                "timed out exporting cookies from {} (check macOS Keychain / Full Disk Access prompt)",
                browser.label()
            ))
        })?
        .map_err(|e| {
            CoreError::Extractor(format!(
                "failed to launch yt-dlp to export {} cookies: {e}",
                browser.label()
            ))
        })?;

    restrict_file_permissions(dest_file);

    // Note: yt-dlp returns non-zero on robots.txt ("Unsupported URL") AFTER dumping the cookie jar!
    // So check whether the exported cookie file exists and parses cleanly before treating stderr as fatal.
    if dest_file.is_file()
        && let Ok(jar) = YouTubeCookieJar::from_netscape_file(dest_file)
    {
        return Ok(jar);
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("unable to read browser cookies");
    Err(CoreError::Extractor(format!(
        "failed to export cookies from {}: {reason}",
        browser.label()
    )))
}

fn is_youtube_domain(domain: &str) -> bool {
    domain == "youtube.com"
        || domain == ".youtube.com"
        || domain.ends_with(".youtube.com")
}

fn expand_tilde_path(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(raw)
}

fn precreate_private_file(path: &Path) -> Result<()> {
    use std::io::Write as _;

    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path).map_err(|e| {
        CoreError::Extractor(format!(
            "failed to create private cookie file `{}`: {e}",
            path.display()
        ))
    })?;
    // Seed a valid empty Netscape header so `yt-dlp --cookies <dest>` loads the
    // existing private file cleanly before writing exported browser cookies.
    file.write_all(b"# Netscape HTTP Cookie File\n")
        .map_err(|e| {
            CoreError::Extractor(format!(
                "failed to initialize private cookie file `{}`: {e}",
                path.display()
            ))
        })?;
    restrict_file_permissions(path);
    Ok(())
}

#[cfg(unix)]
fn restrict_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_permissions(_path: &Path) {}

/// Pure-Rust RFC 3174 SHA-1 digest formatted as lowercase hexadecimal.
/// Used exclusively for `YouTube`'s `SAPISIDHASH` web header convention.
#[allow(clippy::many_single_char_names)]
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.chunks_exact(64) {
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = String::with_capacity(40);
    for word in [h0, h1, h2, h3, h4] {
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_rfc_3174_test_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            sha1_hex(b"abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn computes_deterministic_sapisidhash_header() {
        let header = compute_sapisidhash(1_700_000_000, "test_sapisid_val", YOUTUBE_ORIGIN);
        assert!(header.starts_with("SAPISIDHASH 1700000000_"));
        assert_eq!(header.len(), "SAPISIDHASH 1700000000_".len() + 40);
    }

    #[test]
    fn parses_netscape_cookies_with_httponly_prefix_and_filters_domains() {
        let sample = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t2147483647\tSAPISID\tabc123/xyz
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t2147483647\tHSID\thsid_secret
.example.com\tTRUE\t/\tFALSE\t2147483647\tOTHER\tignored_val
";
        let jar = YouTubeCookieJar::from_netscape_str(sample).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(jar.len(), 2);
        assert!(jar.is_authenticated());
        assert_eq!(jar.sapisid(), Some("abc123/xyz"));
        assert!(jar.cookie_header().contains("SAPISID=abc123/xyz"));
        assert!(jar.cookie_header().contains("HSID=hsid_secret"));
        assert!(!jar.cookie_header().contains("OTHER="));
        assert!(jar.sapisidhash_header().is_some());
    }

    #[test]
    fn rejects_empty_or_non_youtube_cookie_files() {
        let sample = ".example.com\tTRUE\t/\tFALSE\t0\tFOO\tbar\n";
        assert!(YouTubeCookieJar::from_netscape_str(sample).is_err());
    }

    #[test]
    fn sanitizes_browser_profile_names() {
        assert_eq!(
            sanitize_profile_name("Profile 1").unwrap_or_else(|e| panic!("{e}")),
            "Profile 1"
        );
        assert_eq!(
            sanitize_profile_name("  Default  ").unwrap_or_else(|e| panic!("{e}")),
            "Default"
        );
        for bad in [
            "",
            "   ",
            "Default:evil",
            "../x",
            "a+b",
            "foo/bar",
            "foo\\bar",
            "bad\0profile",
            "bad\nprofile",
        ] {
            assert!(
                sanitize_profile_name(bad).is_err(),
                "expected `{bad:?}` to be rejected"
            );
        }

        let unsafe_source = CookieSource::Browser {
            browser: CookieBrowser::Chrome,
            profile: Some("Default:evil".to_owned()),
        };
        assert_eq!(unsafe_source.yt_dlp_browser_spec(), None);

        let safe_source = CookieSource::Browser {
            browser: CookieBrowser::Chrome,
            profile: Some("Profile 1".to_owned()),
        };
        assert_eq!(
            safe_source.yt_dlp_browser_spec().as_deref(),
            Some("chrome:Profile 1")
        );
    }

    #[test]
    fn precreate_private_file_writes_netscape_header_and_restricts_mode() {
        let path = std::env::temp_dir().join(format!(
            "rutube-cookie-precreate-{}.txt",
            std::process::id()
        ));

        std::fs::write(&path, b"corrupt-stale-content").unwrap_or_else(|e| panic!("{e}"));
        precreate_private_file(&path).unwrap_or_else(|e| panic!("{e}"));

        let contents = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(contents, "# Netscape HTTP Cookie File\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path)
                .unwrap_or_else(|e| panic!("{e}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn filters_non_root_path_and_transient_st_cookies_and_builds_full_auth_header() {
        let sample = "\
.youtube.com\tTRUE\t/\tTRUE\t2147483647\tSAPISID\tsap_val
.youtube.com\tTRUE\t/\tTRUE\t2147483647\t__Secure-1PAPISID\tp1_val
.youtube.com\tTRUE\t/\tTRUE\t2147483647\t__Secure-3PAPISID\tp3_val
.youtube.com\tTRUE\t/tv\tTRUE\t2147483647\t__Secure-YT_DERP\ttv_only
.youtube.com\tTRUE\t/\tFALSE\t2147483647\tST-abc123\tephemeral_state
";
        let jar = YouTubeCookieJar::from_netscape_str(sample).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(jar.len(), 3);
        let hdr = jar.cookie_header();
        assert!(!hdr.contains("__Secure-YT_DERP"));
        assert!(!hdr.contains("ST-abc123"));

        let auth = compute_sapisid_authorization(
            1_700_000_000,
            Some("sap_val"),
            Some("p1_val"),
            Some("p3_val"),
            YOUTUBE_ORIGIN,
        )
        .unwrap_or_else(|| panic!("expected auth header"));
        assert!(auth.contains("SAPISIDHASH 1700000000_"));
        assert!(auth.contains("SAPISID1PHASH 1700000000_"));
        assert!(auth.contains("SAPISID3PHASH 1700000000_"));
    }
}
