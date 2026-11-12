<p align="center">
  <img src="docs/logo.png" alt="ClipCrop" width="128">
</p>

# ClipCrop

Cut one range out of a video, crop a rectangle, save the result next to the source. ffmpeg does the encoding.

[![Baixar](https://img.shields.io/badge/baixar-v0.1.0-4f9be0?style=for-the-badge)](https://github.com/Chrisdbhr/clipcrop/releases/latest)

The button downloads the newest release. The badge shows which version that is, and the release workflow updates it on every tag.

## How it works

Open a clip, then work on the timeline and on the preview.

- Left click on the timeline sets the start and moves the playhead there. Right click sets the end. Middle click or Shift+left moves the playhead without touching the selection.
- Drag a handle on the crop rectangle to resize it. Guides for 16:9, 4:3, 1:1 and 9:16 appear while you drag and snap within 5%. Hold Shift to keep the ratio you started with, Alt to grow from the centre.
- Space plays the selection with sound. I and O set the start and end from the keyboard.
- Ctrl+Z undoes, Ctrl+Y redoes.
- Opening a clip starts playing. Releasing the start marker plays from the new start; releasing the end marker plays the last two seconds, so the cut frame is seen and heard.

Save writes `<name>_clip.mp4` beside the source and never overwrites. The GIF button writes `<name>_clip.gif` at 480 px wide, 15 fps, no audio, with burned captions if you asked for them.

## Output

The MP4 uses H.264 High profile in yuv420p with faststart. Every audio track is kept: the probe lists them all and each one is mapped, re-encoded to AAC-LC when the source codec is not safe inside MP4 (AC3, DTS, Opus, Vorbis). Language tags survive. A three track file comes out with three tracks.

## Releases

Every push to `main` runs the tests, works out the next version from the commit messages, and publishes a release with generated notes:

- `feat: ...` bumps the minor version
- `fix: ...` and any other prefix bump the patch version, so every commit ships
- `!` or `BREAKING CHANGE` bumps the major version
- `[skip release]` in the message skips the release

The badge at the top is updated by the same job. Pull requests run the tests only.

The release body is built from the commits themselves, grouped into Features, Fixes and Other changes, and ends with one markdown link to the comparison. GitHub's own generator is not used: it only lists merged pull requests, so a repository that pushes straight to main gets a body with nothing but a bare changelog URL.

## Subtitles

The **Transcrever** button lights up when the app finds faster-whisper. It transcribes the current selection and writes `<name>_clip.srt` and `<name>_clip.ass` beside the source.

Lookup order: `whisper.json` next to the executable (or in `%APPDATA%\ClipCrop`), then `CLIPCROP_WHISPER_PYTHON`, `CLIPCROP_WHISPER_MODEL` and `CLIPCROP_WHISPER_LANGUAGE`, then `python` on PATH. A config file looks like this:

```json
{ "python": "C:\\path\\.venv\\Scripts\\python.exe", "model": "medium", "language": "pt" }
```

The **Legenda** selector decides how the text reaches the video: `embutida` adds a soft `mov_text` track you can turn off in the player, `queimada` draws it into the picture.

Burned captions follow the TikTok safe zone on vertical video. The block sits at 62% of the height, which clears the 130 px top bar and the 484 px bottom UI of a 1080x1920 frame, with 8% side margins and at most 3 words per caption. Horizontal video gets a normal lower third instead.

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
