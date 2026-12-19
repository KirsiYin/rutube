#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CACHE_SRC="${ROOT_DIR}/target/bundle-cache/src"
WORK_DIR="${ROOT_DIR}/target/slim-mpv"
SRC_DIR="${WORK_DIR}/src"
PREFIX="${WORK_DIR}/prefix"
NCPU="$(sysctl -n hw.ncpu)"

FFMPEG_VER="9.1"
PLACEBO_VER="7.387.0"
MPV_VER="0.42.0"

FFMPEG_SHA256="1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433"
PLACEBO_SHA256="3bf5d72786682c194387c33d563872f6bfe202a9816f9dde6535a31a9b2e0d74"
MPV_SHA256="bcfebbfa2b65a6d88dc97ea18117831072373e38b5785a2afb874ed4df5070dd"

mkdir -p "${CACHE_SRC}" "${SRC_DIR}" "${PREFIX}"

# Ensure Homebrew build tools (meson, ninja, pkg-config) are visible on PATH
export PATH="/opt/homebrew/bin:/usr/local/bin:${PATH}"

verify_sha256() {
  local file="$1"
  local expected="$2"
  local actual
  actual="$(shasum -a 256 "${file}" | awk '{print $1}')"
  if [[ "${actual}" != "${expected}" ]]; then
    echo "ERROR: SHA-256 mismatch for $(basename "${file}")" >&2
    echo "  expected: ${expected}" >&2
    echo "  actual:   ${actual}" >&2
    rm -f "${file}"
    exit 1
  fi
}

download_if_missing() {
  local url="$1"
  local dst="$2"
  local expected_sha256="$3"
  if [[ ! -f "${dst}" ]]; then
    echo "==> Downloading $(basename "${dst}")..."
    curl -fL --retry 2 "${url}" -o "${dst}"
  fi
  verify_sha256 "${dst}" "${expected_sha256}"
}

download_if_missing "https://ffmpeg.org/releases/ffmpeg-${FFMPEG_VER}.tar.xz" "${CACHE_SRC}/ffmpeg-${FFMPEG_VER}.tar.xz" "${FFMPEG_SHA256}"
download_if_missing "https://code.videolan.org/videolan/libplacebo/-/archive/v${PLACEBO_VER}/libplacebo-v${PLACEBO_VER}.tar.gz" "${CACHE_SRC}/libplacebo-v${PLACEBO_VER}.tar.gz" "${PLACEBO_SHA256}"
download_if_missing "https://github.com/mpv-player/mpv/archive/refs/tags/v${MPV_VER}.tar.gz" "${CACHE_SRC}/mpv-v${MPV_VER}.tar.gz" "${MPV_SHA256}"

# ---------------------------------------------------------------------------
# 1. Build slim playback-only FFmpeg (YouTube codecs + Apple VideoToolbox/SecureTransport)
# ---------------------------------------------------------------------------
if [[ ! -f "${PREFIX}/lib/pkgconfig/libavcodec.pc" ]]; then
  echo "==> [1/3] Building slim playback-only FFmpeg ${FFMPEG_VER}..."
  if [[ ! -f "${SRC_DIR}/ffmpeg-${FFMPEG_VER}/configure" ]]; then
    rm -rf "${SRC_DIR}/ffmpeg-${FFMPEG_VER}"
    tar -xf "${CACHE_SRC}/ffmpeg-${FFMPEG_VER}.tar.xz" -C "${SRC_DIR}"
  fi

  FFMPEG_BUILD="${WORK_DIR}/build-ffmpeg"
  rm -rf "${FFMPEG_BUILD}"
  mkdir -p "${FFMPEG_BUILD}"

  (
    cd "${FFMPEG_BUILD}"
    PKG_CONFIG_PATH="/opt/homebrew/opt/dav1d/lib/pkgconfig:/opt/homebrew/lib/pkgconfig" \
    "${SRC_DIR}/ffmpeg-${FFMPEG_VER}/configure" \
      --prefix="${PREFIX}" \
      --enable-shared \
      --disable-static \
      --disable-programs \
      --disable-doc \
      --disable-debug \
      --disable-everything \
      --disable-autodetect \
      --disable-xlib \
      --enable-small \
      --enable-pic \
      --enable-pthreads \
      --enable-zlib \
      --enable-iconv \
      --enable-network \
      --enable-securetransport \
      --enable-videotoolbox \
      --enable-audiotoolbox \
      --enable-libdav1d \
      --enable-avcodec \
      --enable-avformat \
      --enable-avutil \
      --enable-swscale \
      --enable-swresample \
      --enable-avfilter \
      --enable-avdevice \
      --enable-indev=lavfi \
      --enable-hwaccel=h264_videotoolbox,hevc_videotoolbox,vp9_videotoolbox,av1_videotoolbox \
      --enable-decoder=h264,hevc,vp8,vp9,av1,libdav1d,aac,aac_latm,opus,vorbis,mp3,mp3float,flac,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s32le,pcm_f32le,pcm_f32be,webvtt,srt,subrip,ass,ssa,movtext,rawvideo,wrapped_avframe \
      --enable-demuxer=mov,matroska,hls,mpegts,aac,ogg,mp3,flac,webvtt,srt,ass,rawvideo,lavfi \
      --enable-parser=h264,hevc,vp8,vp9,av1,aac,aac_latm,opus,vorbis,mpegaudio,flac \
      --enable-bsf=h264_mp4toannexb,hevc_mp4toannexb,aac_adtstoasc,vp9_superframe,av1_metadata,extract_extradata \
      --enable-protocol=file,http,https,tls,tcp,crypto,data,pipe,subfile,concat \
      --enable-filter=scale,format,aformat,aresample,anull,null,atempo,volume,testsrc,sine,anullsrc \
      --extra-cflags="-Os" \
      --extra-ldflags="-liconv"
    make -j"${NCPU}"
    make install
  )
else
  echo "==> [1/3] Slim FFmpeg already built at ${PREFIX}; skipping."
fi

# ---------------------------------------------------------------------------
# 2. Build ultra-slim libplacebo (no Vulkan, no shaderc, no OpenGL, no lcms)
# ---------------------------------------------------------------------------
if [[ ! -f "${PREFIX}/lib/pkgconfig/libplacebo.pc" ]]; then
  echo "==> [2/3] Building ultra-slim libplacebo ${PLACEBO_VER}..."
  if [[ ! -f "${SRC_DIR}/libplacebo-v${PLACEBO_VER}/meson.build" ]]; then
    rm -rf "${SRC_DIR}/libplacebo-v${PLACEBO_VER}"
    tar -xf "${CACHE_SRC}/libplacebo-v${PLACEBO_VER}.tar.gz" -C "${SRC_DIR}"
  fi

  PLACEBO_BUILD="${WORK_DIR}/build-libplacebo"
  rm -rf "${PLACEBO_BUILD}"

  if ! "${WORK_DIR}/.venv/bin/python3" -c "import jinja2; assert hasattr(jinja2, 'Environment')" >/dev/null 2>&1; then
    rm -rf "${WORK_DIR}/.venv"
    python3 -m venv "${WORK_DIR}/.venv"
    "${WORK_DIR}/.venv/bin/pip" install --quiet jinja2
  fi
  VENV_SITE="$(echo "${WORK_DIR}/.venv/lib/python"*/site-packages)"
  CPATH="/opt/homebrew/include:/usr/local/include${CPATH:+:${CPATH}}" \
  PYTHONPATH="${VENV_SITE}" \
  meson setup "${PLACEBO_BUILD}" "${SRC_DIR}/libplacebo-v${PLACEBO_VER}" \
    --prefix="${PREFIX}" \
    --buildtype=minsize \
    --default-library=shared \
    -Dc_args=-I/opt/homebrew/include \
    -Dcpp_args=-I/opt/homebrew/include \
    -Dvulkan=disabled \
    -Dopengl=disabled \
    -Dd3d11=disabled \
    -Dglslang=disabled \
    -Dshaderc=disabled \
    -Dlcms=disabled \
    -Ddovi=disabled \
    -Dlibdovi=disabled \
    -Ddemos=false \
    -Dtests=false \
    -Dbench=false \
    -Dfuzz=false \
    -Dunwind=disabled \
    -Dxxhash=disabled
  CPATH="/opt/homebrew/include:/usr/local/include${CPATH:+:${CPATH}}" \
  PYTHONPATH="${VENV_SITE}" \
  ninja -C "${PLACEBO_BUILD}" -j"${NCPU}"
  ninja -C "${PLACEBO_BUILD}" install
else
  echo "==> [2/3] Slim libplacebo already built at ${PREFIX}; skipping."
fi

# ---------------------------------------------------------------------------
# 3. Build slim libmpv (libmpv only, CoreAudio + VideoToolbox SW render + libass)
# ---------------------------------------------------------------------------
if [[ ! -f "${PREFIX}/lib/pkgconfig/mpv.pc" ]]; then
  echo "==> [3/3] Building slim libmpv ${MPV_VER}..."
  if [[ ! -f "${SRC_DIR}/mpv-${MPV_VER}/meson.build" ]]; then
    rm -rf "${SRC_DIR}/mpv-${MPV_VER}"
    tar -xf "${CACHE_SRC}/mpv-v${MPV_VER}.tar.gz" -C "${SRC_DIR}"
  fi

  # Upstream mpv 0.40.0 only compiles osdep/utils-mac.c when cocoa=enabled,
  # even though ao_coreaudio_utils.c depends on cfstr_from_cstr / cfstr_get_cstr.
  python3 - "${SRC_DIR}/mpv-${MPV_VER}/meson.build" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
text = p.read_text()
needle = "if features['audiounit'] or features['coreaudio'] or features['avfoundation']\n    sources += files('audio/out/ao_coreaudio_chmap.c',\n                     'audio/out/ao_coreaudio_utils.c')\nendif"
patch = needle + "\nif features['coreaudio'] and not features['cocoa']\n    sources += files('osdep/utils-mac.c')\nendif"
if "if features['coreaudio'] and not features['cocoa']" not in text:
    if needle not in text:
        raise SystemExit("Expected coreaudio block not found in mpv meson.build")
    p.write_text(text.replace(needle, patch, 1))
PY

  # Allow contiguous 2-plane full-range NV12 output from MPV_RENDER_API_TYPE_SW
  # so macOS GPUI can paint IOSurface-backed CVPixelBuffers directly on the GPU
  # (eliminating CPU YUV->BGRA conversion and 8.3MB/frame MetalAtlas uploads).
  python3 - "${SRC_DIR}/mpv-${MPV_VER}/video/out/libmpv_sw.c" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
text = p.read_text()
if "RUTUBE_NV12_PATCH" in text:
    raise SystemExit(0)

old_check = """        struct mp_imgfmt_desc desc = mp_imgfmt_get_desc(p->dst_params.imgfmt);
        if (!(desc.flags & MP_IMGFLAG_COLOR_RGB) ||
            !(desc.flags & (MP_IMGFLAG_TYPE_UINT | MP_IMGFLAG_TYPE_FLOAT)) ||
            (desc.flags & MP_IMGFLAG_TYPE_PAL8) ||
            !(desc.flags & MP_IMGFLAG_BYTE_ALIGNED) ||
            desc.num_planes != 1)
            return MPV_ERROR_UNSUPPORTED;

        mp_image_params_guess_csp(&p->dst_params);"""

new_check = """        /* RUTUBE_NV12_PATCH */
        bool is_nv12 = (p->dst_params.imgfmt == IMGFMT_NV12);
        struct mp_imgfmt_desc desc = mp_imgfmt_get_desc(p->dst_params.imgfmt);
        if (is_nv12) {
            if ((sz[0] & 1) || (sz[1] & 1))
                return MPV_ERROR_INVALID_PARAMETER;
        } else if (!(desc.flags & MP_IMGFLAG_COLOR_RGB) ||
            !(desc.flags & (MP_IMGFLAG_TYPE_UINT | MP_IMGFLAG_TYPE_FLOAT)) ||
            (desc.flags & MP_IMGFLAG_TYPE_PAL8) ||
            !(desc.flags & MP_IMGFLAG_BYTE_ALIGNED) ||
            desc.num_planes != 1) {
            return MPV_ERROR_UNSUPPORTED;
        }

        mp_image_params_guess_csp(&p->dst_params);
        if (is_nv12) {
            p->dst_params.repr.levels = PL_COLOR_LEVELS_FULL;
            if (p->src_params.imgfmt)
                p->dst_params.repr.sys = p->src_params.repr.sys;
        }"""

old_wrap = """    size_t bpp = wrap_img.fmt.bpp[0] / 8;
    if (!bpp || bpp * wrap_img.w > *stride || *stride % bpp)
        return MPV_ERROR_INVALID_PARAMETER;

    wrap_img.planes[0] = ptr;
    wrap_img.stride[0] = *stride;"""

new_wrap = """    bool is_nv12_out = (p->dst_params.imgfmt == IMGFMT_NV12);
    if (is_nv12_out) {
        if ((size_t)wrap_img.w > *stride)
            return MPV_ERROR_INVALID_PARAMETER;
        wrap_img.planes[0] = ptr;
        wrap_img.stride[0] = *stride;
        wrap_img.planes[1] = (uint8_t *)ptr + (*stride) * (size_t)wrap_img.h;
        wrap_img.stride[1] = *stride;
    } else {
        size_t bpp = wrap_img.fmt.bpp[0] / 8;
        if (!bpp || bpp * wrap_img.w > *stride || *stride % bpp)
            return MPV_ERROR_INVALID_PARAMETER;
        wrap_img.planes[0] = ptr;
        wrap_img.stride[0] = *stride;
    }"""

old_inc = """#include "video/sws_utils.h" """.strip()

new_inc = """#include "video/sws_utils.h"
#if defined(__aarch64__) || defined(__ARM_NEON)
#include <arm_neon.h>
static inline void nv12_expand_y_row(uint8_t *dp, const uint8_t *sp, int w)
{
    int x = 0;
    uint8x16_t v16 = vdupq_n_u8(16);
    uint16x8_t v149 = vdupq_n_u16(149);
    uint16x8_t v64 = vdupq_n_u16(64);
    for (; x + 16 <= w; x += 16) {
        uint8x16_t s = vqsubq_u8(vld1q_u8(sp + x), v16);
        uint16x8_t lo = vqaddq_u16(vmulq_u16(vmovl_u8(vget_low_u8(s)), v149), v64);
        uint16x8_t hi = vqaddq_u16(vmulq_u16(vmovl_u8(vget_high_u8(s)), v149), v64);
        vst1q_u8(dp + x, vcombine_u8(vqshrn_n_u16(lo, 7), vqshrn_n_u16(hi, 7)));
    }
    for (; x < w; x++) {
        int s = sp[x] > 16 ? (int)sp[x] - 16 : 0;
        int v = (s * 149 + 64) >> 7;
        dp[x] = (uint8_t)(v > 255 ? 255 : v);
    }
}
static inline void nv12_expand_uv_row(uint8_t *dp, const uint8_t *sp, int w)
{
    int x = 0;
    int16x8_t v128 = vdupq_n_s16(128);
    int16x8_t v146 = vdupq_n_s16(146);
    int16x8_t v16448 = vdupq_n_s16(16448);
    for (; x + 16 <= w; x += 16) {
        uint8x16_t s = vld1q_u8(sp + x);
        int16x8_t lo = vqaddq_s16(vmulq_s16(vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(s))), v128), v146), v16448);
        int16x8_t hi = vqaddq_s16(vmulq_s16(vsubq_s16(vreinterpretq_s16_u16(vmovl_u8(vget_high_u8(s))), v128), v146), v16448);
        vst1q_u8(dp + x, vcombine_u8(vqshrun_n_s16(lo, 7), vqshrun_n_s16(hi, 7)));
    }
    for (; x < w; x++) {
        int v = (((int)sp[x] - 128) * 146 + 16448) >> 7;
        dp[x] = (uint8_t)(v < 0 ? 0 : (v > 255 ? 255 : v));
    }
}
#else
static inline void nv12_expand_y_row(uint8_t *dp, const uint8_t *sp, int w)
{
    for (int x = 0; x < w; x++) {
        int s = sp[x] > 16 ? (int)sp[x] - 16 : 0;
        int v = (s * 149 + 64) >> 7;
        dp[x] = (uint8_t)(v > 255 ? 255 : v);
    }
}
static inline void nv12_expand_uv_row(uint8_t *dp, const uint8_t *sp, int w)
{
    for (int x = 0; x < w; x++) {
        int v = (((int)sp[x] - 128) * 146 + 16448) >> 7;
        dp[x] = (uint8_t)(v < 0 ? 0 : (v > 255 ? 255 : v));
    }
}
#endif"""

old_scale = """        if (mp_sws_scale(p->sws, &dst, &src) < 0) {
            mp_image_clear(&wrap_img, 0, 0, wrap_img.w, wrap_img.h);
            return MPV_ERROR_GENERIC;
        }"""

new_scale = """        if (is_nv12_out && src.imgfmt == IMGFMT_NV12 && src.w == dst.w && src.h == dst.h) {
            bool expand = (src.params.repr.levels != PL_COLOR_LEVELS_FULL);
            for (int y = 0; y < dst.h; y++) {
                const uint8_t *sp = src.planes[0] + (size_t)y * (size_t)src.stride[0];
                uint8_t *dp = dst.planes[0] + (size_t)y * (size_t)dst.stride[0];
                if (!expand)
                    memcpy(dp, sp, (size_t)dst.w);
                else
                    nv12_expand_y_row(dp, sp, dst.w);
            }
            int uv_h = dst.h / 2;
            for (int y = 0; y < uv_h; y++) {
                const uint8_t *sp = src.planes[1] + (size_t)y * (size_t)src.stride[1];
                uint8_t *dp = dst.planes[1] + (size_t)y * (size_t)dst.stride[1];
                if (!expand)
                    memcpy(dp, sp, (size_t)dst.w);
                else
                    nv12_expand_uv_row(dp, sp, dst.w);
            }
        } else if (mp_sws_scale(p->sws, &dst, &src) < 0) {
            mp_image_clear(&wrap_img, 0, 0, wrap_img.w, wrap_img.h);
            return MPV_ERROR_GENERIC;
        }"""

old_osd = """    if (p->osd)
        osd_draw_on_image(p->osd, p->osd_rc, img ? img->pts : 0, 0, &wrap_img);"""

new_osd = """    if (p->osd && !is_nv12_out)
        osd_draw_on_image(p->osd, p->osd_rc, img ? img->pts : 0, 0, &wrap_img);"""

for old, new in ((old_inc, new_inc), (old_check, new_check), (old_wrap, new_wrap), (old_scale, new_scale), (old_osd, new_osd)):
    if old not in text:
        raise SystemExit(f"Expected block not found in libmpv_sw.c: {old[:60]}")
    text = text.replace(old, new, 1)

p.write_text(text)
PY

  MPV_BUILD="${WORK_DIR}/build-mpv"
  rm -rf "${MPV_BUILD}"

  PKG_CONFIG_PATH="${PREFIX}/lib/pkgconfig:/opt/homebrew/opt/libass/lib/pkgconfig:/opt/homebrew/opt/harfbuzz/lib/pkgconfig:/opt/homebrew/opt/freetype/lib/pkgconfig:/opt/homebrew/opt/fribidi/lib/pkgconfig:/opt/homebrew/opt/fontconfig/lib/pkgconfig:/opt/homebrew/opt/libunibreak/lib/pkgconfig:/opt/homebrew/lib/pkgconfig" \
  meson setup "${MPV_BUILD}" "${SRC_DIR}/mpv-${MPV_VER}" \
    --prefix="${PREFIX}" \
    --buildtype=minsize \
    -Dlibmpv=true \
    -Dcplayer=false \
    -Dbuild-date=false \
    -Dtests=false \
    -Dcoreaudio=enabled \
    -Dlibcurl=enabled \
    -Diconv=enabled \
    -Dzlib=enabled \
    -Dlibavdevice=enabled \
    -Dlua=disabled \
    -Djavascript=disabled \
    -Djpeg=disabled \
    -Dlcms2=disabled \
    -Dlibarchive=disabled \
    -Dlibbluray=disabled \
    -Ddvdnav=disabled \
    -Dcdda=disabled \
    -Drubberband=disabled \
    -Duchardet=disabled \
    -Dvapoursynth=disabled \
    -Dzimg=disabled \
    -Dsdl2-audio=disabled \
    -Dsdl2-video=disabled \
    -Dsdl2-gamepad=disabled \
    -Davfoundation=disabled \
    -Dcocoa=disabled \
    -Dgl=disabled \
    -Degl=disabled \
    -Dplain-gl=disabled \
    -Dshaderc=disabled \
    -Dspirv-cross=disabled \
    -Dvulkan=disabled \
    -Dvideotoolbox-gl=disabled \
    -Dvideotoolbox-pl=disabled \
    -Dmacos-cocoa-cb=disabled \
    -Dmacos-media-player=disabled \
    -Dmacos-touchbar=disabled \
    -Dswift-build=disabled \
    -Dmanpage-build=disabled \
    -Dhtml-build=disabled \
    -Dpdf-build=disabled \
    -Dx11=disabled \
    -Dwayland=disabled
  ninja -C "${MPV_BUILD}" -j"${NCPU}"
  ninja -C "${MPV_BUILD}" install
  python3 -c "import ctypes, os; ctypes.CDLL('${PREFIX}/lib/libmpv.2.dylib', mode=os.RTLD_NOW)"
else
  echo "==> [3/3] Slim libmpv already built at ${PREFIX}; skipping."
fi

echo ""
echo "Slim media libraries installed in ${PREFIX}/lib:"
ls -lh "${PREFIX}/lib/"*.dylib
