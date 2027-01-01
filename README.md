# Cutline

A fast, free video editor for Windows. Cut your clips, stack layers, crop, mix audio and export
to MP4 or GIF at exactly the file size you need.

## Install

1. Open the [latest release](../../releases/latest) and download
   `Cutline-…-windows-x64.zip`.
2. Unzip it into any folder, for example `Documents\Cutline`.
3. Run `Cutline.exe`.

That's all. Nothing else needs to be installed, and everything Cutline needs is in that folder.
Windows may say "Windows protected your PC" the first time. Click **More info**, then
**Run anyway**.

**Updates are automatic.** When a new version is out, Cutline downloads it when you open it,
shows a progress bar with the time left, and restarts into the new version. Your projects and
videos are never touched.

## What it can do

**Editing**
- Import videos, audio and images by dropping them on the window or with the Import tile.
  Long, high-bitrate recordings (like 2-hour OBS 1440p60 files) open quickly.
- Big recordings get a light 540p proxy in the background, so the preview plays smoothly.
  Export always uses the originals. Turn proxies off or clear them in the Project panel.
- Pick the preview quality next to the player controls, from 360p up to full resolution.
  Auto is the smoothest. Exports aren't affected.
- Timeline with a main track, overlay video tracks (picture-in-picture) and audio tracks.
  Drag files from the media bin onto any track.
- Split, trim or stretch by dragging clip edges (text and images can be any length), move clips between tracks, detach audio, delete.
  Edges snap to other clips and the playhead.
- Cut or copy clips and paste them at the playhead, in as many spots as you want.
- Select several files or clips by dragging a box around them, or with Ctrl/Shift-click.
  Drag any selected clip to move the whole selection together.
- Markers: click Marker (or press M) to mark the moment at the playhead and type a note, like
  "somebody laughing". Notes show on the timeline. Click a marker to jump to it and edit its
  note, or drag it to move it. Markers stay with their moment when you cut the video.
- Hide, mute or lock each track.
- Unlimited undo and redo.

**Clips and canvas**
- Move, resize, flip and fade clips in the side panel, or right in the preview: drag a clip to
  move it, drag an edge to change just its width or height, drag a corner (or scroll) to resize
  it in proportion. Hold Shift on a corner to resize freely.
- Align a clip to the left, right, top, bottom or center with one click. Dragging snaps to the
  same places.
- Crop from a clip's right-click menu, with handles right on the preview.
- Volume, fade in and fade out per clip, with waveforms on the timeline.
- Speed from 0.25× to 100× per clip. The sound keeps its normal pitch, and is silent above 16×.
- Text: click the Text tile to add a title at the playhead. Pick any font installed on your
  PC, its size, colour and outline, and drag it around in the preview.
- Transitions: fade the picture in and out, and cross-fade between clips on the main track.
  On the main track, fades go to the background colour (black unless you change it).
- Colour: brightness, contrast, saturation and temperature per clip.
- Canvas shapes: source, 16:9, 9:16 (Shorts/TikTok), 1:1, 4:5, 4:3 and 21:9, plus a background
  colour.
- Resize any area (media, preview, clip settings, timeline) by dragging the gaps between them.
  The layout is remembered.

**Projects**
- Save and open projects (`.cutline` files).
- If you move your videos, "Locate folder…" finds them again by name.
- Your work is autosaved every 30 seconds. If Cutline or your PC crashes, it offers to restore
  it the next time you open it.

**Export**
- MP4 with H.264 or H.265, on the CPU or on an AMD GPU (much faster). Fast, Balanced or Best.
- Three ways to choose the size:
  - **Quality**: keeps it looking like the source. The size is estimated by encoding a few
    short samples of your actual video.
  - **Bitrate**: you pick the Mbps.
  - **Target size**: for example exactly 10 MB for Discord. The estimate is usually within 2–3%.
- GIF export with a proper colour palette.
- Presets: Discord 10 MB, Discord Nitro 500 MB, YouTube, Shorts/TikTok, a small H.265 archive
  and GIF. You can also save your own.
- Export the whole project, the part between the in and out marks, or only the selected clips.

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| Space or K | Play / pause |
| L | Play |
| J | Back 5 seconds |
| ← / → | One frame back / forward (hold Shift for 1 second) |
| Home / End | Go to start / end |
| S | Split at the playhead |
| Delete | Delete selected clips |
| Ctrl+X / Ctrl+C | Cut / copy selected clips |
| Ctrl+V | Paste at the playhead, as many times as you like |
| Ctrl+D | Detach audio |
| T | Add text |
| M | Add a marker with a note |
| I / O | Mark in / out (Alt+X clears them) |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Ctrl+S / Ctrl+Shift+S | Save / save as |
| Ctrl+O | Open project |
| Ctrl+E | Export |
| Ctrl+mouse wheel | Zoom the timeline |
| Enter or Esc | Finish cropping |

You can change any of these under Project → Keyboard shortcuts.

## Coming next

More polish based on feedback. Ideas are welcome (see below).

## Problems or ideas

Open an [issue](../../issues) and describe what happened. A screenshot helps.
If Cutline crashed, also attach `crash.log` from `%APPDATA%\Cutline` (paste that into the
Explorer address bar).

## License

Cutline is free software under the GNU GPL v3. It uses FFmpeg.
