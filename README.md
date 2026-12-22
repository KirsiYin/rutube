<div align="center">
  <img src="assets/AppIcon.png" width="112" height="112" alt="RuTube App Icon" />

  <h1>RuTube</h1>
  <p><strong>A fast, lightweight, ad-free YouTube desktop app for macOS, Windows, and Linux.</strong></p>
  <p>Built natively with Rust 2024, GPUI 0.3, Metal/GPU acceleration, and libmpv — zero browser bloat, zero pre-roll ads, and a fraction of the RAM.</p>

  <p>
    <a href="https://github.com/KirsiYin/rutube/releases/latest"><img src="https://img.shields.io/github/v/release/KirsiYin/rutube?label=release&color=e85d04" alt="Release" /></a>
    <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-111827" alt="Platforms: macOS | Windows | Linux" />
    <img src="https://img.shields.io/badge/rust-1.85%2B%20(2024)-e85d04" alt="Rust 1.85+ (2024)" />
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-0ea5e9" alt="License: GPL-3.0" /></a>
  </p>

  <br />

  <img src="assets/screenshot-watch.png" width="100%" alt="RuTube Watch Screen" />
</div>

---

## Why RuTube?

Watching YouTube in a web browser often means sitting through ads, sponsored segments, sluggish JavaScript pages, and over 800 MB of memory across a dozen background processes.

**RuTube** replaces the browser tab with a clean, native desktop app designed to feel instant and stay out of your way:

- **Ad-Free by Design** — Watch videos in up to 4K / 1080p60 (or Audio Only) with no pre-roll, mid-roll, or banner ads.
- **Built-in SponsorBlock** — Automatically skips sponsor reads, intros, outros, and self-promotions, with color-coded segments directly on the seek bar.
- **Floating Picture-in-Picture & Background Audio** — Pop out an always-on-top mini video window (`P`), or close the main window to keep music and podcasts playing in the background (click the Dock icon anytime to reopen).
- **Local Download (Up to 1080p / Audio Only)** — Save permitted videos up to 1080p or M4A audio locally without requiring `ffmpeg`, complete with live progress, cancellation, and a native folder picker *(see [Disclaimer](#disclaimer) below)*.
- **Private & Local-First — Optional 1-Click QR / Device Code Sign-In** — Use RuTube completely anonymously with local Subscriptions, Watch Later, Watch History, and automatic resume positions. Want your personalized YouTube Home feed, Watch Later, Likes, and Subscriptions? Sign in directly in Settings by scanning the QR code with your phone or opening `google.com/device` — zero Google Cloud setup and zero browser permissions required (tokens stored securely in your OS Keychain).
- **Fluid Responsive Grid & Live Search Suggestions** — Smooth 16:9 responsive Home layout with infinite scroll, personalized topic chips, and real-time debounced YouTube autocomplete with keyboard navigation.
- **True Native Performance** — Hardware-accelerated Apple VideoToolbox decoding + zero-copy Metal rendering (`CVPixelBuffer` / `IOSurface`) + GPU-rendered GPUI interface.

---

## Lightweight by the Numbers

Measured on Apple Silicon macOS (`1360×860` window, steady-state):

| Scenario | RuTube.app | Google Chrome (YouTube Web) |
| :--- | :---: | :---: |
| **Home Feed RAM** | **~182 MB** | ~693 MB *(3.8× heavier)* |
| **Home Feed Idle CPU** | **0.2%** | 3.1% *(15× higher)* |
| **1080p60 Playback RAM** | **~241 MB** | ~807 MB *(3.3× heavier)* |
| **Processes / Threads** | **1 process / 13–24 threads** | 14–15 processes / 209–275 threads |

---

## Quick Start (macOS)

### Option 1: Build the Self-Contained `RuTube.app` (~67 MB)

No Homebrew `mpv` or `yt-dlp` installation required to run the packaged app — everything is bundled inside `dist/RuTube.app`.

```bash
# 1. Build the slim playback-only FFmpeg + libplacebo + libmpv stack (one-time)
./scripts/build_slim_mpv.sh

# 2. Build and sign dist/RuTube.app
./scripts/bundle_macos.sh

# 3. Launch RuTube
open dist/RuTube.app
```

You can also open any YouTube link straight into RuTube from the terminal:

```bash
open -a dist/RuTube.app --args "https://www.youtube.com/watch?v=aqz-KE-bpKQ"
```

> **Tip:** Pass `--offline` to `./scripts/bundle_macos.sh` to reuse cached binaries on subsequent builds, or `--with-deno` to bundle a standalone `deno` sidecar.

### Option 2: Run Directly with Cargo (Developers)

```bash
# Install system dependencies if not using the slim build
brew install mpv yt-dlp pkg-config

# Run in release mode (recommended for smooth 60fps playback)
cargo run --release -p rutube-app
```

> `gpui_platform` uses `runtime_shaders`, so only macOS Command Line Tools are needed — no full Xcode installation required.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Space` / `K` | Play / Pause |
| `←` / `→` | Seek `-5s` / `+5s` |
| `J` / `L` | Seek `-10s` / `+10s` |
| `↑` / `↓` | Volume Up / Down |
| `M` | Mute / Unmute |
| `F` | Toggle Fullscreen |
| `P` / `⌘⇧P` | Toggle Floating Picture-in-Picture |
| `I` | Toggle In-App Mini-Player |
| `/` or `⌘K` | Focus Search / Paste YouTube Link |
| `⌘1` | Go to Home |
| `⌘,` | Open Settings |
| `⌘[` | Navigate Back |
| `Esc` | Exit Fullscreen / Close PiP |
| `⌘Q` | Quit RuTube Completely |

---

## Project Structure

```text
rutube/
├── assets/                     # App icon and screenshots
├── scripts/                    # Slim FFmpeg/libmpv build & standalone macOS bundler
└── crates/
    ├── rutube-core/            # Domain models, traits, formatting, stream selector
    ├── rutube-youtube/         # YouTube catalog, OAuth/cookie sync, yt-dlp, SponsorBlock
    ├── rutube-storage/         # Local SQLite database, subscription importers, thumbnail cache
    ├── rutube-player/          # Audited libmpv 2.x FFI, render thread, SponsorBlock auto-skip
    └── rutube-app/             # GPUI 0.3 + gpui-component 1.0 native desktop UI
```

## Development Checks

```bash
# Run all unit & UI integration tests
cargo test --workspace

# Run strict Rust 2024 + Clippy pedantic lints
cargo clippy --workspace --all-targets -- -D warnings
```

## License

RuTube is licensed under the [GNU General Public License v3.0](LICENSE) (`GPL-3.0-only`).

---

## Disclaimer

> **Research Branch — Not Encouraged for General Use (Technical & Programming Demonstration Only)**
>
> - **Independent Project:** RuTube is an independent open-source desktop client and is not affiliated with, endorsed by, or sponsored by YouTube or Google LLC.
> - **Download Feature Scope & Intent:** The **Download** feature on this research branch (scoped to muxed streams up to 1080p and audio-only M4A files without `ffmpeg`) is implemented **strictly as an educational and programming demonstration** of Rust/GPUI techniques — async subprocess streaming, live progress parsing, deterministic task cancellation, and native OS file-manager integration.
> - **Authorized Content Only:** **We do not encourage or endorse downloading copyrighted, restricted, or unauthorized content.** You must use this feature **only for content you own or have explicit permission to download** (such as Creative Commons, public-domain media, or your own uploads).
> - **Limitation of Liability (No Warranty):** This software is provided **"AS IS"**, without warranty of any kind, express or implied. The author and contributors **disclaim all responsibility and legal liability** for any misuse, copyright infringement, violation of third-party Terms of Service, account restrictions, data loss, or any direct or indirect damages resulting from the use of this software. By downloading, building, or running this code, you agree that **you are solely responsible** for ensuring your usage complies with applicable local laws, copyright regulations, and platform Terms of Service.
