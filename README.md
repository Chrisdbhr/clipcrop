# <img src="docs/logo.png" alt="ClipCrop" width="32"> ClipCrop

Cut one range out of a video, crop a rectangle, save the result next to the source. ffmpeg does the encoding.

[<img src="https://img.shields.io/badge/baixar-v1.3.0-4f9be0?style=for-the-badge" alt="Baixar">](https://github.com/Chrisdbhr/clipcrop/releases/latest)

The button downloads the newest release. The badge shows which version that is, and the release workflow updates it on every tag.

Every release also ships `ClipCrop.zip`, which is what the [Chris Jogos launcher](https://public.chrisjogos.com/launcher/setup/chrisjogoslauncher-win-Setup.exe) installs: the content entry points at `releases/latest/download/ClipCrop.zip`, so a new release reaches the launcher without touching the site.

## How it works

Open a clip, then work on the timeline and on the preview. The crop starts as the largest 9:16 rectangle, because that is the shape short-form video wants.

### Areas

An area is a rectangle plus its own time range. Save renders **every area, in time order, joined into one file** — that is how several small moments become a single clip.

- **Shift+drag on the picture** draws another area. It inherits the active area's time range.
- **Shift+drag on the timeline** creates an area over the dragged range, with the active area's rectangle. **Shift+drag on a band** moves that area instead, keeping its length; holding Shift over a band turns it solid with a dashed outline and the cursor becomes a grab hand.
- **Ctrl+click** an area (on the picture or on the timeline) deletes it. Holding Ctrl over a band turns it transparent with a red outline first, so you see what the click would remove. The last area cannot be deleted.
- Left click inside an area moves that area's start to the click; right click moves its end. Middle click only moves the playhead and starts playback where you release it — inside an area it loops in that area, outside every area it plays freely from the click to the end of the file.
- Left click outside every area moves the nearest area's start to the click; right click does the same for its end.
- `N` adds an area after the active one, `Tab` cycles, `1`–`9` jump straight to one, `Delete` removes the active one.

Each band shows its own length, milliseconds included, and changes colour as it grows: **yellow** past 30 s, **orange** past 60 s, **red** past 90 s. A band too narrow to print the text shows the same value in an instant tooltip on hover. These are suggestions for vertical feeds, not platform limits — YouTube Shorts accepts up to 180 s, Instagram Reels 3 min and TikTok 10 min. The thresholds live in `LENGTH_WARN`, `LENGTH_LONG` and `LENGTH_OVER` in `ui/app.js`.

The strip under the timeline is a read-only summary, not a form: the active area, its length with the same colour hint, the crop size, and the source's dimensions, frame rate and full length. The only controls there are **Áudio**, **Legenda**, **Overlay** and **Fundo desfocado**.

### Timeline zoom

The **mouse wheel** over the timeline zooms around the pointer: the moment under the cursor stays under the cursor, so you can dive into a cut without losing your place. **Shift+wheel** pans the window, and so does dragging the ruler strip at the top. The badge on the right shows the current magnification (`1.0×` is the whole video); clicking it — or double-clicking the ruler — goes back to full width.

A ruler with labelled ticks sits above the track, with faint vertical grid lines running down the body, so the scale is readable at any zoom: the label interval is picked from `[0.1 … 1800]` s so two labels are never closer than 64 px, and ticks subdivide down to `step / 5`. While playing, a zoomed window follows the playhead instead of letting it run off the edge. Zoom resets when another clip is opened and is not stored in the project — it is a view, not an edit.

The window opens maximized, so the timeline gets the full width of the screen.

### Crop

- Drag a handle to resize. The default grows the rectangle **from its centre**; holding **Alt** anchors the opposite edge instead.
- **Shift** keeps the ratio the drag started with. Guides for 16:9, 4:3, 1:1 and 9:16 appear while you drag and snap within 5%.
- `R` puts the active area back to 9:16.
- The crop may leave the picture. Drag an edge past the video and the output grows to include the extra space; the picture stays where it is inside the larger canvas. This is how a facecam gets a band above the game. The preview zooms out to fit the extra canvas, with a margin so edge handles stay reachable.

### Overlay

Use **Overlay** to copy a region of the picture — the facecam, a scoreboard, a chat — somewhere else in the output.

- The cyan box on the video is the source; the amber box on the canvas is the copy. Drag either one to move it; the eight handles resize it freely, with no aspect lock.
- The copy is composited after the crop and before burned captions, so a caption stays readable over it.
- The destination is stored relative to the canvas, so it keeps its place in the output when the crop moves or grows.
- Turning **Fundo desfocado** on fills the margin left by an out-of-picture crop with the same video scaled to cover the canvas, blurred and darkened, instead of solid black. It sits behind the picture, so only the margin is affected.
- Overlay and background travel in the project file with the areas and crops.

### Playback

- Space plays the active area with sound. `I` and `O` set its start and end from the keyboard.
- Playback loops inside the active area and keeps going until you press Space (or the Play button) to stop. Switching areas, exporting or transcribing pauses it and then resumes from the active area's start.
- Ctrl+Z undoes, Ctrl+Y redoes — across areas, crops, ranges and the playhead.
- Opening a clip starts playing. Releasing a start marker plays from the new start; releasing an end marker plays the last two seconds, so the cut frame is seen and heard.
- After transcribing, playing with **queimada** selected draws the caption exactly where the export will burn it.

Save writes `<name>_clip.mp4` beside the source and never overwrites. The GIF button writes `<name>_clip.gif` at 480 px wide, 15 fps, no audio, with burned captions if you asked for them.

The hint line at the bottom follows the pointer: crop shortcuts over the picture, timeline shortcuts over the timeline.

The gear button at the right end of the toolbar opens the settings: the Windows context-menu entry (“Editar com ClipCrop”), plus the version, the encoder and the log path. The menu entry points at the build that is running: start a newer ClipCrop and Explorer launches that copy from then on, so a downloaded release takes over without touching the settings again.

## Opening

The stage starts loading the file before ffprobe finishes, so the first frame does not wait for the metadata. If the first frame takes more than 0.7 s, ffmpeg grabs a still and shows it while the video opens.

While that runs, the stage shows the file name, the current phase (reading the container, preparing an MKV/AVI/TS preview, opening the first frame) and a progress bar. Until the player reports bytes read, the bar slides; after that it shows the fraction it actually has. The indicator clears with the first decoded frame.

MKV, AVI and TS are remuxed once to a cached faststart MP4 in `%TEMP%\clipcrop-preview` — WebView2 cannot stream those containers reliably. MP4, MOV and WebM play directly: the asset protocol answers range requests, so a 286 MB file reached its first frame in about 120 ms on the test machine. The log records `open: src set / probe / metadata / first frame` for every open.

## Project

Every edit is saved automatically to `<video file name>.clipcrop.json` beside the video: areas, crops, time ranges, the chosen audio track, the subtitle mode, the caption paths, the overlay copy and the margin fill. Opening the same video restores all of it, including the burned-caption preview.

The file sits next to the source on purpose — it survives reinstalls and travels with the video. A project is only applied when its recorded duration and dimensions still match the file, so re-encoding or replacing the video starts clean instead of loading stale areas. If a caption file was deleted, the areas still come back and the missing caption is logged.

## Logs

Everything the app does — ffmpeg argv, export result, each transcription, project writes, frontend errors — goes to `%TEMP%\clipcrop-rs.log`. The gear dialog has an **Abrir log** button that opens Explorer with the file selected, so it can be attached to a bug report.

## Output

The MP4 uses H.264 High profile in yuv420p with faststart. Every audio track is kept: the probe lists them all and each one is mapped, re-encoded to AAC-LC. Language tags survive. A three track file comes out with three tracks.

The longest side of the output is capped at **1920 px** (`MAX_OUTPUT_SIDE` in `crop_math.rs`): a 2160×2160 crop of a 4K recording comes out at 1920×1920, and a full 4K frame at 1920×1080. The aspect is kept and the size stays even. Smaller crops are never upscaled; the summary chip's tooltip says when the export is smaller than the crop.

A crop that leaves the picture is composed at its full canvas size before the scale, so a 9:16 canvas with an extra band above the game keeps the output dimensions the preview shows. The margin is black or the blurred cover-scale, and the overlay copy is drawn at its destination before captions are burned.

The progress bar counts the whole selection, so four short areas read as one job from 0 to 100%. A single area is seeked before the input, and a multi-area export seeks to the first cut and trims relatively inside the graph — without that, ffmpeg decodes a 5 GB 4K file from frame 0 for every cut. Measured on a 3081 s 4K recording: four areas of 22.8 s went from **8 min 1 s** to **2 min 12 s**, and the output dropped from 2160×2160 to 1920×1920.

When the source has more than one track, **Áudio** picks which one comes out first: players and social networks take the first track as the default, so that is the one they will play. The chosen track is also flagged `default` in the container, and the preview remuxes the file on the fly so the same track is what you hear while editing.

Every clip is normalized on save. Before encoding, one audio-only pass measures the selection's integrated loudness and the whole clip gets that single fixed gain to bring it to **-14 LUFS**, the programme level YouTube, TikTok and Reels expect. A static peak limiter holds the loudest moments near -2 dBTP, leaving room for the AAC encoder's overshoot. The gain is constant from first sample to last: no compressor, no dynamic normalizer, so the volume never rises or falls mid-clip. A quiet source — a game recorded low, a phone capture — comes out audible. Silence stays silent. The same gain goes to every track.

Audio is always re-encoded to AAC-LC: a stream copy would skip the gain.

Several areas are joined with one `filter_complex`: each segment is trimmed, cropped and fitted to the first area's size (scaled, then padded if the aspect differs, never stretched), and the audio tracks are concatenated per track and normalized together. One area keeps the simple `-ss`/`-t` path.

## Releases

Every push to `main` runs the tests, works out the next version from the commit messages, and publishes a release with generated notes:

- `feat: ...` bumps the minor version
- `fix: ...` and any other prefix bump the patch version, so every commit ships
- `!` or `BREAKING CHANGE` bumps the major version
- `[skip release]` in the message skips the release

The badge at the top is updated by the same job. Pull requests run the tests only.

The release body is built from the commits themselves, grouped into Features, Fixes and Other changes, and ends with one markdown link to the comparison. GitHub's own generator is not used: it only lists merged pull requests, so a repository that pushes straight to main gets a body with nothing but a bare changelog URL.

## Subtitles

The **Transcrever** button lights up when the app finds faster-whisper. It transcribes **every area** in one go, writing `<name>_clip.srt` and `<name>_clip.ass` beside the source (`_area2`, `_area3` for the others). Each area keeps its own captions, and a multi-area export burns each one into its own segment. If one area fails (silence, for example), the others still keep their captions and the status line names the failure.

If the start of an area moves after transcribing, every caption would shift, so the Legenda selector shows a **desatualizada** badge and Save refuses until you transcribe again. Moving only the end is harmless and allowed.

Lookup order: `whisper.json` next to the executable (or in `%APPDATA%\ClipCrop`), then `CLIPCROP_WHISPER_PYTHON`, `CLIPCROP_WHISPER_MODEL` and `CLIPCROP_WHISPER_LANGUAGE`, then `python` on PATH. A config file looks like this:

```json
{ "python": "C:\\path\\.venv\\Scripts\\python.exe", "model": "medium", "language": "pt" }
```

The **Legenda** selector decides how the text reaches the video: `embutida` adds a soft `mov_text` track you can turn off in the player, `queimada` draws it into the picture. Embedded tracks need a single area; burned captions work with any number.

Burned captions use the short-form layout on **anything narrower than 16:9** — vertical, square and even 4:3: at most **3 words per caption**, with the block a little below the centre (58% of the height) and 8% side margins. Only a 16:9 or wider frame keeps a conventional lower third. A sentence is fragmented into three-word bursts, which is what short-form editing looks like and what keeps one long line from covering the picture.

The caption band is drawn on the preview as a dashed strip and can be **dragged up or down**; the ASS behind it is rewritten in place, so the burned text moves with it without transcribing again. The strip sits above the crop box, so it stays grabbable. Its position is saved in the project file.

The preview follows the playhead, not the active area: while playing, the caption switches by itself as the cursor crosses from one area into the next, and changing the Legenda selector uses the cursor position at that moment.

## Requirements

- ffmpeg and ffprobe on PATH.
- WebView2 runtime, which ships with Windows 10 and 11.

## Build

```powershell
cd tauri
cargo build --release
copy target\release\ClipCrop.exe ..\publish\ClipCrop.exe
```

Tests:

```powershell
cd shared
cargo test
```

## Command line

```
ClipCrop.exe "C:\path\clip.mp4"   open that file
ClipCrop.exe --install-shell      add the right-click verb and the Open with entry
ClipCrop.exe --uninstall-shell    remove both
ClipCrop.exe --selftest [clip]    headless check: tools, NVENC, probe, export
ClipCrop.exe --uitest "clip.mp4"  hidden window, drives the real UI, prints the result
```

Logs go to `%TEMP%\clipcrop-rs.log`.
