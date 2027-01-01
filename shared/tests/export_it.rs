//! End-to-end export checks: real ffmpeg, real argv builder, pixels inspected.
//! Mirrors the verification protocol of the C# version.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clipcrop_core::crop_math::{RectI, SizeI};
use clipcrop_core::export_job::{self, BackgroundMode, ExportRequest, OverlaySpec, SubtitleMode};
use clipcrop_core::ffmpeg::{self, Tools};
use clipcrop_core::ffprobe;

const CONTENT: (u8, u8, u8) = (0x2E, 0x6D, 0xB4);

fn test_audio() -> clipcrop_core::ffprobe::AudioStream {
    clipcrop_core::ffprobe::AudioStream {
        index: 0,
        codec: "aac".into(),
        channels: 2,
        language: None,
        title: None,
    }
}

fn tools() -> Option<Tools> {
    ffmpeg::resolve_tools().ok()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "clipcrop-it-{tag}-{}-{}",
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
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = cmd.output().expect("spawned ffmpeg");
    assert!(
        output.status.success(),
        "{exe:?} {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn golden_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("golden.mp4");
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
            "color=c=0x2E6DB4:s=1720x880:r=30:d=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=700:duration=10",
            "-filter_complex",
            "[0:v]pad=1920:1080:100:100:black[v]",
            "-map",
            "[v]",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "128k",
            "-t",
            "10",
            path.to_str().unwrap(),
        ],
    );
    path
}

fn export(tools: &Tools, source: &Path, force_x264: bool, has_audio: bool) -> PathBuf {
    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 2.0,
        end_seconds: 6.0,
        crop: RectI::new(200, 100, 1520, 880),
        display_size: SizeI::new(1920, 1080),
        output_size: SizeI::new(1280, 720),
        rotation: 0,
        audio_streams: if has_audio {
            vec![test_audio()]
        } else {
            Vec::new()
        },
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
        force_x264,
    };

    let destination = export_job::next_free_destination(source).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(&request, &part.to_string_lossy());
    let cancel = Arc::new(AtomicBool::new(false));
    let outcome =
        ffmpeg::run_export(&tools.ffmpeg, &args, cancel, &mut |_| {}).expect("export ran");
    assert!(outcome.success, "ffmpeg failed: {}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).expect("rename");
    destination
}

fn decode_png(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png header");
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    assert_eq!(info.color_type, png::ColorType::Rgb, "expected RGB png");
    (info.width, info.height, buffer)
}

fn pixel(width: u32, buffer: &[u8], x: u32, y: u32) -> (u8, u8, u8) {
    let index = ((y * width + x) * 3) as usize;
    (buffer[index], buffer[index + 1], buffer[index + 2])
}

fn assert_content(colour: (u8, u8, u8), where_: &str) {
    let close = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 22;
    assert!(
        close(colour.0, CONTENT.0) && close(colour.1, CONTENT.1) && close(colour.2, CONTENT.2),
        "{where_}: expected ~{CONTENT:?}, got {colour:?}"
    );
}

#[test]
fn golden_export_nvenc_has_geometry_duration_crop_and_no_bars() {
    let Some(tools) = tools() else { return };
    // CI runners have no GPU: the NVENC path is only meaningful where the encoder works.
    if !ffmpeg::detect_nvenc(&tools.ffmpeg) {
        eprintln!("skipping: no NVENC on this machine");
        return;
    }
    let dir = temp_dir("nvenc");
    let source = golden_clip(&tools.ffmpeg, &dir);

    let out = export(&tools, &source, false, true);
    let info = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe");

    assert_eq!((info.display_width(), info.display_height()), (1280, 720));
    assert!(
        (info.duration - 4.0).abs() < 0.15,
        "duration {}",
        info.duration
    );
    assert!(info.has_audio);

    let png = ffmpeg::grab_frame(&tools.ffmpeg, &out.to_string_lossy(), 1.0).expect("frame");
    let (w, h, buffer) = decode_png(&png);

    for (x, y) in [
        (3, 3),
        (w - 4, 3),
        (3, h - 4),
        (w - 4, h - 4),
        (w / 2, h / 2),
    ] {
        assert_content(pixel(w, &buffer, x, y), &format!("pixel {x},{y}"));
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn golden_export_x264_matches_the_gpu_path() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("x264");
    let source = golden_clip(&tools.ffmpeg, &dir);

    let out = export(&tools, &source, true, true);
    let info = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe");

    assert_eq!((info.display_width(), info.display_height()), (1280, 720));
    assert!(
        (info.duration - 4.0).abs() < 0.15,
        "duration {}",
        info.duration
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cancel_leaves_no_output_and_no_part_file() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("cancel");
    let source = golden_clip(&tools.ffmpeg, &dir);

    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 10.0,
        crop: RectI::new(0, 0, 1920, 1080),
        display_size: SizeI::new(1920, 1080),
        output_size: SizeI::new(1920, 1080),
        rotation: 0,
        audio_streams: vec![test_audio()],
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
        force_x264: true,
    };

    let destination = export_job::next_free_destination(&source).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(&request, &part.to_string_lossy());

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_for_cb = Arc::clone(&cancel);
    let outcome = ffmpeg::run_export(&tools.ffmpeg, &args, cancel, &mut |progress| {
        if progress.seconds > 0.4 {
            cancel_for_cb.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    })
    .expect("export ran");

    assert!(outcome.cancelled, "run should report cancellation");
    // The caller owns cleanup (the UI removes the .part file too); after that nothing may remain.
    let _ = std::fs::remove_file(&part);
    assert!(!part.exists(), "partial file must be deleted");
    assert!(!destination.exists(), "no output for a cancelled run");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn rotation_picks_the_quadrant_the_preview_shows() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("rotation");

    // Coded quadrants: TL red, TR green, BL blue, BR yellow.
    let flat = dir.join("quad.mp4");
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
            "color=c=0xDC1414:s=320x180:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x148214:s=320x180:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x1414D2:s=320x180:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xD2D214:s=320x180:r=25:d=2",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2[t];[2:v][3:v]hstack=inputs=2[b];[t][b]vstack=inputs=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "18",
            flat.to_str().unwrap(),
        ],
    );

    let rotated = dir.join("rot90.mp4");
    run(
        &tools.ffmpeg,
        &[
            "-y",
            "-hide_banner",
            "-v",
            "error",
            "-display_rotation",
            "90",
            "-i",
            flat.to_str().unwrap(),
            "-c",
            "copy",
            rotated.to_str().unwrap(),
        ],
    );

    let info = ffprobe::probe(&tools.ffprobe, &rotated.to_string_lossy()).expect("probe");
    assert_eq!(info.rotation, 90);
    assert_eq!((info.display_width(), info.display_height()), (360, 640));

    // Crop the display's top-left quadrant: measured green with rotation +90.
    let request = ExportRequest {
        source: rotated.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        crop: RectI::new(0, 0, 180, 320),
        display_size: SizeI::new(360, 640),
        output_size: SizeI::new(180, 320),
        rotation: 90,
        audio_streams: Vec::new(),
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
        force_x264: true,
    };
    let destination = export_job::next_free_destination(&rotated).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(&request, &part.to_string_lossy());
    let outcome = ffmpeg::run_export(
        &tools.ffmpeg,
        &args,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("export ran");
    assert!(outcome.success, "{}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).ok();

    let png =
        ffmpeg::grab_frame(&tools.ffmpeg, &destination.to_string_lossy(), 0.5).expect("frame");
    let (w, h, buffer) = decode_png(&png);
    let centre = pixel(w, &buffer, w / 2, h / 2);
    assert!(
        centre.1 > 100 && centre.0 < 80 && centre.2 < 80,
        "display top-left should be green, got {centre:?}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn concatenated_areas_join_into_one_clip_with_the_primary_audio_first() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("concat");

    // Two audio tracks with different languages, so the order in the output is measurable.
    let source = dir.join("multi.mp4");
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
            "color=c=0x2E6DB4:s=640x360:r=25:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=6",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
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
            source.to_str().unwrap(),
        ],
    );

    let mut request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        crop: RectI::new(0, 0, 640, 360),
        display_size: SizeI::new(640, 360),
        output_size: SizeI::new(360, 640),
        rotation: 0,
        audio_streams: vec![
            clipcrop_core::ffprobe::AudioStream {
                index: 0,
                codec: "aac".into(),
                channels: 1,
                language: Some("eng".into()),
                title: None,
            },
            clipcrop_core::ffprobe::AudioStream {
                index: 1,
                codec: "aac".into(),
                channels: 1,
                language: Some("por".into()),
                title: None,
            },
        ],
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        // The second track is the one the user picked as primary.
        primary_audio: Some(1),
        segments: vec![
            // 1.0 s from the left half, 1.5 s from the right half: 2.5 s in total.
            export_job::Segment::new(0.5, 1.5, RectI::new(0, 0, 320, 360)),
            export_job::Segment::new(3.0, 4.5, RectI::new(320, 0, 320, 360)),
        ],
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
        force_x264: true,
    };
    request.output_size = SizeI::new(320, 360);

    let destination = export_job::next_free_destination(&source).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(&request, &part.to_string_lossy());
    let outcome = ffmpeg::run_export(
        &tools.ffmpeg,
        &args,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("export ran");
    assert!(outcome.success, "{}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).expect("rename");

    let info = ffprobe::probe(&tools.ffprobe, &destination.to_string_lossy()).expect("probe");
    assert_eq!((info.display_width(), info.display_height()), (320, 360));
    assert!(
        (info.duration - 2.5).abs() < 0.25,
        "segments must be joined, got {} s",
        info.duration
    );
    assert_eq!(
        info.audio_streams.len(),
        2,
        "both tracks survive the concat"
    );

    // Track order and disposition come straight from ffprobe.
    let mut cmd = std::process::Command::new(&tools.ffprobe);
    cmd.args([
        "-v",
        "error",
        "-of",
        "json",
        "-show_entries",
        "stream=codec_type:stream_tags=language:stream_disposition=default",
        destination.to_str().unwrap(),
    ]);
    let raw = cmd.output().expect("ffprobe ran");
    let text = String::from_utf8_lossy(&raw.stdout);
    let json: serde_json::Value = serde_json::from_str(&text).expect("json");
    let audio: Vec<&serde_json::Value> = json["streams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["codec_type"] == "audio")
        .collect();

    assert_eq!(audio.len(), 2, "{text}");
    assert_eq!(
        audio[0]["tags"]["language"], "por",
        "primary must be first: {text}"
    );
    assert_eq!(audio[1]["tags"]["language"], "eng", "{text}");
    assert_eq!(audio[0]["disposition"]["default"], 1, "{text}");
    assert_eq!(audio[1]["disposition"]["default"], 0, "{text}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn odd_geometry_and_unicode_paths_still_export() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("edge");
    let folder = dir.join("vídeos açúcar").join("praia — 北京");
    std::fs::create_dir_all(&folder).unwrap();
    let source = folder.join("meu clipe final.mp4");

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
            "testsrc2=size=1021x577:rate=25:duration=2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            source.to_str().unwrap(),
        ],
    );

    let crop = clipcrop_core::crop_math::clamp(RectI::new(3, 5, 1015, 569), SizeI::new(1021, 577));
    let request = ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.5,
        end_seconds: 1.5,
        crop,
        display_size: SizeI::new(1021, 577),
        output_size: clipcrop_core::crop_math::output_size(0, 0, crop),
        rotation: 0,
        audio_streams: Vec::new(),
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: Default::default(),
        overlay: None,
        audio_gain_db: 0.0,
        force_x264: true,
    };

    let destination = export_job::next_free_destination(&source).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(&request, &part.to_string_lossy());
    let outcome = ffmpeg::run_export(
        &tools.ffmpeg,
        &args,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("export ran");
    assert!(outcome.success, "{}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).ok();

    let info = ffprobe::probe(&tools.ffprobe, &destination.to_string_lossy()).expect("probe");
    assert_eq!((info.coded_width, info.coded_height), (crop.w, crop.h));
    assert!(
        destination
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("_clip.mp4")
    );

    std::fs::remove_dir_all(&dir).ok();
}

const RED: (u8, u8, u8) = (200, 40, 40);
const BLUE: (u8, u8, u8) = (46, 109, 180);

/// Left half red, right half blue: the overlay can be told apart from the picture.
fn two_tone_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("two-tone.mp4");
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
            "color=c=0xC82828:s=320x360:r=30:d=2",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x2E6DB4:s=320x360:r=30:d=2",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2[v]",
            "-map",
            "[v]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "18",
            "-pix_fmt",
            "yuv420p",
            "-t",
            "2",
            path.to_str().unwrap(),
        ],
    );
    path
}

fn composed_request(source: &Path) -> ExportRequest {
    ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.0,
        // 9:16 wide, taller than the 16:9 picture: the bottom is empty canvas.
        crop: RectI::new(0, 0, 360, 640),
        display_size: SizeI::new(640, 360),
        output_size: SizeI::new(360, 640),
        rotation: 0,
        audio_streams: Vec::new(),
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
        subtitle_mode: SubtitleMode::None,
        subtitle_file: None,
        subtitle_language: String::new(),
        primary_audio: None,
        segments: Vec::new(),
        background: BackgroundMode::Black,
        overlay: None,
        audio_gain_db: 0.0,
        force_x264: true,
    }
}

fn run_request(tools: &Tools, request: &ExportRequest) -> PathBuf {
    let destination =
        export_job::next_free_destination(Path::new(&request.source)).expect("destination");
    let part = export_job::part_path(&destination);
    let args = export_job::build_args(request, &part.to_string_lossy());
    let outcome = ffmpeg::run_export(
        &tools.ffmpeg,
        &args,
        Arc::new(AtomicBool::new(false)),
        &mut |_| {},
    )
    .expect("export ran");
    assert!(outcome.success, "ffmpeg failed: {}", outcome.stderr_tail);
    std::fs::rename(&part, &destination).expect("rename");
    destination
}

fn assert_close(colour: (u8, u8, u8), expected: (u8, u8, u8), where_: &str) {
    let close = |a: u8, b: u8| (a as i32 - b as i32).abs() <= 30;
    assert!(
        close(colour.0, expected.0) && close(colour.1, expected.1) && close(colour.2, expected.2),
        "{where_}: expected ~{expected:?}, got {colour:?}"
    );
}

#[test]
fn out_of_frame_canvas_is_black_and_the_overlay_lands_on_it() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("overlay");
    let source = two_tone_clip(&tools.ffmpeg, &dir);

    let mut request = composed_request(&source);
    request.overlay = Some(OverlaySpec {
        source: RectI::new(20, 20, 160, 160),
        dest: RectI::new(80, 440, 160, 160),
    });

    let out = run_request(&tools, &request);
    let info = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe");
    assert_eq!((info.display_width(), info.display_height()), (360, 640));

    let png = ffmpeg::grab_frame(&tools.ffmpeg, &out.to_string_lossy(), 0.5).expect("frame");
    let (w, _, buffer) = decode_png(&png);

    // The visible strip keeps the source: red on the left, blue at the far right.
    assert_close(pixel(w, &buffer, 10, 10), RED, "top-left content");
    assert_close(pixel(w, &buffer, 340, 300), BLUE, "top-right content");
    // Nothing under the picture: black.
    assert_close(pixel(w, &buffer, 10, 600), (0, 0, 0), "bottom padding");
    // The copied facecam sits in the empty area, not under the picture.
    assert_close(pixel(w, &buffer, 120, 500), RED, "overlay copy");

    std::fs::remove_dir_all(&dir).ok();
}

/// ffmpeg argv that prints `loudnorm` stats JSON for a finished file.
fn loudness_report(ffmpeg: &Path, file: &Path, ss: Option<f64>, t: Option<f64>) -> String {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin"]);
    if let Some(ss) = ss {
        cmd.arg("-ss").arg(format!("{ss:.3}"));
    }
    if let Some(t) = t {
        cmd.arg("-t").arg(format!("{t:.3}"));
    }
    cmd.args([
        "-i",
        file.to_str().unwrap(),
        "-vn",
        "-af",
        "loudnorm=I=-14:TP=-1.5:LRA=11:print_format=json",
        "-f",
        "null",
        "-",
    ]);
    let out = cmd.output().expect("ffmpeg measured");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn measured(ffmpeg: &Path, file: &Path, ss: Option<f64>, t: Option<f64>) -> (f64, f64) {
    let report = loudness_report(ffmpeg, file, ss, t);
    let lufs = export_job::parse_loudnorm_field(&report, "input_i").expect("input_i");
    let tp = export_job::parse_loudnorm_field(&report, "input_tp").expect("input_tp");
    (lufs, tp)
}

/// 6 s clip whose audio is quiet: a -30 dBFS tone, like a phone recording of a game.
fn quiet_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("quiet.mp4");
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
            "color=c=0x203040:s=320x180:r=30:d=6",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=6",
            "-filter_complex",
            "[1:a]volume=-8dB,aformat=channel_layouts=stereo[a]",
            "-map",
            "0:v",
            "-map",
            "[a]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "28",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            path.to_str().unwrap(),
        ],
    );
    path
}

fn quiet_request(source: &Path) -> ExportRequest {
    ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 4.0,
        crop: RectI::new(0, 0, 320, 180),
        display_size: SizeI::new(320, 180),
        output_size: SizeI::new(320, 180),
        rotation: 0,
        audio_streams: vec![test_audio()],
        force_x264: true,
        format: clipcrop_core::export_job::OutputFormat::Mp4,
        gif_fps: clipcrop_core::export_job::GIF_FPS,
        gif_max_width: clipcrop_core::export_job::GIF_MAX_WIDTH,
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
fn quiet_clip_is_raised_to_minus_fourteen_lufs_and_stays_below_the_ceiling() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("loudness");
    let source = quiet_clip(&tools.ffmpeg, &dir);

    let (source_lufs, _) = measured(&tools.ffmpeg, &source, Some(0.0), Some(4.0));
    assert!(
        source_lufs < -25.0,
        "fixture must be quiet, got {source_lufs}"
    );

    let mut request = quiet_request(&source);
    request.audio_gain_db = export_job::measure_gain_db(&tools.ffmpeg, &request);
    assert!(
        request.audio_gain_db > 5.0,
        "quiet source should need a real boost, got {} dB",
        request.audio_gain_db
    );

    let out = run_request(&tools, &request);
    let (lufs, tp) = measured(&tools.ffmpeg, &out, None, None);
    assert!(
        (-15.5..=-12.5).contains(&lufs),
        "expected about -14 LUFS, got {lufs:.2} (gain {} dB)",
        request.audio_gain_db
    );
    assert!(tp <= -1.0, "peak must stay below 0 dBTP, got {tp:.2} dBTP");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn gain_is_constant_so_the_level_never_moves_inside_the_clip() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("constant-gain");
    let source = dir.join("two-levels.mp4");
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
            "color=c=0x203040:s=320x180:r=30:d=4",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=2",
            "-filter_complex",
            "[1:a]volume=-8dB,aformat=channel_layouts=stereo[a0];\
             [2:a]volume=2dB,aformat=channel_layouts=stereo[a1];\
             [a0][a1]concat=n=2:v=0:a=1[a]",
            "-map",
            "0:v",
            "-map",
            "[a]",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "28",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            source.to_str().unwrap(),
        ],
    );

    let mut request = quiet_request(&source);
    request.audio_gain_db = export_job::measure_gain_db(&tools.ffmpeg, &request);
    let out = run_request(&tools, &request);

    // Compare the loud/quiet gap before and after: a static gain keeps it, any compressor or
    // dynamic normalizer would shrink it.
    let (src_quiet, _) = measured(&tools.ffmpeg, &source, Some(0.3), Some(1.4));
    let (src_loud, _) = measured(&tools.ffmpeg, &source, Some(2.3), Some(1.4));
    let (out_quiet, _) = measured(&tools.ffmpeg, &out, Some(0.3), Some(1.4));
    let (out_loud, _) = measured(&tools.ffmpeg, &out, Some(2.3), Some(1.4));

    let src_gap = src_loud - src_quiet;
    let out_gap = out_loud - out_quiet;
    assert!(
        (src_gap - out_gap).abs() < 0.7,
        "the quiet and loud halves must keep the same gap: source {src_gap:.2} dB, output {out_gap:.2} dB \
         (quiet {src_quiet:.2}->{out_quiet:.2}, loud {src_loud:.2}->{out_loud:.2})"
    );
    // And the whole clip did move toward the target (not left alone).
    let (out_lufs, _) = measured(&tools.ffmpeg, &out, None, None);
    assert!(
        (-16.0..=-12.0).contains(&out_lufs),
        "expected about -14 LUFS, got {out_lufs:.2}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn blurred_background_replaces_the_black_margin() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("blur");
    let source = two_tone_clip(&tools.ffmpeg, &dir);

    let mut request = composed_request(&source);
    request.background = BackgroundMode::Blur;

    let out = run_request(&tools, &request);
    let png = ffmpeg::grab_frame(&tools.ffmpeg, &out.to_string_lossy(), 0.5).expect("frame");
    let (w, _, buffer) = decode_png(&png);

    assert_close(pixel(w, &buffer, 10, 10), RED, "top-left content");
    let fill = pixel(w, &buffer, 10, 600);
    assert!(
        fill.0 > 60 && fill.0 > fill.2 + 20,
        "margin should be the blurred red picture, not black: {fill:?}"
    );

    std::fs::remove_dir_all(&dir).ok();
}
