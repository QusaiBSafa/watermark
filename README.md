# Watermark

A small desktop app for macOS and Linux that does one job: **put your logo on a video without visibly changing its quality**.

Pick a logo and one or more videos, choose where the logo goes, and click **Add watermark**. The app uses [FFmpeg](https://ffmpeg.org) under the hood.

## What "no quality change" means here

Burning a logo into the picture changes pixels, so the video stream has to be re-encoded. The app keeps that invisible and leaves everything else alone:

| Kept exactly | How |
| --- | --- |
| Audio tracks | Copied byte-for-byte (`-c:a copy`), unless the chosen container can't hold the codec |
| Subtitles, chapters, metadata | Copied (`-map_metadata 0`, `-map_chapters 0`) |
| Resolution, frame timing, frame count | Unchanged (`-fps_mode passthrough`, no scaling) |
| Codec family, bit depth, pixel format, colour tags | Matched to the source (H.264 → x264, HEVC/10-bit → x265, VP9 → VP9, ProRes → ProRes) |
| Pixels away from the logo | Overlay runs in the source's own pixel layout, so nothing else is converted |

Quality modes:

- **Visually lossless (default)**: x264 CRF 17 / x265 CRF 18, `slow` preset. Looks identical to the source, similar file size.
- **Lossless**: x264 `-qp 0` (or x265 lossless / FFV1). Every pixel outside the logo is bit-exact (this is covered by a test), but files are 5–20× larger.
- **Fast**: your GPU encoder (VideoToolbox on Mac, NVENC / VAAPI / QSV on Linux), detected with a real test encode at startup.

## Features

- Logo: PNG/JPG/WebP/SVG/GIF, with transparency
- Position: 9 anchors, margin X/Y, size as % of video width (looks the same on 720p and 4K), opacity
- Time range: show the logo only between two times
- Output: same format as source, MP4, MOV or MKV; output folder; file-name suffix; never overwrites originals
- Exact preview: a frame rendered by FFmpeg with the same filter as the final encode, with a time scrubber
- Batch queue with progress, speed, ETA, cancel, retry, and "Show in folder"
- Source info (codec, resolution, fps, pixel format, bitrate, colour, audio, subtitles)
- Presets, drag and drop, the exact FFmpeg command and any error log shown per video

## Install on Ubuntu

### Option 1: install the .deb (easiest)

1. Download `Watermark_0.1.0_amd64.deb`. You can get it from the repository's **Releases** page, or from the latest **Build** run under the **Actions** tab, in the `watermark-linux` artifact (unzip it first).
2. Install it. FFmpeg is installed automatically as a dependency:

   ```bash
   sudo apt install ./Watermark_0.1.0_amd64.deb
   ```

3. Open **Watermark** from the app menu, or run `watermark` in a terminal.

To uninstall: `sudo apt remove watermark`.

The `.AppImage` in the same download also works without installing. You need FFmpeg on the system (`sudo apt install ffmpeg`), then run `chmod +x Watermark_*.AppImage && ./Watermark_*.AppImage`.

### Option 2: build from source

```bash
# 1. System packages (Ubuntu 22.04 or 24.04)
sudo apt update
sudo apt install -y ffmpeg git curl build-essential file \
  libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf

# 2. Rust
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# 3. Node.js 20+ (Ubuntu's own nodejs package is too old)
curl -fsSL https://deb.nodesource.com/setup_22.x | sudo -E bash -
sudo apt install -y nodejs

# 4. Build and install
git clone https://github.com/QusaiBSafa/watermark.git
cd watermark
npm ci
npm run tauri build
sudo apt install ./target/release/bundle/deb/*.deb
```

To run it in development mode with hot reload instead: `npm run tauri dev`.

## macOS

Download the `.dmg` from the same places (artifact `watermark-macos`). Install FFmpeg with `brew install ffmpeg`. The app finds Homebrew's FFmpeg automatically. Builds are not signed yet, so the first time, right-click the app and choose **Open**.

## FFmpeg

The app looks for `ffmpeg` and `ffprobe` in this order: the path set under **FFmpeg settings**, next to the app binary, on `PATH`, then `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin` and `/snap/bin`.

FFmpeg is **not bundled**. The app calls the FFmpeg already on your system, so this repository contains no FFmpeg code and its licence isn't affected by FFmpeg's GPL/LGPL terms. Bundling a static FFmpeg as a Tauri sidecar later is a small change: drop the binaries next to the app and they are picked up first.

## Project layout

```
crates/watermark-core/   Rust engine: find FFmpeg, probe, build the command, run with progress/cancel
  tests/ffmpeg_e2e.rs    End-to-end tests that run real encodes and check the output
src-tauri/               Tauri 2 app shell: commands the UI calls
src/                     UI (TypeScript, no framework)
.github/workflows/       CI: tests, then .deb/.AppImage (Linux) and .dmg (macOS) bundles
```

Run the engine tests (needs FFmpeg installed): `cargo test -p watermark-core`.
