//! Builds the ffmpeg argv for one export. Pure: usable in tests and for logging without spawning.

use std::path::{Path, PathBuf};

use super::crop_math::{
    MIN_CROP, RectI, SizeI, clip_name, even_down, even_floor, extends_outside, intersect,
    is_full_frame,
};
use super::ffprobe::AudioStream;

/// What fills the margin when the crop reaches past the picture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundMode {
    /// Solid black, the neutral default.
    #[default]
    Black,
    /// The same video scaled to cover the canvas, blurred and darkened.
    Blur,
}

/// One region of the source copied over the output: the facecam case.
///
/// `source` is in display (post-rotation) pixels and lives inside the picture. `dest` is in canvas
/// pixels, relative to the crop's top-left corner, so it stays put when the crop is resized or
/// moved. Both are freely resizable; no aspect ratio is enforced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct OverlaySpec {
    pub source: RectI,
    pub dest: RectI,
}

/// What the export produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    /// H.264 + AAC in MP4, every audio track kept.
    Mp4,
    /// Animated GIF, no audio.
    Gif,
}

/// How subtitles reach the output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubtitleMode {
    /// No subtitles.
    #[default]
    None,
    /// A soft track inside the MP4: toggleable in the player.
    Embed,
    /// Drawn into the picture, the way short-form video does it.
    Burn,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "mp4",
            OutputFormat::Gif => "gif",
        }
    }
}

/// Default GIF frame rate: smooth enough, far smaller than the source rate.
pub const GIF_FPS: u32 = 15;
/// Default GIF width cap. GIFs are huge; this keeps a 10 s clip in the low megabytes.
pub const GIF_MAX_WIDTH: i32 = 480;

/// Loudness every exported clip is brought to, in LUFS — the programme level YouTube, TikTok and
/// Reels expect. A quiet source (a phone recording, a game clip) gets raised to it.
pub const TARGET_LUFS: f64 = -14.0;
/// Linear ceiling for the peak limiter. 0.70 is about -3.1 dBFS: the AAC encoder overshoots the
/// sample peak by roughly 1.2 dB on real clips, which lands the output near -2 dBTP.
pub const LIMITER_CEILING: f64 = 0.70;
/// Gain bounds, so a broken measurement cannot produce a monstrous or inaudible track.
const MAX_GAIN_DB: f64 = 30.0;
const MIN_GAIN_DB: f64 = -30.0;
/// Anything this quiet is treated as silence: no gain, so a silent track stays silent.
const SILENCE_LUFS: f64 = -70.0;

/// One piece of a multi-area export: a time range plus the rectangle to keep from it.
///
/// Several segments are concatenated, in the order given, into a single output. Each one may carry
/// its own burned subtitle file, whose timings are relative to the segment start.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub crop: RectI,
    /// ASS file burned into this segment, after the geometry work.
    #[serde(default)]
    pub subtitle_file: Option<String>,
}

impl Segment {
    pub const fn new(start_seconds: f64, end_seconds: f64, crop: RectI) -> Self {
        Self {
            start_seconds,
            end_seconds,
            crop,
            subtitle_file: None,
        }
    }

    pub fn duration(&self) -> f64 {
        (self.end_seconds - self.start_seconds).max(0.0)
    }
}

/// Everything needed to turn a selection into an ffmpeg command line.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExportRequest {
    pub source: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    /// Crop rectangle in display (post-rotation) pixels.
    pub crop: RectI,
    pub display_size: SizeI,
    pub output_size: SizeI,
    pub rotation: i32,
    /// Every audio track of the source; all of them are mapped.
    #[serde(default)]
    pub audio_streams: Vec<AudioStream>,
    pub force_x264: bool,
    pub format: OutputFormat,
    pub gif_fps: u32,
    pub gif_max_width: i32,
    /// Subtitles: none, a soft track, or burned into the picture.
    #[serde(default)]
    pub subtitle_mode: SubtitleMode,
    /// Subtitle file to use (SRT for embed, ASS for burn).
    #[serde(default)]
    pub subtitle_file: Option<String>,
    /// ISO 639-2 code written on the embedded track.
    #[serde(default)]
    pub subtitle_language: String,
    /// Source index of the track that must come out first, so players and networks pick it.
    #[serde(default)]
    pub primary_audio: Option<u32>,
    /// Areas to concatenate. With one or none, the single `crop`/`start`/`end` path is used.
    #[serde(default)]
    pub segments: Vec<Segment>,
    /// Fill for the margin when the crop extends past the picture.
    #[serde(default)]
    pub background: BackgroundMode,
    /// Region copied over the composition, shared by every area.
    #[serde(default)]
    pub overlay: Option<OverlaySpec>,
    /// Constant gain in dB, measured from the selection's loudness (see [`measure_gain_db`]).
    /// The same gain is applied to the whole clip: no compressor, no riding the level.
    #[serde(default)]
    pub audio_gain_db: f64,
}

impl ExportRequest {
    /// Length of the selection in seconds.
    pub fn duration(&self) -> f64 {
        (self.end_seconds - self.start_seconds).max(0.0)
    }

    pub fn has_audio(&self) -> bool {
        !self.audio_streams.is_empty()
    }
}

/// Bitrate that keeps a track transparent enough without bloating the file.
pub fn audio_bitrate(channels: u32) -> &'static str {
    match channels {
        0 | 1 => "96k",
        2 => "192k",
        3 | 4 => "256k",
        _ => "384k",
    }
}

fn num(v: f64) -> String {
    let s = format!("{v:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
    if s.is_empty() { "0".into() } else { s }
}

/// Turns a measured integrated loudness into the constant gain that hits [`TARGET_LUFS`].
///
/// Silence (or a failed measurement) yields no gain: a silent track stays silent instead of
/// getting its noise floor lifted. The result is clamped so a bogus measurement cannot blast or
/// mute the output.
pub fn gain_for_loudness(measured_lufs: Option<f64>) -> f64 {
    let Some(lufs) = measured_lufs else {
        return 0.0;
    };
    if !lufs.is_finite() || lufs <= SILENCE_LUFS {
        return 0.0;
    }
    (TARGET_LUFS - lufs).clamp(MIN_GAIN_DB, MAX_GAIN_DB)
}

/// Reads one numeric field out of `loudnorm`'s JSON report (`input_i`, `input_tp`, ...).
pub fn parse_loudnorm_field(report: &str, key: &str) -> Option<f64> {
    let marker = format!("\"{key}\"");
    let start = report.find(&marker)?;
    let rest = report[start + marker.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
        .collect();
    digits.parse::<f64>().ok()
}

/// Reads `input_i` (integrated loudness in LUFS) out of `loudnorm`'s JSON report.
pub fn parse_loudnorm_input_i(report: &str) -> Option<f64> {
    parse_loudnorm_field(report, "input_i")
}

/// ffmpeg argv that measures the selection's integrated loudness on the primary audio track.
///
/// Audio only: no video is decoded. Segments are joined in the graph first, so the measurement
/// covers exactly the audio the export will contain.
pub fn loudness_args(r: &ExportRequest) -> Vec<String> {
    let mut args: Vec<String> = vec!["-hide_banner".into(), "-nostdin".into()];
    let track = ordered_audio(r).first().map(|s| s.index).unwrap_or(0);
    let measure = "loudnorm=I=-14:TP=-2:LRA=11:print_format=json";

    if r.segments.len() > 1 {
        let offset = r
            .segments
            .iter()
            .map(|s| s.start_seconds)
            .fold(f64::INFINITY, f64::min);
        let offset = if offset.is_finite() { offset } else { 0.0 };
        if offset > 0.0 {
            args.push("-ss".into());
            args.push(num(offset));
        }
        args.push("-i".into());
        args.push(r.source.clone());

        let n = r.segments.len();
        let mut chains: Vec<String> = Vec::new();
        let split_outs: String = (0..n).map(|i| format!("[m{i}s]")).collect();
        chains.push(format!("[0:a:{track}]asplit={n}{split_outs}"));
        for (i, segment) in r.segments.iter().enumerate() {
            chains.push(format!(
                "[m{i}s]atrim=start={}:end={},asetpts=PTS-STARTPTS[m{i}i]",
                num(segment.start_seconds - offset),
                num(segment.end_seconds - offset)
            ));
        }
        let ins: String = (0..n).map(|i| format!("[m{i}i]")).collect();
        chains.push(format!("{ins}concat=n={n}:v=0:a=1,{measure}[loud]"));
        args.push("-filter_complex".into());
        args.push(chains.join(";"));
        args.push("-map".into());
        args.push("[loud]".into());
        args.push("-f".into());
        args.push("null".into());
        args.push("-".into());
        return args;
    }

    let seek = r.start_seconds.max(0.0);
    args.push("-ss".into());
    args.push(num(seek));
    args.push("-t".into());
    args.push(num((r.end_seconds - seek).max(0.0)));
    args.push("-i".into());
    args.push(r.source.clone());
    args.push("-vn".into());
    args.push("-map".into());
    args.push(format!("0:a:{track}"));
    args.push("-af".into());
    args.push(measure.into());
    args.push("-f".into());
    args.push("null".into());
    args.push("-".into());
    args
}

/// Measures the selection and returns the constant gain (dB) that brings it to [`TARGET_LUFS`].
///
/// One audio-only pass over the selection. Any failure yields 0 dB, so a broken measurement
/// exports the clip at its original level instead of failing the export.
pub fn measure_gain_db(ffmpeg: &Path, r: &ExportRequest) -> f64 {
    if !r.has_audio() || r.format == OutputFormat::Gif {
        return 0.0;
    }
    let args = loudness_args(r);
    match super::ffmpeg::capture_stderr(ffmpeg, &args) {
        Ok(report) => gain_for_loudness(parse_loudnorm_input_i(&report)),
        Err(_) => 0.0,
    }
}

/// Audio filter for an export: one fixed gain for the whole clip, plus a peak limiter.
///
/// Nothing here rides the level — no compressor, no dynamic normalizer — so the volume cannot
/// swell or dip mid-clip. The limiter is static and only catches the peaks above its ceiling.
pub fn audio_level_filter(gain_db: f64) -> String {
    format!(
        "volume={}dB,alimiter=limit={}:level=false",
        num(gain_db),
        num(LIMITER_CEILING)
    )
}

/// Escapes a path for use inside an ffmpeg filter argument.
///
/// Measured on this build: only the quoted form with an escaped drive colon works on Windows.
/// `subtitles=C\:/a.ass` and `subtitles='C:/a.ass'` both fail, `subtitles='C\:/a.ass'` succeeds.
pub fn escape_filter_path(path: &str) -> String {
    let inner = path
        .replace('\\', "/")
        .replace('\'', "\\'")
        .replace(':', "\\:");
    format!("'{inner}'")
}

/// Returns the video filter chain, or None when neither a crop nor a scale is needed.
pub fn build_filters(r: &ExportRequest) -> Option<String> {
    build_filters_for(r, 0.0)
}

/// Same as [`build_filters`], with the timestamps of an input seeked by `seek` seconds.
///
/// The burn filter reads the ASS timeline, so it has to be shifted by the same amount the input
/// was seeked: otherwise the captions would be a few minutes late on a long recording.
pub fn build_filters_for(r: &ExportRequest, seek: f64) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    let crop_needed = !is_full_frame(r.crop, r.display_size);
    if crop_needed {
        parts.push(format!(
            "crop={}:{}:{}:{}",
            r.crop.w, r.crop.h, r.crop.x, r.crop.y
        ));
    }

    let crop_size = if crop_needed {
        SizeI::new(r.crop.w, r.crop.h)
    } else {
        SizeI::new(
            even_down(r.display_size.w as f64),
            even_down(r.display_size.h as f64),
        )
    };

    if r.output_size != crop_size {
        parts.push(format!(
            "scale={}:{}:flags=lanczos",
            r.output_size.w, r.output_size.h
        ));
    }

    // Burned subtitles go after the geometry work, so the ASS positions are in output pixels.
    if r.subtitle_mode == SubtitleMode::Burn
        && let Some(path) = r.subtitle_file.as_ref().filter(|p| !p.trim().is_empty())
    {
        let shift = if seek.abs() > 1e-6 {
            format!(":setpts=PTS+{}/TB", num(seek))
        } else {
            String::new()
        };
        parts.push(format!("subtitles={}{shift}", escape_filter_path(path)));
    }

    if parts.is_empty() {
        return None;
    }
    parts.push("setsar=1".into());
    Some(parts.join(","))
}

/// Filter graph for a GIF: crop, burned captions, downscale, fixed frame rate, then a two-pass
/// palette in one graph.
///
/// `palettegen`/`paletteuse` is what separates a clean GIF from a dithered mess; `stats_mode=diff`
/// spends the palette on the pixels that change, and `diff_mode=rectangle` only redraws those.
/// Captions are burned before the downscale so the ASS coordinates match the cropped frame.
pub fn build_gif_filters(r: &ExportRequest) -> String {
    let mut parts: Vec<String> = Vec::new();

    if !is_full_frame(r.crop, r.display_size) {
        parts.push(format!(
            "crop={}:{}:{}:{}",
            r.crop.w, r.crop.h, r.crop.x, r.crop.y
        ));
    }

    if r.subtitle_mode == SubtitleMode::Burn
        && let Some(path) = r.subtitle_file.as_ref().filter(|p| !p.trim().is_empty())
    {
        parts.push(format!("subtitles={}", escape_filter_path(path)));
    }

    let source_width = if is_full_frame(r.crop, r.display_size) {
        even_down(r.display_size.w as f64)
    } else {
        r.crop.w
    };

    let max_width = if r.gif_max_width > 0 {
        r.gif_max_width
    } else {
        GIF_MAX_WIDTH
    };

    // Never upscale: a small clip stays small.
    if max_width < source_width {
        parts.push(format!(
            "scale={}:-2:flags=lanczos",
            even_down(max_width as f64)
        ));
    }

    let fps = if r.gif_fps > 0 { r.gif_fps } else { GIF_FPS };
    parts.push(format!("fps={fps}"));
    parts.push("setsar=1".into());

    let head = parts.join(",");
    format!(
        "{head},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
    )
}

/// True when the crop leaves the picture, so the export has to build a canvas.
pub fn crop_reaches_outside(r: &ExportRequest) -> bool {
    extends_outside(r.crop, r.display_size)
}

/// True when this crop needs a composed canvas instead of a plain `crop` filter.
fn needs_composition(r: &ExportRequest, crop: RectI) -> bool {
    r.overlay
        .is_some_and(|overlay| sanitize_overlay(overlay, r.display_size).is_some())
        || extends_outside(crop, r.display_size)
}

/// Even rectangle and destination that can actually be used by the graph.
fn sanitize_overlay(overlay: OverlaySpec, frame: SizeI) -> Option<(RectI, RectI)> {
    let visible = intersect(overlay.source, frame);
    let source = RectI::new(
        even_floor(visible.x as f64),
        even_floor(visible.y as f64),
        even_down(visible.w as f64),
        even_down(visible.h as f64),
    );
    if source.w < MIN_CROP || source.h < MIN_CROP {
        return None;
    }

    let dest = RectI::new(
        even_floor(overlay.dest.x as f64),
        even_floor(overlay.dest.y as f64),
        even_down(overlay.dest.w as f64).max(MIN_CROP),
        even_down(overlay.dest.h as f64).max(MIN_CROP),
    );
    Some((source, dest))
}

/// Blur strength scaled to the canvas, in pixels.
fn blur_radius(canvas: SizeI) -> i32 {
    let shortest = canvas.w.min(canvas.h).max(2) as f64;
    (shortest / 24.0).round().clamp(4.0, 40.0) as i32
}

/// Filter chains that turn one input stream into the final crop canvas.
///
/// Geometry first, composition last:
/// 1. the visible part of the frame is cropped;
/// 2. a canvas of `crop.w`x`crop.h` is built, with black padding or a blurred cover-scale of the
///    same video underneath (only the margin is ever seen, because the visible part covers the
///    rest);
/// 3. the overlay source region is scaled to its destination and laid on top.
///
/// Returns the chains and the label holding the canvas. `prefix` keeps labels unique when several
/// segments share one graph.
fn compose_canvas(
    input: &str,
    crop: RectI,
    frame: SizeI,
    overlay: Option<OverlaySpec>,
    background: BackgroundMode,
    prefix: &str,
) -> (Vec<String>, String) {
    let visible = intersect(crop, frame);
    let outside = extends_outside(crop, frame);
    let blur = background == BackgroundMode::Blur && outside;
    let pip = overlay.and_then(|value| sanitize_overlay(value, frame));

    // One input is reused by the background, the foreground and the PiP, so split it first:
    // ffmpeg refuses to feed the same stream into more than one filter.
    let uses = 1 + usize::from(blur) + usize::from(pip.is_some());
    let mut chains: Vec<String> = Vec::new();
    let mut streams: Vec<String> = Vec::new();
    if uses == 1 {
        streams.push(input.to_string());
    } else {
        let outputs: String = (0..uses).map(|i| format!("[{prefix}x{i}]")).collect();
        chains.push(format!("{input}split={uses}{outputs}"));
        streams.extend((0..uses).map(|i| format!("[{prefix}x{i}]")));
    }

    let mut next = 0;
    let bg = if blur {
        let source = streams[next].clone();
        next += 1;
        let radius = blur_radius(SizeI::new(crop.w, crop.h));
        let label = format!("[{prefix}bg]");
        chains.push(format!(
            "{source}scale={w}:{h}:force_original_aspect_ratio=increase:force_divisible_by=2,\
             crop={w}:{h},boxblur=luma_radius={radius}:luma_power=2:\
             chroma_radius={radius}:chroma_power=2,\
             eq=brightness=-0.18:saturation=0.9{label}",
            w = crop.w,
            h = crop.h
        ));
        Some(label)
    } else {
        None
    };

    let foreground = streams[next].clone();
    next += 1;
    let fg = format!("[{prefix}fg]");
    if visible.x == 0
        && visible.y == 0
        && visible.w == even_down(frame.w as f64)
        && visible.h == even_down(frame.h as f64)
    {
        chains.push(format!("{foreground}null{fg}"));
    } else {
        chains.push(format!(
            "{foreground}crop={}:{}:{}:{}{fg}",
            visible.w, visible.h, visible.x, visible.y
        ));
    }

    // The base is the canvas: either the foreground itself (it covers it all), a pad, or the
    // blurred background with the picture laid over it at its true position.
    let base = if outside {
        let label = format!("[{prefix}base]");
        let pad_x = visible.x - crop.x;
        let pad_y = visible.y - crop.y;
        if let Some(background) = &bg {
            chains.push(format!(
                "{background}{fg}overlay={pad_x}:{pad_y}:format=auto{label}"
            ));
        } else {
            chains.push(format!(
                "{fg}pad={}:{}:{pad_x}:{pad_y}:color=black{label}",
                crop.w, crop.h
            ));
        }
        label
    } else {
        fg
    };

    let Some((source, dest)) = pip else {
        return (chains, base);
    };

    let pip_source = streams[next].clone();
    let pip_label = format!("[{prefix}pi]");
    chains.push(format!(
        "{pip_source}crop={}:{}:{}:{},scale={}:{}:flags=lanczos,setsar=1{pip_label}",
        source.w, source.h, source.x, source.y, dest.w, dest.h
    ));

    let canvas = format!("[{prefix}canvas]");
    chains.push(format!(
        "{base}{pip_label}overlay={}:{}:format=auto{canvas}",
        dest.x, dest.y
    ));
    (chains, canvas)
}

/// Composed video graph for one area: canvas, scale to the output size, burned captions.
fn build_mp4_graph(r: &ExportRequest, seek: f64) -> (String, String) {
    let (mut chains, canvas) = compose_canvas(
        "[0:v]",
        r.crop,
        r.display_size,
        r.overlay,
        r.background,
        "v",
    );

    let crop_size = SizeI::new(r.crop.w, r.crop.h);
    let mut current = canvas;
    if r.output_size != crop_size {
        let label = "[vscale]";
        chains.push(format!(
            "{current}scale={}:{}:flags=lanczos{label}",
            r.output_size.w, r.output_size.h
        ));
        current = label.to_string();
    }

    let burn = if r.subtitle_mode == SubtitleMode::Burn {
        r.subtitle_file.as_ref().filter(|p| !p.trim().is_empty())
    } else {
        None
    };
    match burn {
        Some(path) => {
            let shift = if seek.abs() > 1e-6 {
                format!(":setpts=PTS+{}/TB", num(seek))
            } else {
                String::new()
            };
            chains.push(format!(
                "{current}subtitles={}{shift},setsar=1[vout]",
                escape_filter_path(path)
            ));
        }
        None => chains.push(format!("{current}setsar=1[vout]")),
    }

    (chains.join(";"), "[vout]".into())
}

/// Composed GIF graph: canvas, burned captions at full size, downscale, palette.
fn build_gif_graph(r: &ExportRequest) -> (String, String) {
    let (mut chains, canvas) = compose_canvas(
        "[0:v]",
        r.crop,
        r.display_size,
        r.overlay,
        r.background,
        "g",
    );
    let mut current = canvas;

    let burn = if r.subtitle_mode == SubtitleMode::Burn {
        r.subtitle_file.as_ref().filter(|p| !p.trim().is_empty())
    } else {
        None
    };
    if let Some(path) = burn {
        let label = "[gsubs]";
        chains.push(format!(
            "{current}subtitles={}{label}",
            escape_filter_path(path)
        ));
        current = label.to_string();
    }

    let max_width = if r.gif_max_width > 0 {
        r.gif_max_width
    } else {
        GIF_MAX_WIDTH
    };
    if max_width < r.crop.w {
        let label = "[gscale]";
        chains.push(format!(
            "{current}scale={}:-2:flags=lanczos{label}",
            even_down(max_width as f64)
        ));
        current = label.to_string();
    }

    let fps = if r.gif_fps > 0 { r.gif_fps } else { GIF_FPS };
    chains.push(format!("{current}fps={fps},setsar=1,split[ga][gb]"));
    chains.push("[ga]palettegen=stats_mode=diff[gp]".into());
    chains.push("[gb][gp]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle[gif]".into());
    (chains.join(";"), "[gif]".into())
}

///
/// The order of `-map` decides the order of the tracks in the output, and players (and every
/// social network) take the first one as the default. Reordering is therefore the whole feature.
pub fn ordered_audio(r: &ExportRequest) -> Vec<&AudioStream> {
    let mut ordered: Vec<&AudioStream> = r.audio_streams.iter().collect();
    if let Some(primary) = r.primary_audio
        && let Some(position) = ordered.iter().position(|s| s.index == primary)
    {
        let stream = ordered.remove(position);
        ordered.insert(0, stream);
    }
    ordered
}

/// Builds the argv for one export.
pub fn build_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    if r.segments.len() > 1 {
        return match r.format {
            OutputFormat::Gif => build_concat_gif_args(r, destination),
            OutputFormat::Mp4 => build_concat_mp4_args(r, destination),
        };
    }
    match r.format {
        OutputFormat::Gif => build_gif_args(r, destination),
        OutputFormat::Mp4 => build_mp4_args(r, destination),
    }
}

/// Video chain for one segment: trim, crop/compose, fit to the output size, optional captions.
///
/// `offset` is the second the input starts at. With several segments the input is the whole file,
/// so the trim is absolute; a single segment is seeked with `-ss` first and the trim is relative.
/// Measured on a 5 GB 4K file: `trim` on absolute timestamps makes ffmpeg decode from frame 0 and
/// drop everything before the cut, which turned a 5 s clip into an 8 minute render.
fn segment_chains(
    r: &ExportRequest,
    seg: &Segment,
    index: usize,
    burn: bool,
    offset: f64,
) -> Vec<String> {
    let trim = format!(
        "[v{index}s]trim=start={}:end={},setpts=PTS-STARTPTS",
        num(seg.start_seconds - offset),
        num(seg.end_seconds - offset)
    );

    let full = is_full_frame(seg.crop, r.display_size);
    let crop_size = if full {
        SizeI::new(
            even_down(r.display_size.w as f64),
            even_down(r.display_size.h as f64),
        )
    } else {
        SizeI::new(seg.crop.w, seg.crop.h)
    };

    // Plain crop path: one chain, exactly as before the composition existed.
    if !needs_composition(r, seg.crop) {
        let mut chain = trim;
        if !full {
            chain.push_str(&format!(
                ",crop={}:{}:{}:{}",
                seg.crop.w, seg.crop.h, seg.crop.x, seg.crop.y
            ));
        }
        if crop_size != r.output_size {
            chain.push_str(&format!(
                ",scale={w}:{h}:force_original_aspect_ratio=decrease,\
                 pad={w}:{h}:(ow-iw)/2:(oh-ih)/2",
                w = r.output_size.w,
                h = r.output_size.h
            ));
        }
        chain.push_str(",setsar=1");
        if burn && let Some(path) = seg.subtitle_file.as_ref().filter(|p| !p.trim().is_empty()) {
            chain.push_str(&format!(",subtitles={}", escape_filter_path(path)));
        }
        chain.push_str(&format!("[v{index}]"));
        return vec![chain];
    }

    // Composed path: the canvas is built first, then fitted and captioned.
    let mut chains = Vec::new();
    let trimmed = format!("[vg{index}]");
    chains.push(format!("{trim}{trimmed}"));
    let (mut parts, mut current) = compose_canvas(
        &trimmed,
        seg.crop,
        r.display_size,
        r.overlay,
        r.background,
        &format!("c{index}"),
    );
    chains.append(&mut parts);

    if crop_size != r.output_size {
        let label = format!("[vf{index}]");
        chains.push(format!(
            "{current}scale={w}:{h}:force_original_aspect_ratio=decrease,\
             pad={w}:{h}:(ow-iw)/2:(oh-ih)/2{label}",
            w = r.output_size.w,
            h = r.output_size.h
        ));
        current = label;
    }

    if burn && let Some(path) = seg.subtitle_file.as_ref().filter(|p| !p.trim().is_empty()) {
        chains.push(format!(
            "{current}subtitles={},setsar=1[v{index}]",
            escape_filter_path(path)
        ));
    } else {
        chains.push(format!("{current}setsar=1[v{index}]"));
    }
    chains
}

/// Filter graph that concatenates every segment, plus the `-map` targets it produces.
///
/// One input is reused by several chains, so each stream is `split`/`asplit` first: ffmpeg
/// refuses to consume the same stream twice.
fn concat_graph(r: &ExportRequest, format: OutputFormat) -> (String, Vec<String>) {
    let n = r.segments.len();
    let mut chains: Vec<String> = Vec::new();

    // Every segment is cut with `-ss`, so the trim works in input-relative time.
    let offset = r
        .segments
        .iter()
        .map(|s| s.start_seconds)
        .fold(f64::INFINITY, f64::min);
    let offset = if offset.is_finite() { offset } else { 0.0 };

    let video_outs: String = (0..n).map(|i| format!("[v{i}s]")).collect();
    chains.push(format!("[0:v]split={n}{video_outs}"));

    let burn = r.subtitle_mode == SubtitleMode::Burn;
    for (index, segment) in r.segments.iter().enumerate() {
        chains.extend(segment_chains(r, segment, index, burn, offset));
    }

    let video_ins: String = (0..n).map(|i| format!("[v{i}]")).collect();
    chains.push(format!("{video_ins}concat=n={n}:v=1:a=0[vcat]"));

    let mut maps: Vec<String> = Vec::new();

    match format {
        OutputFormat::Mp4 => maps.push("[vcat]".into()),
        OutputFormat::Gif => {
            let cap = if r.gif_max_width > 0 {
                r.gif_max_width
            } else {
                GIF_MAX_WIDTH
            };
            // Never upscale, and keep the width even for the palette.
            let width = even_down(cap.min(r.output_size.w.max(2)) as f64).max(2);
            let fps = if r.gif_fps > 0 { r.gif_fps } else { GIF_FPS };
            chains.push(format!(
                "[vcat]scale={width}:-2:flags=lanczos,fps={fps},setsar=1,split[a][b]"
            ));
            chains.push("[a]palettegen=stats_mode=diff[p]".into());
            chains.push(
                "[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle[gif]".into(),
            );
            maps.push("[gif]".into());
        }
    }

    if format == OutputFormat::Mp4 {
        for stream in ordered_audio(r) {
            let track = stream.index;
            let split_outs: String = (0..n).map(|i| format!("[a{track}s{i}]")).collect();
            chains.push(format!("[0:a:{track}]asplit={n}{split_outs}"));

            for (index, segment) in r.segments.iter().enumerate() {
                chains.push(format!(
                    "[a{track}s{index}]atrim=start={}:end={},asetpts=PTS-STARTPTS[a{track}i{index}]",
                    num(segment.start_seconds - offset),
                    num(segment.end_seconds - offset)
                ));
            }

            let ins: String = (0..n).map(|i| format!("[a{track}i{i}]")).collect();
            chains.push(format!(
                "{ins}concat=n={n}:v=0:a=1,{}[a{track}out]",
                audio_level_filter(r.audio_gain_db)
            ));
            maps.push(format!("[a{track}out]"));
        }
    }

    (chains.join(";"), maps)
}

fn build_concat_mp4_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-nostdin".into()];
    // Seek to the first cut instead of decoding the file from the start. Every trim is then
    // relative to this offset (see `concat_graph`).
    let offset = r
        .segments
        .iter()
        .map(|s| s.start_seconds)
        .fold(f64::INFINITY, f64::min);
    if offset.is_finite() && offset > 0.0 {
        args.push("-ss".into());
        args.push(num(offset));
    }
    args.push("-i".into());
    args.push(r.source.clone());

    let (graph, maps) = concat_graph(r, OutputFormat::Mp4);
    args.push("-filter_complex".into());
    args.push(graph);
    for map in maps {
        args.push("-map".into());
        args.push(map);
    }

    push_video_codec(&mut args, r.force_x264);

    let ordered = ordered_audio(r);
    for (out_index, stream) in ordered.iter().enumerate() {
        args.push(format!("-c:a:{out_index}"));
        args.push("aac".into());
        args.push(format!("-b:a:{out_index}"));
        args.push(audio_bitrate(stream.channels).into());
        args.push(format!("-profile:a:{out_index}"));
        args.push("aac_low".into());
    }
    push_audio_tags(&mut args, &ordered);

    args.extend(
        ["-movflags", "+faststart", "-progress", "pipe:1", "-nostats"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(destination.to_string());
    args
}

fn build_concat_gif_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-nostdin".into()];
    args.push("-i".into());
    args.push(r.source.clone());

    let (graph, maps) = concat_graph(r, OutputFormat::Gif);
    args.push("-filter_complex".into());
    args.push(graph);
    for map in maps {
        args.push("-map".into());
        args.push(map);
    }

    args.extend(
        ["-an", "-loop", "0", "-progress", "pipe:1", "-nostats"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(destination.to_string());
    args
}

fn push_video_codec(args: &mut Vec<String>, force_x264: bool) {
    let options: [&str; 6] = if force_x264 {
        ["-c:v", "libx264", "-preset", "medium", "-crf", "20"]
    } else {
        ["-c:v", "h264_nvenc", "-preset", "p5", "-rc", "vbr"]
    };
    args.extend(options.iter().map(|s| s.to_string()));
    if !force_x264 {
        args.extend(["-cq", "21", "-b:v", "0"].iter().map(|s| s.to_string()));
    }
    args.extend(
        ["-profile:v", "high", "-pix_fmt", "yuv420p"]
            .iter()
            .map(|s| s.to_string()),
    );
}

/// Language/title tags plus the default disposition: the first track is what players pick.
fn push_audio_tags(args: &mut Vec<String>, ordered: &[&AudioStream]) {
    for (out_index, stream) in ordered.iter().enumerate() {
        if let Some(language) = &stream.language {
            args.push(format!("-metadata:s:a:{out_index}"));
            args.push(format!("language={language}"));
        }
        if let Some(title) = &stream.title {
            args.push(format!("-metadata:s:a:{out_index}"));
            args.push(format!("title={title}"));
        }
        args.push(format!("-disposition:a:{out_index}"));
        args.push(if out_index == 0 { "default" } else { "0" }.into());
    }
}

fn build_gif_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-nostdin".into()];

    args.push("-ss".into());
    args.push(num(r.start_seconds));
    args.push("-to".into());
    args.push(num(r.end_seconds));
    args.push("-i".into());
    args.push(r.source.clone());

    if needs_composition(r, r.crop) {
        let (graph, label) = build_gif_graph(r);
        args.push("-filter_complex".into());
        args.push(graph);
        args.push("-map".into());
        args.push(label);
    } else {
        args.push("-vf".into());
        args.push(build_gif_filters(r));
    }

    args.extend(
        ["-an", "-loop", "0", "-progress", "pipe:1", "-nostats"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(destination.to_string());
    args
}

fn build_mp4_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    let mut args: Vec<String> = vec!["-y".into(), "-hide_banner".into(), "-nostdin".into()];

    // One area is seeked before the input, so ffmpeg starts decoding at the cut instead of at the
    // start of the file. `-to` before `-i` is still an absolute timestamp on this build (measured:
    // `-ss 2 -to 4` gave 2 s), so the length is expressed with `-t` instead.
    let seek = r.start_seconds.max(0.0);
    args.push("-ss".into());
    args.push(num(seek));
    args.push("-t".into());
    args.push(num((r.end_seconds - seek).max(0.0)));
    args.push("-i".into());
    args.push(r.source.clone());

    // A soft subtitle track is a second input; burned subtitles go through the filter chain.
    let embed_subs = r.subtitle_mode == SubtitleMode::Embed
        && r.subtitle_file
            .as_ref()
            .is_some_and(|p| !p.trim().is_empty());
    if embed_subs {
        args.push("-i".into());
        args.push(r.subtitle_file.clone().unwrap_or_default());
    }

    let ordered = ordered_audio(r);

    // Video: exactly one track. Audio: every track, never dropped, primary first.
    let composed = needs_composition(r, r.crop);
    if composed {
        let (graph, label) = build_mp4_graph(r, seek);
        args.push("-filter_complex".into());
        args.push(graph);
        args.push("-map".into());
        args.push(label);
    } else {
        args.push("-map".into());
        args.push("0:v:0".into());
    }
    for stream in &ordered {
        args.push("-map".into());
        args.push(format!("0:a:{}", stream.index));
    }
    if embed_subs {
        args.push("-map".into());
        args.push("1:0".into());
    }

    if !composed && let Some(filters) = build_filters_for(r, seek) {
        args.push("-vf".into());
        args.push(filters);
    }

    push_video_codec(&mut args, r.force_x264);

    if r.has_audio() {
        // Applied to every mapped track. Constant gain, so the level never moves mid-clip.
        args.push("-af".into());
        args.push(audio_level_filter(r.audio_gain_db));
        // AAC-LC is the only audio codec every player accepts inside MP4. Always re-encoded:
        // a stream copy would skip the loudness gain.
        for (out_index, stream) in ordered.iter().enumerate() {
            args.push(format!("-c:a:{out_index}"));
            args.push("aac".into());
            args.push(format!("-b:a:{out_index}"));
            args.push(audio_bitrate(stream.channels).into());
            args.push(format!("-profile:a:{out_index}"));
            args.push("aac_low".into());
        }
    }

    push_audio_tags(&mut args, &ordered);

    // A soft track must be mov_text inside MP4; other text codecs are not portable there.
    if embed_subs {
        args.extend(["-c:s", "mov_text"].iter().map(|s| s.to_string()));
        let language = r.subtitle_language.trim();
        if !language.is_empty() {
            args.push("-metadata:s:s:0".into());
            args.push(format!("language={language}"));
        }
    }

    args.extend(
        ["-movflags", "+faststart", "-progress", "pipe:1", "-nostats"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(destination.to_string());
    args
}

/// Absolute output path for a source: same folder, `<stem>_clip.<ext>`, never overwriting.
pub fn next_free_destination(source: &Path) -> Result<PathBuf, String> {
    next_free_destination_for(source, OutputFormat::Mp4.extension())
}

/// Same as [`next_free_destination`] with an explicit extension (mp4, gif).
pub fn next_free_destination_for(source: &Path, extension: &str) -> Result<PathBuf, String> {
    let source = std::path::absolute(source).map_err(|e| e.to_string())?;
    let dir = source
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());

    for index in 1..10_000u32 {
        let name = clip_name(&stem, index);
        // clip_name always ends in ".mp4"; swap the extension for other formats.
        let candidate = dir.join(name.trim_end_matches(".mp4").to_string() + "." + extension);
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(format!(
        "could not find a free output name next to {}",
        source.display()
    ))
}

/// Temporary file used while encoding; renamed to the destination only on success.
pub fn part_path(destination: &Path) -> PathBuf {
    let extension = destination
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mp4".into());
    destination.with_extension(format!("part.{extension}"))
}

/// Renders argv as a single command line for logs and bug reports.
pub fn to_command_line(exe: &str, args: &[String]) -> String {
    let mut out = String::from(exe);
    for arg in args {
        out.push(' ');
        if arg.contains(' ') || arg.contains('"') {
            out.push('"');
            out.push_str(&arg.replace('"', "\\\""));
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(index: u32, codec: &str, channels: u32) -> AudioStream {
        AudioStream {
            index,
            codec: codec.into(),
            channels,
            language: None,
            title: None,
        }
    }

    fn request() -> ExportRequest {
        ExportRequest {
            source: r"C:\videos\source.mp4".into(),
            start_seconds: 2.0,
            end_seconds: 6.0,
            crop: RectI::new(0, 0, 1920, 1080),
            display_size: SizeI::new(1920, 1080),
            output_size: SizeI::new(1920, 1080),
            rotation: 0,
            audio_streams: vec![audio(0, "aac", 2)],
            force_x264: false,
            format: OutputFormat::Mp4,
            gif_fps: GIF_FPS,
            gif_max_width: GIF_MAX_WIDTH,
            subtitle_mode: SubtitleMode::None,
            subtitle_file: None,
            subtitle_language: String::new(),
            primary_audio: None,
            segments: Vec::new(),
            background: BackgroundMode::Black,
            overlay: None,
            audio_gain_db: 0.0,
        }
    }

    #[test]
    fn default_args_use_nvenc_and_progress() {
        let args = build_args(&request(), r"C:\videos\source_clip.mp4");
        let line = args.join(" ");

        assert!(line.contains("h264_nvenc"));
        assert!(line.contains("-cq 21"));
        assert!(line.contains("-profile:v high"));
        assert!(line.contains("-progress pipe:1"));
        assert!(line.contains("+faststart"));
        assert_eq!(args.last().unwrap(), r"C:\videos\source_clip.mp4");
        assert_eq!(args.first().unwrap(), "-y");
    }

    #[test]
    fn redundant_filters_are_omitted() {
        assert!(build_filters(&request()).is_none());
        assert!(!build_args(&request(), "out.mp4").contains(&"-vf".to_string()));
    }

    #[test]
    fn crop_only_skips_scale() {
        let mut r = request();
        r.crop = RectI::new(200, 100, 1520, 880);
        r.output_size = SizeI::new(1520, 880);

        let filters = build_filters(&r).expect("filters");
        assert!(filters.contains("crop=1520:880:200:100"));
        assert!(!filters.contains("scale="));
        assert!(filters.ends_with("setsar=1"));
    }

    fn graph_of(args: &[String]) -> &str {
        let at = args
            .iter()
            .position(|a| a == "-filter_complex")
            .expect("graph");
        &args[at + 1]
    }

    #[test]
    fn an_out_of_frame_crop_builds_a_black_canvas() {
        let mut r = request();
        r.crop = RectI::new(-100, -40, 1080, 1600);
        r.output_size = SizeI::new(1080, 1600);

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        assert!(graph.contains("crop=980:1080:0:0"), "{graph}");
        assert!(
            graph.contains("pad=1080:1600:100:40:color=black"),
            "{graph}"
        );
        assert!(graph.contains("setsar=1[vout]"), "{graph}");
        assert!(args.join(" ").contains("-map [vout]"));
    }

    #[test]
    fn an_out_of_frame_crop_with_blur_covers_darkens_and_overlays() {
        let mut r = request();
        r.crop = RectI::new(-100, -40, 1080, 1600);
        r.output_size = SizeI::new(1080, 1600);
        r.background = BackgroundMode::Blur;

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        assert!(
            graph.contains(
                "scale=1080:1600:force_original_aspect_ratio=increase:force_divisible_by=2"
            ),
            "{graph}"
        );
        assert!(graph.contains("boxblur=luma_radius="), "{graph}");
        assert!(graph.contains("eq=brightness=-0.18"), "{graph}");
        assert!(graph.contains("overlay=100:40"), "{graph}");
        assert!(!graph.contains("pad="), "{graph}");
    }

    #[test]
    fn the_overlay_is_cropped_scaled_and_placed() {
        let mut r = request();
        r.overlay = Some(OverlaySpec {
            source: RectI::new(200, 100, 400, 300),
            dest: RectI::new(50, 60, 200, 150),
        });

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        assert!(graph.contains("crop=400:300:200:100"), "{graph}");
        assert!(graph.contains("scale=200:150"), "{graph}");
        assert!(graph.contains("overlay=50:60:format=auto"), "{graph}");
        assert!(!graph.contains("pad="), "{graph}");
        assert!(args.join(" ").contains("-map [vout]"));
    }

    #[test]
    fn the_overlay_source_is_clamped_to_the_picture() {
        let mut r = request();
        r.overlay = Some(OverlaySpec {
            source: RectI::new(-50, -50, 400, 300),
            dest: RectI::new(0, 0, 300, 200),
        });

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        assert!(graph.contains("crop=350:250:0:0"), "{graph}");
    }

    #[test]
    fn a_fully_outside_overlay_source_is_ignored() {
        let mut r = request();
        r.overlay = Some(OverlaySpec {
            source: RectI::new(4000, 4000, 100, 100),
            dest: RectI::new(0, 0, 300, 200),
        });

        let args = build_args(&r, "out.mp4");
        assert!(!args.join(" ").contains("-filter_complex"));
    }

    #[test]
    fn a_composed_export_burns_captions_after_the_scale() {
        let mut r = request();
        r.crop = RectI::new(-100, 0, 1080, 1920);
        r.display_size = SizeI::new(1920, 1080);
        r.output_size = SizeI::new(720, 1280);
        r.subtitle_mode = SubtitleMode::Burn;
        r.subtitle_file = Some(r"C:\videos\clip.ass".into());

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        let scale_at = graph.find("scale=720:1280").expect("scale");
        let subs_at = graph.find("subtitles=").expect("subtitles");
        assert!(scale_at < subs_at, "{graph}");
        assert!(graph.contains("setpts=PTS"), "{graph}");
    }

    #[test]
    fn a_composed_gif_ends_in_a_palette() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.crop = RectI::new(-100, -40, 480, 800);
        r.display_size = SizeI::new(1920, 1080);
        r.output_size = SizeI::new(480, 800);

        let args = build_args(&r, "out.gif");
        let line = args.join(" ");
        let graph = graph_of(&args);
        assert!(line.contains("-map [gif]"), "{line}");
        assert!(!line.contains("-vf"), "{line}");
        assert!(graph.contains("pad=480:800:100:40"), "{graph}");
        assert!(graph.contains("palettegen"), "{graph}");
        assert!(graph.contains("paletteuse"), "{graph}");
    }

    #[test]
    fn concat_composes_segments_that_leave_the_picture() {
        let mut r = two_segments();
        r.segments[0].crop = RectI::new(100, -100, 608, 1300);

        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);
        assert!(graph.contains("[vg0]"), "{graph}");
        assert!(graph.contains("pad=608:1300"), "{graph}");
        // The second segment keeps the plain crop path.
        assert!(graph.contains("crop=608:1080:900:0"), "{graph}");
        assert!(graph.contains("concat=n=2:v=1:a=0[vcat]"), "{graph}");
    }

    #[test]
    fn full_frame_with_new_output_scales_only() {
        let mut r = request();
        r.output_size = SizeI::new(1280, 720);

        let filters = build_filters(&r).expect("filters");
        assert!(!filters.contains("crop="));
        assert!(filters.contains("scale=1280:720:flags=lanczos"));
    }

    #[test]
    fn crop_runs_before_scale() {
        let mut r = request();
        r.crop = RectI::new(200, 100, 1520, 880);
        r.output_size = SizeI::new(1280, 720);

        let filters = build_filters(&r).expect("filters");
        let crop_at = filters.find("crop=").unwrap();
        let scale_at = filters.find("scale=").unwrap();
        assert!(crop_at < scale_at, "{filters}");
    }

    #[test]
    fn seek_options_lead_the_input() {
        let args = build_args(&request(), "out.mp4");
        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let t = args.iter().position(|a| a == "-t").unwrap();
        let i = args.iter().position(|a| a == "-i").unwrap();

        assert!(ss < t && t < i);
        assert_eq!(args[ss + 1], "2");
        // `-t` is the length of the selection: 6 - 2 = 4.
        assert_eq!(args[t + 1], "4");
        assert!(
            !args.contains(&"-to".to_string()),
            "`-to` before -i is absolute: {args:?}"
        );
    }

    #[test]
    fn every_audio_track_is_mapped() {
        let mut r = request();
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "ac3", 6), audio(2, "opus", 1)];
        let args = build_args(&r, "out.mp4");
        let line = args.join(" ");

        assert!(line.contains("-map 0:v:0"));
        assert!(line.contains("-map 0:a:0"));
        assert!(line.contains("-map 0:a:1"));
        assert!(line.contains("-map 0:a:2"));
        assert!(!line.contains("-map 0:a?"));
    }

    #[test]
    fn audio_is_reencoded_per_track_with_channel_aware_bitrates() {
        let mut r = request();
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "ac3", 6), audio(2, "opus", 1)];
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(line.contains("-c:a:0 aac -b:a:0 192k -profile:a:0 aac_low"));
        assert!(line.contains("-c:a:1 aac -b:a:1 384k"));
        assert!(line.contains("-c:a:2 aac -b:a:2 96k"));
        // Mixed codecs must never be stream-copied.
        assert!(!line.contains("-c:a copy"));
    }

    #[test]
    fn aac_audio_is_reencoded_so_the_gain_applies() {
        let mut r = request();
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "aac", 2)];
        r.audio_gain_db = 7.8;
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(!line.contains("-c:a copy"));
        assert!(line.contains("-c:a:0 aac -b:a:0 192k"));
        assert!(line.contains("-c:a:1 aac -b:a:1 192k"));
        assert!(line.contains("-af volume=7.8dB,alimiter=limit=0.7:level=false"));
    }

    #[test]
    fn single_clip_audio_gets_one_constant_gain_filter() {
        let mut r = request();
        r.audio_gain_db = -3.2;
        let args = build_args(&r, "out.mp4");
        let af = args.iter().position(|a| a == "-af").expect("-af");
        assert_eq!(args[af + 1], "volume=-3.2dB,alimiter=limit=0.7:level=false");
        // No dynamic loudness filter: the level must not move inside the clip.
        assert!(!args.join(" ").contains("loudnorm"));
        assert!(!args.join(" ").contains("dynaudnorm"));
    }

    #[test]
    fn concatenated_audio_gets_the_gain_after_the_concat() {
        let mut r = two_segments();
        r.audio_gain_db = 7.8;
        let args = build_args(&r, "out.mp4");
        let graph = graph_of(&args);

        // Every track's concatenated audio carries the gain, and the concat comes first.
        let expected = format!("concat=n=2:v=0:a=1,{}[a0out]", audio_level_filter(7.8));
        assert!(graph.contains(&expected), "{graph}");
        assert!(!graph.contains("asplit=2[a0s0][a0s1],volume"), "{graph}");
    }

    #[test]
    fn gif_never_carries_the_audio_filter() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.audio_gain_db = 7.8;
        let line = build_args(&r, "out.gif").join(" ");
        assert!(!line.contains("volume="));
        assert!(!line.contains("alimiter"));
    }

    #[test]
    fn silent_source_has_no_audio_filter_either() {
        let mut r = request();
        r.audio_streams.clear();
        r.audio_gain_db = 7.8;
        let line = build_args(&r, "out.mp4").join(" ");
        assert!(!line.contains("-af"));
        assert!(!line.contains("volume="));
    }

    #[test]
    fn loudness_parsing_reads_the_input_integrated_value() {
        let report = "{\n\"input_i\" : \"-21.80\",\n\"input_tp\" : \"-4.42\",\n}";
        assert_eq!(parse_loudnorm_input_i(report), Some(-21.8));
        let silent = "{\"input_i\" : \"-inf\", \"input_tp\" : \"-inf\"}";
        assert_eq!(parse_loudnorm_input_i(silent), None);
        assert_eq!(parse_loudnorm_input_i("no json"), None);
    }

    #[test]
    fn gain_targets_minus_fourteen_and_handles_silence() {
        assert!((gain_for_loudness(Some(-21.8)) - 7.8).abs() < 1e-9);
        assert_eq!(gain_for_loudness(Some(-9.0)), -5.0);
        assert_eq!(gain_for_loudness(None), 0.0);
        assert_eq!(gain_for_loudness(Some(-91.0)), 0.0);
        // A bogus reading can never produce a monstrous gain.
        assert_eq!(gain_for_loudness(Some(-60.0)), MAX_GAIN_DB);
        assert_eq!(gain_for_loudness(Some(0.0)), TARGET_LUFS);
    }

    #[test]
    fn loudness_probe_reads_only_the_selection_on_the_primary_track() {
        let mut r = request();
        r.primary_audio = Some(1);
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "aac", 2)];
        let args = loudness_args(&r);
        let line = args.join(" ");

        assert!(line.contains("-ss 2 -t 4"), "{line}");
        assert!(line.contains("-map 0:a:1"), "{line}");
        assert!(line.contains("loudnorm=I=-14:TP=-2:LRA=11:print_format=json"));
        assert!(line.contains("-f null -"), "{line}");
        assert!(!line.contains("-vf"), "{line}");
    }

    #[test]
    fn loudness_probe_for_segments_uses_the_joined_audio() {
        let r = two_segments();
        let args = loudness_args(&r);
        let graph = args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1].clone();
        assert!(graph.contains("asplit=2[m0s][m1s]"), "{graph}");
        assert!(graph.contains("concat=n=2:v=0:a=1,loudnorm="), "{graph}");
        assert_eq!(
            args[args.iter().position(|a| a == "-map").unwrap() + 1],
            "[loud]"
        );
    }

    #[test]
    fn language_and_title_tags_are_carried_over() {
        let mut r = request();
        r.audio_streams = vec![
            AudioStream {
                index: 0,
                codec: "aac".into(),
                channels: 2,
                language: Some("eng".into()),
                title: Some("Commentary".into()),
            },
            AudioStream {
                index: 1,
                codec: "aac".into(),
                channels: 2,
                language: Some("por".into()),
                title: None,
            },
        ];
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(line.contains("-metadata:s:a:0 language=eng"));
        assert!(line.contains("-metadata:s:a:0 title=Commentary"));
        assert!(line.contains("-metadata:s:a:1 language=por"));
    }

    #[test]
    fn silent_source_has_no_audio_args() {
        let mut r = request();
        r.audio_streams.clear();
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(!line.contains("-c:a"));
        assert!(!line.contains("-map 0:a"));
        assert!(line.contains("-map 0:v:0"));
    }

    #[test]
    fn forced_x264_drops_nvenc() {
        let mut r = request();
        r.force_x264 = true;
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(line.contains("libx264"));
        assert!(line.contains("-crf 20"));
        assert!(!line.contains("nvenc"));
    }

    #[test]
    fn gif_args_have_palette_no_audio_and_loop() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        let args = build_args(&r, "out.gif");
        let line = args.join(" ");

        assert!(line.contains("palettegen"));
        assert!(line.contains("paletteuse"));
        assert!(line.contains("fps=15"));
        assert!(line.contains("scale=480:-2"));
        assert!(line.contains("-an"));
        assert!(line.contains("-loop 0"));
        assert!(!line.contains("nvenc"));
        assert!(!line.contains("-map"));
        assert_eq!(args.last().unwrap(), "out.gif");
    }

    #[test]
    fn gif_crops_before_scaling_and_never_upscales() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.crop = RectI::new(100, 50, 300, 200);
        let filters = build_gif_filters(&r);

        assert!(filters.starts_with("crop=300:200:100:50"));
        // 300px crop is already below the cap; `bayer_scale` in paletteuse must not confuse this.
        assert!(
            !filters.contains("scale=480"),
            "should not downscale a small crop"
        );
        assert!(filters.contains("split[a][b]"));

        r.crop = RectI::new(0, 0, 1920, 1080);
        r.display_size = SizeI::new(1920, 1080);
        assert!(build_gif_filters(&r).contains("scale=480:-2"));
    }

    #[test]
    fn escape_filter_path_makes_a_windows_path_safe() {
        assert_eq!(
            escape_filter_path(r"C:\videos\a.ass"),
            r"'C\:/videos/a.ass'"
        );
        assert_eq!(escape_filter_path("/tmp/a.ass"), "'/tmp/a.ass'");
        assert_eq!(
            escape_filter_path(r"D:\meu vídeo\b.ass"),
            r"'D\:/meu vídeo/b.ass'"
        );
    }

    #[test]
    fn burn_appends_the_subtitles_filter_after_the_geometry() {
        let mut r = request();
        r.crop = RectI::new(0, 0, 1080, 1920);
        r.display_size = SizeI::new(1080, 1920);
        r.output_size = SizeI::new(1080, 1920);
        r.subtitle_mode = SubtitleMode::Burn;
        r.subtitle_file = Some(r"C:\videos\clip.ass".into());

        let filters = build_filters(&r).expect("filters");
        assert!(
            filters.contains(r"subtitles='C\:/videos/clip.ass'"),
            "{filters}"
        );
        assert!(filters.ends_with("setsar=1"));
        assert!(!build_args(&r, "out.mp4").join(" ").contains("-c:s"));
    }

    #[test]
    fn embed_adds_a_soft_track_with_language() {
        let mut r = request();
        r.subtitle_mode = SubtitleMode::Embed;
        r.subtitle_file = Some(r"C:\videos\clip.srt".into());
        r.subtitle_language = "por".into();

        let args = build_args(&r, "out.mp4");
        let line = args.join(" ");

        assert!(line.contains(r"-i C:\videos\clip.srt"));
        assert!(line.contains("-map 1:0"));
        assert!(line.contains("-c:s mov_text"));
        assert!(line.contains("-metadata:s:s:0 language=por"));
        // The soft track must not go through the video filter chain.
        assert!(!line.contains("subtitles="));
    }

    #[test]
    fn no_subtitle_mode_leaves_the_command_untouched() {
        let mut r = request();
        r.subtitle_file = Some(r"C:\videos\clip.srt".into());
        let line = build_args(&r, "out.mp4").join(" ");

        assert!(!line.contains("-c:s"));
        assert!(!line.contains("subtitles="));
        assert!(!line.contains("-map 1:0"));
    }

    #[test]
    fn burn_without_a_file_is_ignored() {
        let mut r = request();
        r.subtitle_mode = SubtitleMode::Burn;
        r.subtitle_file = None;
        assert!(build_filters(&r).is_none());
    }

    #[test]
    fn gif_burns_subtitles_before_the_downscale() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.subtitle_mode = SubtitleMode::Burn;
        r.subtitle_file = Some(r"C:\videos\clip.ass".into());
        let filters = build_gif_filters(&r);

        let subs_at = filters.find("subtitles=").expect("subtitles filter");
        let scale_at = filters.find("scale=").expect("scale filter");
        assert!(
            subs_at < scale_at,
            "captions must be drawn at full size: {filters}"
        );
        assert!(
            filters.contains(r"subtitles='C\:/videos/clip.ass'"),
            "{filters}"
        );
        assert!(filters.contains("palettegen"));
    }

    #[test]
    fn gif_ignores_an_embedded_track() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.subtitle_mode = SubtitleMode::Embed;
        r.subtitle_file = Some("a.srt".into());
        assert!(!build_gif_filters(&r).contains("subtitles="));
    }

    #[test]
    fn gif_respects_a_custom_width_and_rate() {
        let mut r = request();
        r.format = OutputFormat::Gif;
        r.gif_max_width = 320;
        r.gif_fps = 10;
        let filters = build_gif_filters(&r);

        assert!(filters.contains("scale=320:-2"));
        assert!(filters.contains("fps=10"));
    }

    #[test]
    fn primary_audio_is_mapped_first_and_marked_default() {
        let mut r = request();
        // Non-AAC, so the per-track encode options are visible instead of `-c:a copy`.
        r.audio_streams = vec![audio(0, "ac3", 2), audio(1, "ac3", 2), audio(2, "ac3", 6)];
        r.primary_audio = Some(2);

        let args = build_args(&r, "out.mp4");
        let line = args.join(" ");

        // The chosen track is mapped before the others, so it becomes track 0 of the output.
        let map_a2 = args.iter().position(|a| a == "0:a:2").unwrap();
        let map_a0 = args.iter().position(|a| a == "0:a:0").unwrap();
        assert!(map_a2 < map_a0, "primary must come first: {line}");

        // Encoding options follow the OUTPUT index, not the source one.
        assert!(line.contains("-c:a:0 aac -b:a:0 384k"), "{line}");
        assert!(line.contains("-c:a:1 aac -b:a:1 192k"), "{line}");
        assert!(line.contains("-c:a:2 aac -b:a:2 192k"), "{line}");

        assert!(line.contains("-disposition:a:0 default"), "{line}");
        assert!(line.contains("-disposition:a:1 0"), "{line}");
        assert!(line.contains("-disposition:a:2 0"), "{line}");
    }

    #[test]
    fn primary_audio_keeps_tags_on_the_reordered_track() {
        let mut r = request();
        r.audio_streams = vec![
            AudioStream {
                index: 0,
                codec: "aac".into(),
                channels: 2,
                language: Some("eng".into()),
                title: None,
            },
            AudioStream {
                index: 1,
                codec: "aac".into(),
                channels: 2,
                language: Some("por".into()),
                title: Some("Narração".into()),
            },
        ];
        r.primary_audio = Some(1);

        let line = build_args(&r, "out.mp4").join(" ");
        assert!(line.contains("-metadata:s:a:0 language=por"), "{line}");
        assert!(line.contains("-metadata:s:a:0 title=Narração"), "{line}");
        assert!(line.contains("-metadata:s:a:1 language=eng"), "{line}");
    }

    #[test]
    fn unknown_primary_audio_leaves_the_order_alone() {
        let mut r = request();
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "aac", 2)];
        r.primary_audio = Some(9);
        let args = build_args(&r, "out.mp4");
        let map_a0 = args.iter().position(|a| a == "0:a:0").unwrap();
        let map_a1 = args.iter().position(|a| a == "0:a:1").unwrap();
        assert!(map_a0 < map_a1);
    }

    fn two_segments() -> ExportRequest {
        let mut r = request();
        r.output_size = SizeI::new(1080, 1920);
        r.display_size = SizeI::new(1920, 1080);
        r.segments = vec![
            Segment::new(1.0, 2.5, RectI::new(100, 0, 608, 1080)),
            Segment::new(5.0, 6.0, RectI::new(900, 0, 608, 1080)),
        ];
        r
    }

    #[test]
    fn several_segments_use_one_concat_graph() {
        let r = two_segments();
        let args = build_args(&r, "out.mp4");
        let line = args.join(" ");

        assert!(line.contains("-filter_complex"), "{line}");
        assert!(!line.contains("-vf"), "concat uses the graph, not -vf");
        // The input is seeked to the first cut; the trims are relative to that offset.
        assert!(line.contains("-ss 1 -i"), "{line}");

        let graph = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];
        assert!(graph.contains("split=2"), "{graph}");
        assert!(graph.contains("trim=start=0:end=1.5"), "{graph}");
        assert!(graph.contains("trim=start=4:end=5"), "{graph}");
        assert!(graph.contains("atrim=start=0:end=1.5"), "{graph}");
        assert!(graph.contains("atrim=start=4:end=5"), "{graph}");
        assert!(graph.contains("crop=608:1080:100:0"), "{graph}");
        assert!(graph.contains("crop=608:1080:900:0"), "{graph}");
        assert!(graph.contains("concat=n=2:v=1:a=0[vcat]"), "{graph}");
        assert!(graph.contains("asplit=2"), "{graph}");
        assert!(
            graph.contains("concat=n=2:v=0:a=1,volume=0dB,alimiter=limit=0.7:level=false[a0out]"),
            "{graph}"
        );

        assert!(line.contains("-map [vcat]"), "{line}");
        assert!(line.contains("-map [a0out]"), "{line}");
    }

    #[test]
    fn concat_fits_every_segment_to_the_output_size_without_stretching() {
        let mut r = two_segments();
        r.segments[1].crop = RectI::new(900, 0, 640, 640); // square, unlike the first
        let args = build_args(&r, "out.mp4");
        let graph = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];

        assert!(
            graph.contains("scale=1080:1920:force_original_aspect_ratio=decrease"),
            "{graph}"
        );
        assert!(
            graph.contains("pad=1080:1920:(ow-iw)/2:(oh-ih)/2"),
            "{graph}"
        );
    }

    #[test]
    fn concat_burns_each_segment_subtitle() {
        let mut r = two_segments();
        r.subtitle_mode = SubtitleMode::Burn;
        r.segments[0].subtitle_file = Some(r"C:\videos\a.ass".into());
        r.segments[1].subtitle_file = Some(r"C:\videos\b.ass".into());

        let args = build_args(&r, "out.mp4");
        let graph = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];

        assert!(graph.contains(r"subtitles='C\:/videos/a.ass'"), "{graph}");
        assert!(graph.contains(r"subtitles='C\:/videos/b.ass'"), "{graph}");
    }

    #[test]
    fn concat_gif_ends_in_a_palette() {
        let mut r = two_segments();
        r.format = OutputFormat::Gif;
        let args = build_args(&r, "out.gif");
        let line = args.join(" ");
        let graph = &args[args.iter().position(|a| a == "-filter_complex").unwrap() + 1];

        assert!(graph.contains("palettegen"), "{graph}");
        assert!(graph.contains("paletteuse"), "{graph}");
        assert!(graph.contains("concat=n=2:v=1:a=0[vcat]"), "{graph}");
        assert!(line.contains("-map [gif]"), "{line}");
        assert!(line.contains("-an"), "{line}");
        assert!(!line.contains("asplit"), "gif has no audio: {line}");
    }

    #[test]
    fn a_single_segment_keeps_the_simple_path() {
        let mut r = request();
        r.segments = vec![Segment::new(2.0, 6.0, RectI::new(0, 0, 1920, 1080))];
        let line = build_args(&r, "out.mp4").join(" ");
        assert!(!line.contains("-filter_complex"), "{line}");
        // `-t` is the length, so 6 - 2 = 4.
        assert!(line.contains("-ss 2 -t 4"), "{line}");
    }

    #[test]
    fn part_file_keeps_the_output_extension() {
        assert_eq!(
            part_path(Path::new(r"C:\videos\source_clip.mp4")),
            PathBuf::from(r"C:\videos\source_clip.part.mp4")
        );
        assert_eq!(
            part_path(Path::new(r"C:\videos\source_clip.gif")),
            PathBuf::from(r"C:\videos\source_clip.part.gif")
        );
    }

    #[test]
    fn destinations_never_overwrite_and_use_the_right_extension() {
        let dir = std::env::temp_dir().join(format!("clipcrop-rs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("movie.mp4");
        std::fs::write(&source, b"x").unwrap();

        let first = next_free_destination(&source).unwrap();
        assert_eq!(first.file_name().unwrap(), "movie_clip.mp4");

        std::fs::write(&first, b"x").unwrap();
        let second = next_free_destination(&source).unwrap();
        assert_eq!(second.file_name().unwrap(), "movie_clip2.mp4");

        let gif = next_free_destination_for(&source, "gif").unwrap();
        assert_eq!(gif.file_name().unwrap(), "movie_clip.gif");

        std::fs::write(&gif, b"x").unwrap();
        let gif2 = next_free_destination_for(&source, "gif").unwrap();
        assert_eq!(gif2.file_name().unwrap(), "movie_clip2.gif");

        std::fs::remove_dir_all(&dir).ok();
    }
}
