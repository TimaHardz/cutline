# Cutline

A fast desktop video editor for Windows, written in Rust with egui and FFmpeg.

## Install

1. Download the latest `Cutline-…-windows-x64.zip` from [Releases](../../releases/latest).
2. Unzip it anywhere and run `Cutline.exe`.

The app checks for new versions on startup and updates itself automatically.

## Status

v0.4: layers. Overlay video tracks (picture-in-picture) and extra audio tracks, drag media
from the bin onto any track, track hide/mute/lock. Move, resize, crop, flip and fade clips in
the inspector, or drag them and scroll to resize in the preview. Canvas presets (16:9, 9:16,
1:1, 4:5, 4:3, 21:9) with a background colour. Audio waveforms, volume, fades and detach
audio. Projects save as `.cutline` files, missing media can be relinked from a folder, and
unsaved work is autosaved every 30 s and offered back after a crash.

v0.3: new layout with thumbnails, filmstrip timeline, inspector and app icon.

v0.2: timeline with split, trim and delete; real-time preview with audio; undo/redo;
MP4 export (x264 or AMD GPU) with a live file size estimate and target-size mode.

Shortcuts: Space or K play/pause, L play, J back 5 s, S split, Delete remove clip,
Ctrl+D detach audio, ←/→ one frame (Shift: 1 s), Home/End, Ctrl+Z / Ctrl+Y,
Ctrl+S save, Ctrl+Shift+S save as, Ctrl+O open, Ctrl+E export.
Ctrl+mouse wheel zooms the timeline. Drag a clip's edge to trim it.

Next: full export options (GIF, presets, queue, sample-based size estimates).

## Building

Needs Rust (stable), FFmpeg 6–9.1 development files and libclang.

- **Windows:** download a `win64-gpl-shared` build from
  [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds/releases), set `FFMPEG_DIR` to
  the unzipped folder, add its `bin` to `PATH`, then `cargo run --release`.
- **Linux:** install `libavcodec-dev libavformat-dev libavutil-dev libswscale-dev
  libswresample-dev libavfilter-dev libavdevice-dev clang pkg-config`, then `cargo run`.

## Releasing

Bump `version` in `Cargo.toml` and push to `main`. Then publish a GitHub Release with a
matching tag (for example `v0.2.0`, target `main`). GitHub Actions builds the exe and attaches
the zip to the release; installed copies update from it.

## License

GPL-3.0-or-later. Release builds bundle FFmpeg with GPL encoders (x264, x265).
