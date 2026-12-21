# Cutline

A fast desktop video editor for Windows, written in Rust with egui and FFmpeg.

## Install

1. Download the latest `Cutline-…-windows-x64.zip` from [Releases](../../releases/latest).
2. Unzip it anywhere and run `Cutline.exe`.

The app checks for new versions on startup and updates itself with one click.

## Status

v0.1: app shell, media import with probing (drag and drop or Import), auto-update.
Next: timeline, preview, split/trim and MP4 export.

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
