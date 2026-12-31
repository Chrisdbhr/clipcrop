//! End-to-end check of the preview remux: real ffmpeg, real file, track order inspected.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use clipcrop_core::ffmpeg::{self, Tools};
use clipcrop_core::ffprobe;
use clipcrop_core::preview;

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

/// Two audio tracks with distinct languages, so the order in the output is measurable.
fn two_track_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("two-tracks.mp4");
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
            "color=c=0x2E6DB4:s=640x360:r=25:d=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=2",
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
            path.to_str().unwrap(),
        ],
    );
    path
}

#[test]
fn the_chosen_track_comes_out_first_and_the_video_is_copied() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("preview");
    let source = two_track_clip(&tools.ffmpeg, &dir);

    let info = ffprobe::probe(&tools.ffprobe, &source.to_string_lossy()).expect("probe");
    assert_eq!(info.audio_streams.len(), 2);
    assert_eq!(info.audio_streams[0].language.as_deref(), Some("eng"));

    // The second track is the one the user picked as primary.
    assert!(preview::needs_remux(&info.audio_streams, 1));

    let out = dir.join("preview.mp4");
    preview::remux(
        &tools,
        &source.to_string_lossy(),
        &info.audio_streams,
        1,
        &out,
    )
    .expect("remux");

    let out_info = ffprobe::probe(&tools.ffprobe, &out.to_string_lossy()).expect("probe out");
    assert_eq!(out_info.audio_streams.len(), 2, "both tracks survive");
    assert_eq!(
        out_info.audio_streams[0].language.as_deref(),
        Some("por"),
        "the chosen track must be first"
    );
    assert_eq!(out_info.audio_streams[1].language.as_deref(), Some("eng"));
    assert_eq!(out_info.video_codec, info.video_codec, "video is copied");
    assert!(
        (out_info.duration - info.duration).abs() < 0.1,
        "duration must not change: {} vs {}",
        out_info.duration,
        info.duration
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_single_track_needs_no_remux() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("preview-single");
    let source = dir.join("one.mp4");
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
            "color=c=black:s=320x240:r=25:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=1",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            source.to_str().unwrap(),
        ],
    );

    let info = ffprobe::probe(&tools.ffprobe, &source.to_string_lossy()).expect("probe");
    assert!(!preview::needs_remux(&info.audio_streams, 0));

    std::fs::remove_dir_all(&dir).ok();
}
