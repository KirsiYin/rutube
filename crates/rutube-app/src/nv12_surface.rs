//! Reusable pool of `IOSurface`-backed full-range NV12 `CVPixelBuffer`s for
//! zero-copy Metal rendering via GPUI's `window.paint_surface(...)`.

#![cfg(target_os = "macos")]
#![expect(unsafe_code)]

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFRetained, kCFTypeDictionaryKeyCallBacks,
    kCFTypeDictionaryValueCallBacks,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    kCVReturnSuccess,
};

const POOL_SIZE: usize = 3;

/// Thread-safe handle to an unlocked, `IOSurface`-backed `CVPixelBuffer`.
///
/// CoreFoundation retain/release is atomic, and `Nv12SurfacePool` always unlocks
/// the pixel buffer before returning a handle so the UI thread only passes it to
/// Metal for read-only GPU sampling while the background uploader writes another slot.
#[derive(Clone)]
pub struct SendPixelBuffer(CFRetained<CVPixelBuffer>);

// SAFETY: `CFRetained<CVPixelBuffer>` uses atomic CF refcounting and references an
// unlocked `IOSurface`-backed pixel buffer never mutated concurrently by readers.
unsafe impl Send for SendPixelBuffer {}
// SAFETY: Shared access only clones the atomic CF handle or submits it to Metal.
unsafe impl Sync for SendPixelBuffer {}

impl SendPixelBuffer {
    pub fn clone_inner(&self) -> CFRetained<CVPixelBuffer> {
        self.0.clone()
    }
}

/// Ring pool of `CVPixelBuffer`s so GPUI's Metal command buffer can finish
/// sampling the previous frame while the background uploader writes into a free slot
/// without per-frame `MTLTexture` allocation or `MetalAtlas` uploads.
pub struct Nv12SurfacePool {
    width: u32,
    height: u32,
    buffers: Vec<SendPixelBuffer>,
    next_slot: usize,
}

impl Default for Nv12SurfacePool {
    fn default() -> Self {
        Self::new()
    }
}

impl Nv12SurfacePool {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            buffers: Vec::new(),
            next_slot: 0,
        }
    }

    pub fn clear(&mut self) {
        self.buffers.clear();
        self.width = 0;
        self.height = 0;
        self.next_slot = 0;
    }

    /// Uploads a tightly-packed NV12 frame (`width * height * 3 / 2` bytes) into the next
    /// pooled `IOSurface`-backed `CVPixelBuffer` and returns a retained handle for Metal.
    pub fn upload_nv12(
        &mut self,
        width: u32,
        height: u32,
        nv12_bytes: &[u8],
    ) -> Option<SendPixelBuffer> {
        if width == 0 || height == 0 || (width & 1) != 0 || (height & 1) != 0 {
            return None;
        }
        let y_len = (width as usize).checked_mul(height as usize)?;
        let uv_rows = (height / 2) as usize;
        let uv_len = (width as usize).checked_mul(uv_rows)?;
        if nv12_bytes.len() < y_len.checked_add(uv_len)? {
            return None;
        }

        if self.width != width || self.height != height || self.buffers.len() != POOL_SIZE {
            self.allocate_pool(width, height)?;
        }

        let buf = &self.buffers[self.next_slot];
        self.next_slot = (self.next_slot + 1) % self.buffers.len();

        copy_nv12_into_pixel_buffer(&buf.0, width as usize, height as usize, nv12_bytes)?;
        Some(buf.clone())
    }

    fn allocate_pool(&mut self, width: u32, height: u32) -> Option<()> {
        self.buffers.clear();
        self.width = width;
        self.height = height;
        self.next_slot = 0;

        let attrs = build_iosurface_attributes()?;
        for _ in 0..POOL_SIZE {
            let mut raw: *mut CVPixelBuffer = ptr::null_mut();
            let out_ptr = NonNull::from(&mut raw);
            // SAFETY: `attrs` is a valid CFDictionary and `out_ptr` points to writable memory.
            let status = unsafe {
                CVPixelBufferCreate(
                    None,
                    width as usize,
                    height as usize,
                    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    Some(&attrs),
                    out_ptr,
                )
            };
            if status != kCVReturnSuccess {
                self.buffers.clear();
                return None;
            }
            let nn = NonNull::new(raw)?;
            // SAFETY: `CVPixelBufferCreate` transfers +1 ownership to caller on `kCVReturnSuccess`.
            let retained = unsafe { CFRetained::from_raw(nn) };
            self.buffers.push(SendPixelBuffer(retained));
        }
        Some(())
    }
}

fn build_iosurface_attributes() -> Option<CFRetained<CFDictionary>> {
    // Empty dictionary for kCVPixelBufferIOSurfacePropertiesKey enables IOSurface backing.
    // SAFETY: Standard CoreFoundation empty dictionary creation with static callbacks.
    let empty_iosurface_props = unsafe {
        CFDictionary::new(
            None,
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    }?;
    let metal_true = CFBoolean::new(true);

    // SAFETY: External CoreVideo CFString keys live for `'static`.
    let (iosurface_key, metal_key) = unsafe {
        (
            ptr::from_ref(kCVPixelBufferIOSurfacePropertiesKey).cast::<c_void>(),
            ptr::from_ref(kCVPixelBufferMetalCompatibilityKey).cast::<c_void>(),
        )
    };
    let mut keys = [iosurface_key, metal_key];
    let mut values = [
        ptr::from_ref(&*empty_iosurface_props).cast::<c_void>(),
        ptr::from_ref(metal_true).cast::<c_void>(),
    ];

    // SAFETY: Both arrays have length 2 and hold valid CFType pointers for this call.
    unsafe {
        CFDictionary::new(
            None,
            keys.as_mut_ptr(),
            values.as_mut_ptr(),
            2,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        )
    }
}

fn copy_nv12_into_pixel_buffer(
    buf: &CVPixelBuffer,
    width: usize,
    height: usize,
    nv12_bytes: &[u8],
) -> Option<()> {
    let lock_flags = CVPixelBufferLockFlags::empty();
    // SAFETY: Locking a valid CVPixelBuffer before CPU plane writes.
    let status = unsafe { CVPixelBufferLockBaseAddress(buf, lock_flags) };
    if status != kCVReturnSuccess {
        return None;
    }

    let y_base = CVPixelBufferGetBaseAddressOfPlane(buf, 0).cast::<u8>();
    let y_stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 0);
    let uv_base = CVPixelBufferGetBaseAddressOfPlane(buf, 1).cast::<u8>();
    let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(buf, 1);

    let ok = if !y_base.is_null() && !uv_base.is_null() && y_stride >= width && uv_stride >= width {
        let y_src = &nv12_bytes[..width * height];
        let uv_rows = height / 2;
        let uv_src = &nv12_bytes[width * height..width * height + width * uv_rows];
        copy_plane(y_src, y_base, width, height, y_stride);
        copy_plane(uv_src, uv_base, width, uv_rows, uv_stride);
        true
    } else {
        false
    };

    // SAFETY: Matching unlock for the successful lock above.
    unsafe {
        CVPixelBufferUnlockBaseAddress(buf, lock_flags);
    }

    ok.then_some(())
}

fn copy_plane(src: &[u8], dst: *mut u8, row_bytes: usize, rows: usize, dst_stride: usize) {
    if dst_stride == row_bytes {
        // SAFETY: `dst` is a locked CVPixelBuffer plane with `row_bytes * rows` writable bytes.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr(), dst, row_bytes * rows);
        }
        return;
    }
    for row in 0..rows {
        let src_off = row * row_bytes;
        let dst_off = row * dst_stride;
        // SAFETY: Each row fits inside `src` and inside the locked plane's stride.
        unsafe {
            ptr::copy_nonoverlapping(src.as_ptr().add(src_off), dst.add(dst_off), row_bytes);
        }
    }
}
