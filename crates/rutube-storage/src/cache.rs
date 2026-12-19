use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use rutube_core::{CoreError, Result};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Disk-backed cache for video and channel thumbnail bytes.
#[derive(Debug, Clone)]
pub struct ThumbnailCache {
    dir: PathBuf,
}

impl ThumbnailCache {
    /// Opens the default thumbnail cache at `<cache_dir>/thumbnails/`.
    pub fn open_default() -> Result<Self> {
        let project_dirs = ProjectDirs::from("dev", "rutube", "RuTube").ok_or_else(|| {
            CoreError::Storage("could not determine platform cache directory".to_owned())
        })?;
        let dir = project_dirs.cache_dir().join("thumbnails");
        Self::new(dir)
    }

    /// Creates a thumbnail cache rooted at `dir`, creating the directory if necessary.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    /// Returns the directory where cached thumbnails are stored.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Computes the safe, deterministic cache file path for `key`.
    pub fn path_for(&self, key: &str) -> PathBuf {
        self.dir.join(safe_cache_filename(key))
    }

    /// Retrieves cached thumbnail bytes for `key`, returning `None` on cache miss or I/O error.
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.path_for(key);
        fs::read(path).ok()
    }

    /// Writes thumbnail bytes for `key` to disk atomically via a temporary file rename.
    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let target = self.path_for(key);
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let tmp_path = self.dir.join(format!(".tmp-{pid}-{counter}"));

        fs::write(&tmp_path, bytes)?;
        if let Err(err) = fs::rename(&tmp_path, &target) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    /// Removes all cached thumbnail files while preserving the cache directory.
    pub fn clear(&self) -> Result<()> {
        if !self.dir.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}

/// Produces a filesystem-safe, deterministic filename using a 128-bit FNV-1a hash
/// combined with a short alphanumeric prefix so keys with special characters,
/// path separators, or differing case never collide on case-insensitive filesystems.
fn safe_cache_filename(key: &str) -> String {
    const FNV_OFFSET_BASIS_128: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const FNV_PRIME_128: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

    let mut hash = FNV_OFFSET_BASIS_128;
    for byte in key.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME_128);
    }

    let prefix: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(16)
        .map(|c| c.to_ascii_lowercase())
        .collect();

    if prefix.is_empty() {
        format!("{hash:032x}.bin")
    } else {
        format!("{prefix}_{hash:032x}.bin")
    }
}
