use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use gpui::{App, Global, RenderImage};
use image::Frame;
use image::imageops::FilterType;
use parking_lot::{Mutex, RwLock};
use rutube_storage::ThumbnailCache;
use smallvec::SmallVec;
use tokio::runtime::{Handle, Runtime};
use tokio::sync::Semaphore;

/// Max thumbnail dimensions decoded into RAM & GPU VRAM (2x Retina for 300x168 cards).
/// Shrinking 1280x720 `YouTube` thumbnails (~3.7 MB each) to <=600x336 (~0.8 MB each) cuts
/// thumbnail RAM and Metal sprite atlas usage by ~4.6x with zero visible softness.
const MAX_THUMBNAIL_WIDTH: u32 = 600;
const MAX_THUMBNAIL_HEIGHT: u32 = 336;
const MAX_CACHED_THUMBNAILS: usize = 48;
const MAX_CONCURRENT_DECODES: usize = 4;

/// Global bridge holding a multi-threaded Tokio runtime so GPUI tasks can safely
/// execute Tokio-based async work (`reqwest`, `tokio::process`, timers).
pub struct TokioBridge {
    runtime: Arc<Runtime>,
}

impl Global for TokioBridge {}

impl TokioBridge {
    pub fn init(cx: &mut App) -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("rutube-tokio")
            .build()?;
        cx.set_global(Self {
            runtime: Arc::new(runtime),
        });
        Ok(())
    }

    pub fn handle(cx: &App) -> Handle {
        cx.global::<Self>().runtime.handle().clone()
    }
}

/// Decodes raw encoded image bytes (JPEG/PNG/WebP) into a bounded GPUI BGRA `RenderImage`.
pub fn decode_to_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let dynamic = image::load_from_memory(bytes).ok()?;
    let resized = if dynamic.width() > MAX_THUMBNAIL_WIDTH || dynamic.height() > MAX_THUMBNAIL_HEIGHT
    {
        dynamic.resize(MAX_THUMBNAIL_WIDTH, MAX_THUMBNAIL_HEIGHT, FilterType::Triangle)
    } else {
        dynamic
    };
    let mut rgba = resized.to_rgba8();
    // GPUI RenderImage expects BGRA pixel order inside image::RgbaImage.
    for px in rgba.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let frames = SmallVec::from_const([Frame::new(rgba)]);
    Some(Arc::new(RenderImage::new(frames)))
}

struct MemoryCache {
    entries: HashMap<String, Arc<RenderImage>>,
    order: VecDeque<String>,
}

impl MemoryCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn insert(&mut self, key: String, img: Arc<RenderImage>, evicted: &mut Vec<Arc<RenderImage>>) {
        if let Some(old) = self.entries.insert(key.clone(), img) {
            evicted.push(old);
        } else {
            self.order.push_back(key);
        }
        while self.entries.len() > MAX_CACHED_THUMBNAILS {
            let Some(oldest_key) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest_key) {
                evicted.push(old);
            }
        }
    }

    fn clear(&mut self, evicted: &mut Vec<Arc<RenderImage>>) {
        evicted.extend(self.entries.drain().map(|(_, v)| v));
        self.order.clear();
    }
}

/// Async thumbnail loader with bounded in-memory `RenderImage` cache, GPU eviction queue,
/// and on-disk `ThumbnailCache`.
#[derive(Clone)]
pub struct ImageLoader {
    http: reqwest::Client,
    disk: Arc<ThumbnailCache>,
    memory: Arc<RwLock<MemoryCache>>,
    pending_gpu_drops: Arc<Mutex<Vec<Arc<RenderImage>>>>,
    decode_permits: Arc<Semaphore>,
    inflight: Arc<RwLock<HashSet<String>>>,
    failed: Arc<RwLock<HashSet<String>>>,
}

impl ImageLoader {
    pub fn new(disk: ThumbnailCache) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .timeout(std::time::Duration::from_secs(12))
            .build()
            .unwrap_or_default();

        Self {
            http,
            disk: Arc::new(disk),
            memory: Arc::new(RwLock::new(MemoryCache::new())),
            pending_gpu_drops: Arc::new(Mutex::new(Vec::new())),
            decode_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DECODES)),
            inflight: Arc::new(RwLock::new(HashSet::new())),
            failed: Arc::new(RwLock::new(HashSet::new())),
        }
    }

    /// Returns a cached `RenderImage` immediately if available in RAM.
    pub fn get_cached(&self, url: &str) -> Option<Arc<RenderImage>> {
        self.memory.read().entries.get(url).cloned()
    }

    /// Drains evicted `RenderImage` handles so the active GPUI window can release their
    /// Metal sprite atlas textures via `window.drop_image(...)`.
    pub fn drain_pending_drops(&self) -> Vec<Arc<RenderImage>> {
        let mut guard = self.pending_gpu_drops.lock();
        std::mem::take(&mut *guard)
    }

    /// Begins fetching and decoding `url` in the background if not already cached/inflight.
    /// Invokes `on_ready` on the Tokio thread when the image is inserted into memory cache.
    pub fn request_load(
        &self,
        url: &str,
        tokio_handle: &Handle,
        on_ready: impl Fn() + Send + Sync + 'static,
    ) {
        if url.is_empty() {
            return;
        }
        if self.memory.read().entries.contains_key(url) || self.failed.read().contains(url) {
            return;
        }
        {
            let mut inflight = self.inflight.write();
            if !inflight.insert(url.to_owned()) {
                return;
            }
        }

        let loader = self.clone();
        let url_owned = url.to_owned();
        tokio_handle.spawn(async move {
            let bytes = loader.fetch_or_read_disk(&url_owned).await;
            let decoded = if let Some(raw) = bytes {
                let _permit = loader.decode_permits.acquire().await.ok();
                tokio::task::spawn_blocking(move || decode_to_render_image(&raw))
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            if let Some(img) = decoded {
                let mut evicted = Vec::new();
                loader
                    .memory
                    .write()
                    .insert(url_owned.clone(), img, &mut evicted);
                if !evicted.is_empty() {
                    loader.pending_gpu_drops.lock().extend(evicted);
                }
                on_ready();
            } else {
                loader.failed.write().insert(url_owned.clone());
            }

            loader.inflight.write().remove(&url_owned);
        });
    }

    async fn fetch_or_read_disk(&self, url: &str) -> Option<Vec<u8>> {
        let disk = Arc::clone(&self.disk);
        let key = url.to_owned();
        if let Some(cached) = tokio::task::spawn_blocking(move || disk.get(&key))
            .await
            .ok()
            .flatten()
        {
            return Some(cached);
        }

        let resp = self.http.get(url).send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let vec = resp.bytes().await.ok()?.to_vec();
        let disk_put = Arc::clone(&self.disk);
        let key_put = url.to_owned();
        let vec_copy = vec.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = disk_put.put(&key_put, &vec_copy);
        })
        .await;
        Some(vec)
    }

    pub fn clear_cache(&self) {
        let mut evicted = Vec::new();
        self.memory.write().clear(&mut evicted);
        if !evicted.is_empty() {
            self.pending_gpu_drops.lock().extend(evicted);
        }
        self.failed.write().clear();
        let _ = self.disk.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use gpui::DevicePixels;
    use image::{ImageFormat, Rgba, RgbaImage};
    use rutube_storage::ThumbnailCache;

    use super::{ImageLoader, MAX_THUMBNAIL_HEIGHT, MAX_THUMBNAIL_WIDTH, decode_to_render_image};

    #[test]
    fn decode_to_render_image_swizzles_rgba_png_to_bgra() {
        let mut img = RgbaImage::new(2, 2);
        img.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        img.put_pixel(1, 0, Rgba([0, 255, 0, 255]));
        img.put_pixel(0, 1, Rgba([0, 0, 255, 255]));
        img.put_pixel(1, 1, Rgba([255, 255, 255, 128]));

        let mut png_bytes = Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, ImageFormat::Png)
            .unwrap_or_else(|e| panic!("failed to encode 2x2 PNG: {e}"));

        let rendered = decode_to_render_image(png_bytes.get_ref())
            .unwrap_or_else(|| panic!("expected valid RenderImage from 2x2 PNG"));

        let dims = rendered.size(0);
        assert_eq!(dims.width, DevicePixels(2));
        assert_eq!(dims.height, DevicePixels(2));

        let raw = rendered
            .as_bytes(0)
            .unwrap_or_else(|| panic!("expected frame 0 bytes in RenderImage"));
        assert_eq!(raw.len(), 2 * 2 * 4);
        assert_eq!(&raw[0..4], &[0, 0, 255, 255]);
        assert_eq!(&raw[4..8], &[0, 255, 0, 255]);
        assert_eq!(&raw[8..12], &[255, 0, 0, 255]);
        assert_eq!(&raw[12..16], &[255, 255, 255, 128]);
    }

    #[test]
    fn decode_to_render_image_downscales_oversized_thumbnails() {
        let img = RgbaImage::from_pixel(1280, 720, Rgba([10, 20, 30, 255]));
        let mut png_bytes = Cursor::new(Vec::new());
        img.write_to(&mut png_bytes, ImageFormat::Png)
            .unwrap_or_else(|e| panic!("failed to encode 1280x720 PNG: {e}"));

        let rendered = decode_to_render_image(png_bytes.get_ref())
            .unwrap_or_else(|| panic!("expected resized RenderImage"));
        let dims = rendered.size(0);
        assert!(dims.width.0 as u32 <= MAX_THUMBNAIL_WIDTH);
        assert!(dims.height.0 as u32 <= MAX_THUMBNAIL_HEIGHT);
    }

    #[test]
    fn decode_to_render_image_rejects_invalid_bytes() {
        assert!(decode_to_render_image(b"").is_none());
        assert!(decode_to_render_image(b"not a valid png or jpeg").is_none());
    }

    #[test]
    fn image_loader_cache_initially_empty_and_clears_cleanly() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir failed: {e}"));
        let disk = ThumbnailCache::new(dir.path().join("thumbs"))
            .unwrap_or_else(|e| panic!("ThumbnailCache::new failed: {e}"));
        let loader = ImageLoader::new(disk);

        assert!(loader.get_cached("https://example.com/thumb.jpg").is_none());
        assert!(loader.get_cached("").is_none());

        loader.clear_cache();
        assert!(loader.get_cached("https://example.com/thumb.jpg").is_none());
    }
}
