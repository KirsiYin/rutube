#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="RuTube"
DIST_DIR="${ROOT_DIR}/dist"
APP_DIR="${DIST_DIR}/${APP_NAME}.app"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
FRAMEWORKS_DIR="${CONTENTS_DIR}/Frameworks"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
CACHE_DIR="${ROOT_DIR}/target/bundle-cache"
SLIM_MPV_LIB="${ROOT_DIR}/target/slim-mpv/prefix/lib"
HOST_ARCH="$(uname -m)"

WITH_DENO=0
OFFLINE=0
USE_HOMEBREW_MPV=0
for arg in "$@"; do
  case "${arg}" in
    --with-deno) WITH_DENO=1 ;;
    --offline) OFFLINE=1 ;;
    --homebrew-mpv) USE_HOMEBREW_MPV=1 ;;
    *)
      echo "Unknown option: ${arg}" >&2
      echo "Usage: $0 [--with-deno] [--offline] [--homebrew-mpv]" >&2
      exit 1
      ;;
  esac
done

MPV_ENV=()
if [[ "${USE_HOMEBREW_MPV}" -eq 0 ]]; then
  if [[ ! -f "${SLIM_MPV_LIB}/libmpv.2.dylib" ]]; then
    echo "==> [0/6] Building slim playback-only FFmpeg + libmpv..."
    "${ROOT_DIR}/scripts/build_slim_mpv.sh"
  fi
  echo "==> Using slim playback-only libmpv from ${SLIM_MPV_LIB}"
  MPV_ENV=(MPV_LIB_DIR="${SLIM_MPV_LIB}")
else
  echo "==> Using system/Homebrew libmpv (--homebrew-mpv)"
fi

echo "==> [1/6] Building size-optimized release binary (rutube-app)..."
if [[ "${OFFLINE}" -eq 1 ]]; then
  env ${MPV_ENV[@]+"${MPV_ENV[@]}"} cargo build --release -p rutube-app --offline
else
  env ${MPV_ENV[@]+"${MPV_ENV[@]}"} cargo build --release -p rutube-app
fi

echo "==> [2/6] Creating ${APP_DIR} bundle skeleton and Info.plist..."
APP_VERSION="$(grep -m1 '^version = "' "${ROOT_DIR}/Cargo.toml" | sed -E 's/version = "([^"]+)"/\1/')"
if [[ -z "${APP_VERSION}" ]]; then
  echo "ERROR: Could not read workspace version from Cargo.toml" >&2
  exit 1
fi
rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${FRAMEWORKS_DIR}" "${RESOURCES_DIR}" "${CACHE_DIR}"

cp "${ROOT_DIR}/target/release/rutube-app" "${MACOS_DIR}/rutube-app"
chmod 755 "${MACOS_DIR}/rutube-app"

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>RuTube</string>
    <key>CFBundleExecutable</key>
    <string>rutube-app</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>dev.rutube.RuTube</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>RuTube</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${APP_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${APP_VERSION}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.video</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
</dict>
</plist>
PLIST

echo "==> [3/6] Generating AppIcon.icns..."
python3 "${ROOT_DIR}/scripts/generate_icon.py" "${RESOURCES_DIR}/AppIcon.icns"

echo "==> [4/6] Bundling standalone yt-dlp_macos sidecar (${HOST_ARCH})..."
YT_DLP_CACHE="${CACHE_DIR}/yt-dlp_macos"
if [[ ! -x "${YT_DLP_CACHE}" ]]; then
  if [[ "${OFFLINE}" -eq 1 ]]; then
    echo "ERROR: ${YT_DLP_CACHE} not cached and --offline was specified." >&2
    exit 1
  fi
  echo "    Downloading official standalone yt-dlp_macos from GitHub Releases..."
  curl -fL --retry 3 \
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos" \
    -o "${YT_DLP_CACHE}"
  chmod 755 "${YT_DLP_CACHE}"
fi

# Strip unused foreign architecture slice from the universal yt-dlp_macos binary
if /usr/bin/lipo -info "${YT_DLP_CACHE}" 2>/dev/null | grep -q "Non-fat"; then
  cp "${YT_DLP_CACHE}" "${MACOS_DIR}/yt-dlp"
else
  /usr/bin/lipo -thin "${HOST_ARCH}" "${YT_DLP_CACHE}" -output "${MACOS_DIR}/yt-dlp"
fi
chmod 755 "${MACOS_DIR}/yt-dlp"

BUNDLE_BINARIES=("Contents/MacOS/rutube-app")
if [[ "${WITH_DENO}" -eq 1 ]]; then
  DENO_SRC="$(command -v deno || true)"
  if [[ -z "${DENO_SRC}" && -x "/opt/homebrew/bin/deno" ]]; then
    DENO_SRC="/opt/homebrew/bin/deno"
  fi
  if [[ -n "${DENO_SRC}" ]]; then
    echo "    Bundling deno sidecar from ${DENO_SRC}..."
    cp "${DENO_SRC}" "${MACOS_DIR}/deno"
    chmod 755 "${MACOS_DIR}/deno"
    BUNDLE_BINARIES+=("Contents/MacOS/deno")
  else
    echo "WARNING: --with-deno requested but deno not found; continuing without deno." >&2
  fi
fi

echo "==> [5/6] Bundling slim libmpv and transitive dylibs..."
python3 "${ROOT_DIR}/scripts/bundle_dylibs.py" \
  --app "${APP_DIR}" \
  --binaries "${BUNDLE_BINARIES[@]}"

echo "==> [6/6] Stripping local symbols and ad-hoc signing RuTube.app..."
find "${FRAMEWORKS_DIR}" -type f -name '*.dylib' -print0 | while IFS= read -r -d '' dylib; do
  /usr/bin/strip -x "${dylib}" 2>/dev/null || true
  /usr/bin/codesign --force --sign - "${dylib}" >/dev/null 2>&1
done
/usr/bin/codesign --force --sign - "${MACOS_DIR}/yt-dlp" >/dev/null 2>&1
if [[ -x "${MACOS_DIR}/deno" ]]; then
  /usr/bin/codesign --force --sign - "${MACOS_DIR}/deno" >/dev/null 2>&1
fi
/usr/bin/codesign --force --sign - "${MACOS_DIR}/rutube-app" >/dev/null 2>&1
/usr/bin/codesign --force --sign - "${APP_DIR}" >/dev/null 2>&1

/usr/bin/codesign --verify --deep --strict "${APP_DIR}"

BUNDLE_SIZE="$(du -sh "${APP_DIR}" | awk '{print $1}')"
echo ""
echo "SUCCESS! Built slim self-contained bundle:"
echo "  Path: ${APP_DIR}"
echo "  Size: ${BUNDLE_SIZE}"
du -sh "${CONTENTS_DIR}"/* "${MACOS_DIR}"/*
echo "  Run:  open \"${APP_DIR}\""
