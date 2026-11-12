//! Metadata for a clip, read with ffprobe.

use serde::Deserialize;

use super::crop_math::{SizeI, apply_rotation, normalize_rotation};
use super::job;

/// Extensions accepted by the open dialog and by drag-drop.
pub const SUPPORTED_EXTENSIONS: [&str; 7] =
    [".mp4", ".mov", ".mkv", ".webm", ".avi", ".m4v", ".ts"];

/// One audio track of the source.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioStream {
    /// Index among the audio streams (0-based), used as `0:a:<index>`.
    pub index: u32,
    pub codec: String,
    pub channels: u32,
    pub language: Option<String>,
    pub title: Option<String>,
}

/// Everything the UI needs to know about a source clip.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaInfo {
    pub path: String,
    pub coded_width: i32,
    pub coded_height: i32,
    pub rotation: i32,
    pub fps: f64,
    pub duration: f64,
    pub video_codec: String,
    pub pixel_format: String,
    pub format_name: String,
    /// True when the clip has at least one audio track.
    pub has_audio: bool,
    /// Codec of the first audio track, for the status line.
    pub audio_codec: String,
    /// Every audio track, in stream order. Never dropped on export.
    pub audio_streams: Vec<AudioStream>,
}

impl MediaInfo {
    /// Width as the viewer sees it; crop coordinates live in this space.
    pub fn display_width(&self) -> i32 {
        self.display_size().w
    }

    pub fn display_height(&self) -> i32 {
        self.display_size().h
    }

    /// Display size as a value (rotation applied).
    pub fn display_size(&self) -> SizeI {
        apply_rotation(self.coded_width, self.coded_height, self.rotation)
    }
}

/// True when the extension is one we accept.
pub fn is_supported(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    SUPPORTED_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(ext) && lower.len() > ext.len())
}

/// ffprobe arguments for the main probe call.
pub fn build_args(source: &str) -> Vec<String> {
    vec![
        "-v".into(),
        "error".into(),
        "-of".into(),
        "json".into(),
        "-select_streams".into(),
        "v:0".into(),
        "-show_entries".into(),
        "stream=width,height,r_frame_rate,avg_frame_rate,codec_name,pix_fmt,duration:stream_side_data=rotation"
            .into(),
        "-show_entries".into(),
        "format=duration,format_name".into(),
        source.into(),
    ]
}

/// Runs ffprobe and parses the result.
pub fn probe(ffprobe: &std::path::Path, source: &str) -> Result<MediaInfo, String> {
    let json = run_ffprobe(ffprobe, &build_args(source))?;
    let mut info = parse(&json, source)
        .ok_or_else(|| format!("ffprobe returned no video stream for: {source}"))?;

    // Every audio track, so an export can keep all of them.
    if let Ok(audio_json) = run_ffprobe(
        ffprobe,
        &[
            "-v".to_string(),
            "error".to_string(),
            "-of".to_string(),
            "json".to_string(),
            "-select_streams".to_string(),
            "a".to_string(),
            "-show_entries".to_string(),
            "stream=codec_name,channels:stream_tags=language,title".to_string(),
            source.to_string(),
        ],
    ) {
        let streams = parse_audio_streams(&audio_json);
        info.audio_codec = streams.first().map(|s| s.codec.clone()).unwrap_or_default();
        info.has_audio = !streams.is_empty();
        info.audio_streams = streams;
    }

    Ok(info)
}

fn run_ffprobe(ffprobe: &std::path::Path, args: &[String]) -> Result<String, String> {
    let mut cmd = std::process::Command::new(ffprobe);
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child = job::spawn(&mut cmd).map_err(|e| format!("could not run ffprobe: {e}"))?;
    let output = child
        .wait_with_output()
        .map_err(|e| format!("ffprobe failed to run: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "ffprobe failed ({}): {}",
            output.status.code().unwrap_or(-1),
            tail(&err, 400)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text
        .chars()
        .rev()
        .take(max)
        .collect::<Vec<char>>()
        .into_iter()
        .rev()
        .collect();
    out.insert(0, '…');
    out
}

#[derive(Deserialize)]
struct ProbeRoot {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    format: Option<ProbeFormat>,
}

#[derive(Deserialize)]
struct ProbeFormat {
    duration: Option<serde_json::Value>,
    format_name: Option<String>,
}

#[derive(Deserialize)]
struct ProbeStream {
    width: Option<i32>,
    height: Option<i32>,
    r_frame_rate: Option<String>,
    avg_frame_rate: Option<String>,
    codec_name: Option<String>,
    pix_fmt: Option<String>,
    duration: Option<serde_json::Value>,
    tags: Option<Tags>,
    side_data_list: Option<Vec<SideData>>,
}

#[derive(Deserialize)]
struct Tags {
    rotate: Option<String>,
}

#[derive(Deserialize)]
struct SideData {
    rotation: Option<f64>,
}

fn num(value: Option<&serde_json::Value>) -> f64 {
    match value {
        Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Parses the JSON produced by [`build_args`]. Pure, unit-testable.
pub fn parse(json: &str, source: &str) -> Option<MediaInfo> {
    let root: ProbeRoot = serde_json::from_str(json).ok()?;
    let v = root.streams.first()?;

    let w = v.width.unwrap_or(0);
    let h = v.height.unwrap_or(0);
    if w <= 0 || h <= 0 {
        return None;
    }

    let mut fps = parse_rational(v.avg_frame_rate.as_deref().unwrap_or(""));
    if fps < super::crop_math::MIN_FPS {
        fps = parse_rational(v.r_frame_rate.as_deref().unwrap_or(""));
    }

    let mut duration = num(v.duration.as_ref());
    if duration <= 0.0
        && let Some(format) = &root.format
    {
        duration = num(format.duration.as_ref());
    }

    let mut rotation = 0;
    if let Some(side_data) = &v.side_data_list {
        for item in side_data {
            if let Some(rot) = item.rotation {
                rotation = normalize_rotation(rot.round() as i32);
            }
        }
    }
    if rotation == 0
        && let Some(tags) = &v.tags
        && let Some(raw) = &tags.rotate
        && let Ok(value) = raw.parse::<i32>()
    {
        rotation = normalize_rotation(value);
    }

    Some(MediaInfo {
        path: source.to_string(),
        coded_width: w,
        coded_height: h,
        rotation,
        fps: if fps > 0.0 { fps } else { 25.0 },
        duration,
        video_codec: v.codec_name.clone().unwrap_or_default(),
        pixel_format: v.pix_fmt.clone().unwrap_or_default(),
        format_name: root
            .format
            .as_ref()
            .and_then(|f| f.format_name.clone())
            .unwrap_or_default(),
        has_audio: false,
        audio_codec: String::new(),
        audio_streams: Vec::new(),
    })
}

/// Parses the audio check JSON, returning every audio track in stream order.
pub fn parse_audio_streams(json: &str) -> Vec<AudioStream> {
    #[derive(Deserialize)]
    struct Root {
        #[serde(default)]
        streams: Vec<Stream>,
    }
    #[derive(Deserialize)]
    struct Stream {
        codec_name: Option<String>,
        channels: Option<u32>,
        tags: Option<StreamTags>,
    }
    #[derive(Deserialize)]
    struct StreamTags {
        language: Option<String>,
        title: Option<String>,
    }

    let Ok(root) = serde_json::from_str::<Root>(json) else {
        return Vec::new();
    };

    root.streams
        .into_iter()
        .enumerate()
        .map(|(ordinal, stream)| AudioStream {
            index: ordinal as u32,
            codec: stream.codec_name.unwrap_or_default(),
            channels: stream.channels.unwrap_or(2),
            language: stream
                .tags
                .as_ref()
                .and_then(|t| t.language.clone())
                .filter(|l| !l.is_empty() && l != "und"),
            title: stream
                .tags
                .as_ref()
                .and_then(|t| t.title.clone())
                .filter(|t| !t.is_empty()),
        })
        .collect()
}

/// Parses the audio check JSON. Kept for callers that only need the first track.
pub fn parse_audio(json: &str) -> (bool, String) {
    match parse_audio_streams(json).first() {
        Some(stream) => (true, stream.codec.clone()),
        None => (false, String::new()),
    }
}

/// Parses "30000/1001" style rationals; returns 0 on garbage.
pub fn parse_rational(text: &str) -> f64 {
    let text = text.trim();
    if text.is_empty() {
        return 0.0;
    }
    match text.split_once('/') {
        None => text.parse().unwrap_or(0.0),
        Some((num, den)) => {
            let n: f64 = num.parse().unwrap_or(0.0);
            let d: f64 = den.parse().unwrap_or(0.0);
            if d == 0.0 { 0.0 } else { n / d }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO_JSON: &str = r#"
    {
      "streams": [
        {
          "width": 640,
          "height": 360,
          "r_frame_rate": "30000/1001",
          "avg_frame_rate": "30000/1001",
          "codec_name": "h264",
          "pix_fmt": "yuv420p",
          "duration": "10.033333",
          "side_data_list": [ { "rotation": -90 } ]
        }
      ],
      "format": { "duration": "10.033333", "format_name": "mov,mp4,m4a,3gp,3g2,mj2" }
    }"#;

    #[test]
    fn parse_reads_dimensions_rate_and_rotation() {
        let info = parse(VIDEO_JSON, "phone.mp4").expect("parsed");

        assert_eq!(info.coded_width, 640);
        assert_eq!(info.coded_height, 360);
        assert_eq!(info.rotation, 270);
        assert_eq!(info.display_width(), 360);
        assert_eq!(info.display_height(), 640);
        assert!((info.fps - 29.97002997).abs() < 1e-6);
        assert!((info.duration - 10.033333).abs() < 1e-6);
        assert_eq!(info.video_codec, "h264");
        assert_eq!(info.pixel_format, "yuv420p");
    }

    #[test]
    fn parse_falls_back_to_format_duration_and_default_fps() {
        let json = r#"{
          "streams": [ { "width": 1920, "height": 1080, "codec_name": "hevc", "pix_fmt": "yuv420p10le" } ],
          "format": { "duration": "5.0", "format_name": "matroska,webm" }
        }"#;
        let info = parse(json, "clip.mkv").expect("parsed");

        assert!((info.duration - 5.0).abs() < 1e-9);
        assert!((info.fps - 25.0).abs() < 1e-9);
        assert_eq!(info.rotation, 0);
    }

    #[test]
    fn parse_rejects_streams_without_geometry() {
        assert!(parse(r#"{"streams":[]}"#, "audio-only.mp4").is_none());
        assert!(parse(r#"{"streams":[{"width":0,"height":0}]}"#, "broken.mp4").is_none());
    }

    #[test]
    fn rationals_use_ffmpeg_notation() {
        assert!((parse_rational("30000/1001") - 29.97002997).abs() < 1e-6);
        assert_eq!(parse_rational("25/1"), 25.0);
        assert_eq!(parse_rational("60"), 60.0);
        assert_eq!(parse_rational("0/0"), 0.0);
        assert_eq!(parse_rational(""), 0.0);
    }

    #[test]
    fn audio_detection_reads_the_first_stream() {
        assert_eq!(
            parse_audio(r#"{"streams":[{"codec_name":"aac"}]}"#),
            (true, "aac".into())
        );
        assert_eq!(parse_audio(r#"{"streams":[]}"#), (false, String::new()));
        assert_eq!(parse_audio("not json"), (false, String::new()));
    }

    #[test]
    fn only_video_extensions_are_supported() {
        assert!(is_supported("movie.mp4"));
        assert!(is_supported("MOVIE.MKV"));
        assert!(is_supported("clip.MoV"));
        assert!(!is_supported("notes.txt"));
        assert!(!is_supported("noextension"));
    }

    #[test]
    fn probe_args_select_the_first_video_stream() {
        let args = build_args("clip.mp4").join(" ");
        assert!(args.contains("-select_streams v:0"));
        assert!(args.contains("stream_side_data=rotation"));
        assert!(args.contains("format=duration,format_name"));
    }
}
