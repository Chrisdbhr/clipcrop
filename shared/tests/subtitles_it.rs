//! End-to-end subtitle checks: a soft track inside the MP4, and burned captions in the TikTok band.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clipcrop_core::crop_math::{self as cm, SizeI};
use clipcrop_core::export_job::{self, ExportRequest, OutputFormat, SubtitleMode};
use clipcrop_core::ffmpeg::{self, Tools};
use clipcrop_core::whisper::{self, Transcript, Word};

fn tools() -> Option<Tools> {
    ffmpeg::resolve_tools().ok()
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "clipcrop-sub-{tag}-{}-{}",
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

/// A vertical clip, the shape short-form captions are designed for.
fn vertical_clip(ffmpeg: &Path, dir: &Path) -> PathBuf {
    let path = dir.join("vertical.mp4");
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
            "color=c=0x202020:s=1080x1920:r=30:d=2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            path.to_str().unwrap(),
        ],
    );
    path
}

fn sample_transcript() -> Transcript {
    Transcript {
        language: "pt".into(),
        words: vec![
            Word {
                start: 0.0,
                end: 0.4,
                text: "primeira".into(),
            },
            Word {
                start: 0.4,
                end: 0.8,
                text: "linha".into(),
            },
            Word {
                start: 0.8,
                end: 1.2,
                text: "aqui".into(),
            },
        ],
    }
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

/// Decodes one frame at full resolution (the shared grabber downscales to 720p).
fn frame_at(ffmpeg: &Path, source: &Path, seconds: f64) -> (usize, usize, Vec<u8>) {
    let mut cmd = std::process::Command::new(ffmpeg);
    cmd.args([
        "-v",
        "error",
        "-ss",
        &format!("{seconds:.3}"),
        "-i",
        source.to_str().unwrap(),
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "-",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let output = cmd.output().expect("ffmpeg ran");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let decoder = png::Decoder::new(std::io::Cursor::new(output.stdout));
    let mut reader = decoder.read_info().expect("png header");
    let mut buffer = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buffer).expect("png frame");

    // GIF frames decode as RGBA; normalise so the pixel checks stay simple.
    let rgb = match info.color_type {
        png::ColorType::Rgb => buffer[..info.buffer_size()].to_vec(),
        png::ColorType::Rgba => {
            let (pixels, _) = buffer[..info.buffer_size()].as_chunks::<4>();
            pixels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
        }
        other => panic!("unexpected png colour type {other:?}"),
    };
    (info.width as usize, info.height as usize, rgb)
}

/// Counts near-white pixels in a horizontal band.
fn bright_in_band(width: usize, buffer: &[u8], top: usize, bottom: usize) -> usize {
    let mut count = 0;
    for y in top..bottom {
        for x in 0..width {
            let index = (y * width + x) * 3;
            if buffer[index] > 200 && buffer[index + 1] > 200 && buffer[index + 2] > 200 {
                count += 1;
            }
        }
    }
    count
}

fn base_request(source: &Path, size: SizeI) -> ExportRequest {
    ExportRequest {
        source: source.to_string_lossy().into_owned(),
        start_seconds: 0.0,
        end_seconds: 1.5,
        crop: cm::full_frame(size),
        display_size: size,
        output_size: cm::output_size(0, 0, cm::full_frame(size)),
        rotation: 0,
        audio_streams: Vec::new(),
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
    }
}

#[test]
fn embedded_subtitles_become_a_soft_track() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("embed");
    let source = vertical_clip(&tools.ffmpeg, &dir);
    let size = SizeI::new(1080, 1920);

    let (srt, _ass) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs");

    let mut request = base_request(&source, size);
    request.subtitle_mode = SubtitleMode::Embed;
    request.subtitle_file = Some(srt.to_string_lossy().into_owned());
    request.subtitle_language = "por".into();

    let out = export(&tools, &request);

    // ffprobe must report a subtitle stream, and the video must still be there.
    let mut cmd = std::process::Command::new(&tools.ffprobe);
    cmd.args([
        "-v",
        "error",
        "-of",
        "json",
        "-show_entries",
        "stream=codec_type,codec_name:stream_tags=language",
        out.to_str().unwrap(),
    ]);
    let output = cmd.output().expect("ffprobe ran");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("\"codec_type\": \"subtitle\""), "{text}");
    assert!(text.contains("mov_text"), "{text}");
    assert!(text.contains("\"codec_type\": \"video\""), "{text}");
    assert!(text.contains("por"), "language tag missing: {text}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn burned_captions_draw_white_pixels_in_the_tiktok_band() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("burn");
    let source = vertical_clip(&tools.ffmpeg, &dir);
    let size = SizeI::new(1080, 1920);

    let (_srt, ass) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs");

    let mut request = base_request(&source, size);
    request.subtitle_mode = SubtitleMode::Burn;
    request.subtitle_file = Some(ass.to_string_lossy().into_owned());

    let out = export(&tools, &request);

    // The source is flat dark grey; any near-white pixel can only come from the caption.
    let (width, height, buffer) = frame_at(&tools.ffmpeg, &out, 0.5);
    assert_eq!((width, height), (1080, 1920));

    // Count near-white pixels inside the caption band only.
    let band_top = (height as f64 * 0.55) as usize;
    let band_bottom = (height as f64 * 0.70) as usize;
    let bright = bright_in_band(width, &buffer, band_top, band_bottom);
    assert!(
        bright > 500,
        "expected burned caption pixels, found {bright}"
    );

    // And nothing outside the band: the caption must be positioned, not stretched.
    let outside = bright_in_band(width, &buffer, 0, band_top);
    assert_eq!(outside, 0, "caption leaked above the band");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn gif_burns_captions_too() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("gif");
    let source = vertical_clip(&tools.ffmpeg, &dir);
    let size = SizeI::new(1080, 1920);

    let (_srt, ass) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs");
    let mut request = base_request(&source, size);
    request.format = OutputFormat::Gif;
    request.subtitle_mode = SubtitleMode::Burn;
    request.subtitle_file = Some(ass.to_string_lossy().into_owned());
    request.output_size = SizeI::new(480, 853);

    let out = export(&tools, &request);
    assert_eq!(out.extension().unwrap(), "gif");

    let (width, height, buffer) = frame_at(&tools.ffmpeg, &out, 0.5);
    assert_eq!(width, 480, "gif must stay at the 480 px cap");

    // The caption band is the same fraction of the height, whatever the scale.
    let band_top = (height as f64 * 0.55) as usize;
    let band_bottom = (height as f64 * 0.70) as usize;
    let bright = bright_in_band(width, &buffer, band_top, band_bottom);
    assert!(
        bright > 100,
        "expected burned caption pixels in the gif, found {bright}"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn concatenated_areas_burn_their_own_captions() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("concat-burn");
    let source = vertical_clip(&tools.ffmpeg, &dir);
    let size = SizeI::new(1080, 1920);

    let (_srt_a, ass_a) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs a");
    let (_srt_b, ass_b) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs b");

    let mut request = base_request(&source, size);
    request.subtitle_mode = SubtitleMode::Burn;
    request.output_size = size;
    request.segments = vec![
        {
            let mut segment = export_job::Segment::new(0.0, 1.0, cm::full_frame(size));
            segment.subtitle_file = Some(ass_a.to_string_lossy().into_owned());
            segment
        },
        {
            let mut segment = export_job::Segment::new(1.0, 2.0, cm::full_frame(size));
            segment.subtitle_file = Some(ass_b.to_string_lossy().into_owned());
            segment
        },
    ];

    let out = export(&tools, &request);

    // Each half of the joined clip must show its own caption in the TikTok band.
    for (seconds, label) in [(0.4, "first segment"), (1.4, "second segment")] {
        let (width, height, buffer) = frame_at(&tools.ffmpeg, &out, seconds);
        let band_top = (height as f64 * 0.55) as usize;
        let band_bottom = (height as f64 * 0.70) as usize;
        let bright = bright_in_band(width, &buffer, band_top, band_bottom);
        assert!(
            bright > 500,
            "{label}: expected burned caption pixels, found {bright}"
        );
        let outside = bright_in_band(width, &buffer, 0, band_top);
        assert_eq!(outside, 0, "{label}: caption leaked above the band");
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn horizontal_clip_keeps_captions_in_the_lower_third() {
    let Some(tools) = tools() else { return };
    let dir = temp_dir("horizontal");
    let source = dir.join("horizontal.mp4");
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
            "color=c=0x202020:s=1920x1080:r=30:d=2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
            source.to_str().unwrap(),
        ],
    );
    let size = SizeI::new(1920, 1080);

    let (_srt, ass) =
        whisper::write_subtitles(&sample_transcript(), &source, size, None).expect("subs");
    let mut request = base_request(&source, size);
    request.subtitle_mode = SubtitleMode::Burn;
    request.subtitle_file = Some(ass.to_string_lossy().into_owned());

    let out = export(&tools, &request);
    let (width, height, buffer) = frame_at(&tools.ffmpeg, &out, 0.5);
    assert_eq!((width, height), (1920, 1080));

    let band_top = (height as f64 * 0.82) as usize;
    let bright = bright_in_band(width, &buffer, band_top, height);
    assert!(
        bright > 300,
        "expected a lower-third caption, found {bright}"
    );

    std::fs::remove_dir_all(&dir).ok();
}
