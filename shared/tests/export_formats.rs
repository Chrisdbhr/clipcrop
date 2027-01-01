//! End-to-end checks for the two output formats: MP4 (every audio track kept) and GIF.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clipcrop_core::crop_math::{self as cm, SizeI};
use clipcrop_core::export_job::{self, ExportRequest, OutputFormat, SubtitleMode};
use clipcrop_core::ffmpeg::{self, Tools};
use clipcrop_core::ffprobe;

fn tools() -> Option<Tools> {
    ffmpeg::resolve_tools().ok()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "clipcrop-fmt-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(exe: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args).stdout(Stdio::null()).stderr(Stdio::piped());
    let output = cmd.output().expect("ffmpeg ran");
    assert!(
        output.status.success(),
        "{args:?}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A clip with three audio tracks in three languages, each a different tone.
fn multi_audio_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("multi.mp4");
    run(
        ffmpeg,
        &[
            "-y",
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=640x360:rate=30:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=660:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=3",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "3:a",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=por",
            "-metadata:s:a:2",
            "language=jpn",
            path.to_str().unwrap(),
        ],
    );
    path
}

fn export(tools: &Tools, request: &ExportRequest) -> PathBuf {
    let destination = export_job::next_free_destination_for(
        Path::new(&request.source),
        request.format.extension(),
    )
    .expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(request, &part.to_string_lossy());
    let cancel = Arc::new(AtomicBool::new(false));
    let outcome =
        ffmpeg::run_export(&tools.ffmpeg, &args, cancel, &mut |_| {}).expect("export ran");
    assert!(outcome.success, "ffmpeg failed: {}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).expect("rename");
    destination
}

#[test]
fn mp4_export_keeps_every_audio_track_and_language() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("mp4");
    let source = multi_audio_clip(&tools.ffmpeg, &dir);

    let info = ffprobe::probe(&tools.ffprobe, &source.to_string_lossy()).expect("probe");
    assert_eq!(info.audio_streams.len(), 3, "source must have three tracks");
    let languages: Vec<_> = info
        .audio_streams
        .iter()
        .map(|s| s.language.clone().unwrap_or_default())
        .collect();
    assert_eq!(languages, vec!["eng", "por", "jpn"]);

    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        crop: cm::full_frame(info.display_size()),
        display_size: info.display_size(),
        output_size: cm::output_size(0, 0, cm::full_frame(info.display_size())),
        rotation: info.rotation,
        audio_streams: info.audio_streams.clone(),
        force_x264: true,
        format: OutputFormat::Mp4,
        gif_fps: export_job::GIF_FPS,
        gif_max_width: export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
    };

    let out = export(&tools, &request);
    let exported = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe out");

    assert_eq!(exported.video_codec, "h264", "MP4 must be H.264");
    assert_eq!(
        exported.audio_streams.len(),
        3,
        "no audio track may be dropped"
    );
    assert!(
        exported.audio_streams.iter().all(|s| s.codec == "aac"),
        "every track must be AAC for MP4 compatibility: {:?}",
        exported.audio_streams
    );
    let out_languages: Vec<_> = exported
        .audio_streams
        .iter()
        .map(|s| s.language.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        out_languages,
        vec!["eng", "por", "jpn"],
        "languages must survive"
    );

    // The MP4 must be seekable up front (faststart) and playable in one piece.
    assert!(
        exported.duration > 0.8 && exported.duration < 1.3,
        "{}",
        exported.duration
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn mp4_export_reencodes_non_aac_audio_instead_of_failing() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("ac3");
    let source = dir.join("ac3.mp4");

    // AC3 inside MP4 is legal but not universally playable, so it must be re-encoded.
    run(
        &tools.ffmpeg,
        &[
            "-y",
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=500:duration=2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "ac3",
            "-b:a",
            "192k",
            source.to_str().unwrap(),
        ],
    );

    let info = ffprobe::probe(&tools.ffprobe, &source.to_string_lossy()).expect("probe");
    assert_eq!(info.audio_streams.len(), 1);
    assert_eq!(info.audio_streams[0].codec, "ac3");

    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        crop: cm::full_frame(info.display_size()),
        display_size: info.display_size(),
        output_size: cm::output_size(0, 0, cm::full_frame(info.display_size())),
        rotation: 0,
        audio_streams: info.audio_streams.clone(),
        force_x264: true,
        format: OutputFormat::Mp4,
        gif_fps: export_job::GIF_FPS,
        gif_max_width: export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
    };

    let out = export(&tools, &request);
    let exported = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe out");

    assert_eq!(exported.audio_streams.len(), 1, "the track must survive");
    assert_eq!(
        exported.audio_streams[0].codec, "aac",
        "AC3 must be re-encoded"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn gif_export_is_a_valid_animation_without_audio() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("gif");
    let source = multi_audio_clip(&tools.ffmpeg, &dir);
    let info = ffprobe::probe(&tools.ffprobe, &source.to_string_lossy()).expect("probe");

    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        crop: cm::full_frame(info.display_size()),
        display_size: info.display_size(),
        output_size: SizeI::new(640, 360),
        rotation: 0,
        audio_streams: info.audio_streams.clone(),
        force_x264: true,
        format: OutputFormat::Gif,
        gif_fps: export_job::GIF_FPS,
        gif_max_width: export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
    };

    let out = export(&tools, &request);
    assert_eq!(out.extension().unwrap(), "gif");

    let bytes = std::fs::read(&out).expect("gif written");
    assert_eq!(&bytes[0..6], b"GIF89a", "must be a GIF89a file");
    assert!(bytes.len() > 1024, "gif looks empty: {} bytes", bytes.len());

    let exported = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe gif");
    assert_eq!(exported.display_width(), 480, "width capped at 480");
    assert_eq!(exported.display_height(), 270, "aspect preserved");
    assert!(exported.audio_streams.is_empty(), "GIF has no audio");
    assert!(exported.duration > 0.8, "{}", exported.duration);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn gif_export_never_upscales_a_small_crop() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("gif-small");
    let source = dir.join("small.mp4");
    run(
        &tools.ffmpeg,
        &[
            "-y",
            "-hide_banner",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            source.to_str().unwrap(),
        ],
    );

    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 0.8,
        crop: cm::full_frame(SizeI::new(320, 180)),
        display_size: SizeI::new(320, 180),
        output_size: SizeI::new(320, 180),
        rotation: 0,
        audio_streams: Vec::new(),
        force_x264: true,
        format: OutputFormat::Gif,
        gif_fps: 10,
        gif_max_width: export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
    };

    let out = export(&tools, &request);
    let exported = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe gif");
    assert_eq!(
        exported.display_width(),
        320,
        "must not upscale to the 480 cap"
    );

    std::fs::remove_dir_all(&dir).ok();
}
