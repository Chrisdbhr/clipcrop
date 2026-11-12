//! Builds the ffmpeg argv for one export. Pure: usable in tests and for logging without spawning.

use std::path::{Path, PathBuf};

use super::crop_math::{clip_name, even_down, is_full_frame, RectI, SizeI};
use super::ffprobe::AudioStream;

/// What the export produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    /// H.264 + AAC in MP4, every audio track kept.
    Mp4,
    /// Animated GIF, no audio.
    Gif,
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
    pub copy_audio: bool,
    pub force_x264: bool,
    pub format: OutputFormat,
    pub gif_fps: u32,
    pub gif_max_width: i32,
}

impl ExportRequest {
    /// Length of the selection in seconds.
    pub fn duration(&self) -> f64 {
        (self.end_seconds - self.start_seconds).max(0.0)
    }

    pub fn has_audio(&self) -> bool {
        !self.audio_streams.is_empty()
    }

    /// True when every track is already AAC, so a stream copy is safe.
    pub fn can_copy_audio(&self) -> bool {
        self.copy_audio
            && !self.audio_streams.is_empty()
            && self
                .audio_streams
                .iter()
                .all(|s| s.codec.eq_ignore_ascii_case("aac"))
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

/// Returns the video filter chain, or None when neither a crop nor a scale is needed.
pub fn build_filters(r: &ExportRequest) -> Option<String> {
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

    if parts.is_empty() {
        return None;
    }
    parts.push("setsar=1".into());
    Some(parts.join(","))
}

/// Filter graph for a GIF: crop, downscale, fixed frame rate, then a two-pass palette in one graph.
///
/// `palettegen`/`paletteuse` is what separates a clean GIF from a dithered mess; `stats_mode=diff`
/// spends the palette on the pixels that change, and `diff_mode=rectangle` only redraws those.
pub fn build_gif_filters(r: &ExportRequest) -> String {
    let mut parts: Vec<String> = Vec::new();

    if !is_full_frame(r.crop, r.display_size) {
        parts.push(format!(
            "crop={}:{}:{}:{}",
            r.crop.w, r.crop.h, r.crop.x, r.crop.y
        ));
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
        parts.push(format!("scale={}:-2:flags=lanczos", even_down(max_width as f64)));
    }

    let fps = if r.gif_fps > 0 { r.gif_fps } else { GIF_FPS };
    parts.push(format!("fps={fps}"));
    parts.push("setsar=1".into());

    let head = parts.join(",");
    format!(
        "{head},split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
    )
}

/// Builds the argv for one export.
pub fn build_args(r: &ExportRequest, destination: &str) -> Vec<String> {
    match r.format {
        OutputFormat::Gif => build_gif_args(r, destination),
        OutputFormat::Mp4 => build_mp4_args(r, destination),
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

    args.push("-vf".into());
    args.push(build_gif_filters(r));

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

    args.push("-ss".into());
    args.push(num(r.start_seconds));
    args.push("-to".into());
    args.push(num(r.end_seconds));
    args.push("-i".into());
    args.push(r.source.clone());

    // Video: exactly one track. Audio: every track, never dropped.
    args.push("-map".into());
    args.push("0:v:0".into());
    for stream in &r.audio_streams {
        args.push("-map".into());
        args.push(format!("0:a:{}", stream.index));
    }

    if let Some(filters) = build_filters(r) {
        args.push("-vf".into());
        args.push(filters);
    }

    if r.force_x264 {
        args.extend(
            [
                "-c:v", "libx264", "-preset", "medium", "-crf", "20", "-profile:v", "high",
                "-pix_fmt", "yuv420p",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
    } else {
        args.extend(
            [
                "-c:v", "h264_nvenc", "-preset", "p5", "-rc", "vbr", "-cq", "21", "-b:v", "0",
                "-profile:v", "high", "-pix_fmt", "yuv420p",
            ]
            .iter()
            .map(|s| s.to_string()),
        );
    }

    if r.can_copy_audio() {
        args.extend(["-c:a", "copy"].iter().map(|s| s.to_string()));
    } else {
        // AAC-LC is the only audio codec every player accepts inside MP4.
        for stream in &r.audio_streams {
            let index = stream.index;
            args.push(format!("-c:a:{index}"));
            args.push("aac".into());
            args.push(format!("-b:a:{index}"));
            args.push(audio_bitrate(stream.channels).into());
            args.push(format!("-profile:a:{index}"));
            args.push("aac_low".into());
        }
    }

    // Keep the language/title tags of each track.
    for stream in &r.audio_streams {
        if let Some(language) = &stream.language {
            args.push(format!("-metadata:s:a:{}", stream.index));
            args.push(format!("language={language}"));
        }
        if let Some(title) = &stream.title {
            args.push(format!("-metadata:s:a:{}", stream.index));
            args.push(format!("title={title}"));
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
            copy_audio: false,
            force_x264: false,
            format: OutputFormat::Mp4,
            gif_fps: GIF_FPS,
            gif_max_width: GIF_MAX_WIDTH,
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
        let to = args.iter().position(|a| a == "-to").unwrap();
        let i = args.iter().position(|a| a == "-i").unwrap();

        assert!(ss < to && to < i);
        assert_eq!(args[ss + 1], "2");
        assert_eq!(args[to + 1], "6");
    }

    #[test]
    fn every_audio_track_is_mapped() {
        let mut r = request();
        r.audio_streams = vec![
            audio(0, "aac", 2),
            audio(1, "ac3", 6),
            audio(2, "opus", 1),
        ];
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
    fn copy_audio_only_when_every_track_is_aac() {
        let mut r = request();
        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "aac", 2)];
        r.copy_audio = true;
        assert!(r.can_copy_audio());
        assert!(build_args(&r, "out.mp4").join(" ").contains("-c:a copy"));

        r.audio_streams = vec![audio(0, "aac", 2), audio(1, "ac3", 6)];
        assert!(!r.can_copy_audio());
        assert!(!build_args(&r, "out.mp4").join(" ").contains("-c:a copy"));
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
        assert!(!filters.contains("scale=480"), "should not downscale a small crop");
        assert!(filters.contains("split[a][b]"));

        r.crop = RectI::new(0, 0, 1920, 1080);
        r.display_size = SizeI::new(1920, 1080);
        assert!(build_gif_filters(&r).contains("scale=480:-2"));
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
