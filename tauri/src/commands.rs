//! Tauri commands: the bridge between the webview and `clipcrop-core`.
//!
//! The frontend owns the UI (video element, crop overlay, timeline, inputs); Rust owns ffmpeg.
//! All media work goes through `clipcrop-core`, the same crate the GPUI build uses.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use clipcrop_core::crop_math::{self as cm, RectI, SizeI};
use clipcrop_core::export_job::{self, ExportRequest, OutputFormat, SubtitleMode};
use clipcrop_core::ffmpeg::{self, Tools};
use clipcrop_core::ffprobe::{self, AudioStream, MediaInfo};
use clipcrop_core::{job, logging, preview, project, shell, whisper};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

/// What the frontend needs to know about the machine.
#[derive(Serialize)]
pub struct AppInfo {
    pub ffmpeg: String,
    pub ffprobe: String,
    pub nvenc: bool,
    pub log_path: String,
    pub version: String,
}

/// Everything shared between commands.
pub struct AppState {
    pub tools: Result<Tools, String>,
    pub nvenc: bool,
    pub cancel: Arc<AtomicBool>,
    pub log_path: String,
    /// Reports collected by `--uitest`, printed when the check finishes.
    pub reports: std::sync::Mutex<Vec<String>>,
}

impl AppState {
    pub fn new() -> Self {
        let log_path = logging::init(log::LevelFilter::Info)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let tools = ffmpeg::resolve_tools().map_err(|missing| {
            format!(
                "{} não encontrado no PATH. Instale o ffmpeg (https://www.gyan.dev/ffmpeg/builds/) e reabra.",
                missing.describe()
            )
        });

        let nvenc = match &tools {
            Ok(tools) => ffmpeg::detect_nvenc(&tools.ffmpeg),
            Err(_) => false,
        };
        log::info!("tools ok, nvenc={nvenc}");

        Self {
            tools,
            nvenc,
            cancel: Arc::new(AtomicBool::new(false)),
            log_path,
            reports: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn tools(&self) -> Result<Tools, String> {
        self.tools.clone()
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> AppInfo {
    let (ffmpeg, ffprobe) = match &state.tools {
        Ok(tools) => (
            tools.ffmpeg.to_string_lossy().into_owned(),
            tools.ffprobe.to_string_lossy().into_owned(),
        ),
        Err(_) => (String::new(), String::new()),
    };

    AppInfo {
        ffmpeg,
        ffprobe,
        nvenc: state.nvenc,
        log_path: state.log_path.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Media info shaped for the webview (camelCase, display size precomputed).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaDto {
    pub path: String,
    pub coded_width: i32,
    pub coded_height: i32,
    pub display_width: i32,
    pub display_height: i32,
    pub rotation: i32,
    pub fps: f64,
    pub duration: f64,
    pub video_codec: String,
    pub pixel_format: String,
    pub format_name: String,
    pub has_audio: bool,
    pub audio_codec: String,
    /// Every audio track, so the frontend can show and forward all of them.
    pub audio_streams: Vec<AudioStream>,
}

impl From<MediaInfo> for MediaDto {
    fn from(info: MediaInfo) -> Self {
        let display = info.display_size();
        Self {
            path: info.path,
            coded_width: info.coded_width,
            coded_height: info.coded_height,
            display_width: display.w,
            display_height: display.h,
            rotation: info.rotation,
            fps: info.fps,
            duration: info.duration,
            video_codec: info.video_codec,
            pixel_format: info.pixel_format,
            format_name: info.format_name,
            has_audio: info.has_audio,
            audio_codec: info.audio_codec,
            audio_streams: info.audio_streams,
        }
    }
}

#[tauri::command]
pub fn probe(state: State<'_, AppState>, path: String) -> Result<MediaDto, String> {
    let tools = state.tools()?;
    if !ffprobe::is_supported(&path) {
        return Err(format!("Extensão não suportada: {path}"));
    }
    log::info!("probe {path}");
    let info = ffprobe::probe(&tools.ffprobe, &path)?;
    log::info!(
        "probe ok: {}x{} rot={} fps={:.3} dur={:.3} codec={} audio={}",
        info.display_width(),
        info.display_height(),
        info.rotation,
        info.fps,
        info.duration,
        info.video_codec,
        info.has_audio
    );
    Ok(info.into())
}

/// Whether faster-whisper is usable, and where it was found.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WhisperStatus {
    pub available: bool,
    pub detail: String,
    pub model: String,
    pub language: String,
}

#[tauri::command]
pub fn whisper_status() -> WhisperStatus {
    match whisper::detect() {
        Ok(setup) => WhisperStatus {
            available: true,
            detail: setup.python.to_string_lossy().into_owned(),
            model: setup.model,
            language: setup.language,
        },
        Err(err) => WhisperStatus {
            available: false,
            detail: err,
            model: String::new(),
            language: String::new(),
        },
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptResult {
    pub srt: String,
    pub ass: String,
    /// The ASS body itself, so the webview can preview exactly what will be burned.
    pub ass_text: String,
    pub words: usize,
    pub language: String,
}

/// Transcribes the selection and writes `<stem>_clip<suffix>.srt` and `.ass` next to the source.
///
/// `suffix` keeps one pair of files per area (`_area2`, `_area3`), so a multi-area export can burn
/// the right captions into each segment.
#[tauri::command]
// One flat argument list is what the webview sends; a struct would only rename the same fields.
#[allow(clippy::too_many_arguments)]
pub fn transcribe(
    state: State<'_, AppState>,
    path: String,
    start: f64,
    end: f64,
    output_width: i32,
    output_height: i32,
    suffix: Option<String>,
    // Fraction of the height where the caption block sits; `None` uses the layout default.
    caption_y: Option<f64>,
) -> Result<TranscriptResult, String> {
    let tools = state.tools()?;
    let setup = whisper::detect()?;
    let source = std::path::Path::new(&path);

    // Whisper wants mono 16 kHz; extracting first also keeps the model off the video demuxer.
    let dir = std::env::temp_dir().join(format!("clipcrop-audio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let wav = dir.join("audio.wav");

    let mut cmd = std::process::Command::new(&tools.ffmpeg);
    cmd.args([
        "-y",
        "-hide_banner",
        "-v",
        "error",
        "-nostdin",
        "-ss",
        &format!("{start:.3}"),
        "-to",
        &format!("{end:.3}"),
        "-i",
        &path,
        "-vn",
        "-ac",
        "1",
        "-ar",
        "16000",
        "-c:a",
        "pcm_s16le",
        &wav.to_string_lossy(),
    ])
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::piped());

    let output = job::spawn(&mut cmd)
        .map_err(|e| format!("could not run ffmpeg: {e}"))?
        .wait_with_output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let _ = std::fs::remove_dir_all(&dir);
        let detail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("")
            .to_string();
        log::error!("transcribe: audio extraction failed for {path}: {detail}");
        return Err(format!("extração do áudio falhou: {detail}"));
    }

    log::info!(
        "transcribing {path} [{start:.3}, {end:.3}] with {}",
        setup.model
    );
    let transcript = whisper::transcribe(&setup, &wav, false);
    let _ = std::fs::remove_dir_all(&dir);
    let transcript = match transcript {
        Ok(transcript) => transcript,
        Err(err) => {
            log::error!("transcribe: whisper failed for {path} [{start:.3}, {end:.3}]: {err}");
            return Err(err);
        }
    };

    if transcript.is_empty() {
        log::warn!("transcribe: no speech in {path} [{start:.3}, {end:.3}]");
        return Err("nenhuma fala detectada no trecho".into());
    }

    // Subtitles live beside the clip the export will produce.
    let stem = source
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());
    let suffix = suffix.unwrap_or_default();
    let clip = source.with_file_name(format!("{stem}_clip{suffix}.mp4"));
    let size = SizeI::new(output_width.max(2), output_height.max(2));
    let (srt, ass) = whisper::write_subtitles(&transcript, &clip, size, caption_y)?;

    log::info!(
        "transcript: {} words, language {}",
        transcript.words.len(),
        transcript.language
    );

    Ok(TranscriptResult {
        srt: srt.to_string_lossy().into_owned(),
        ass: ass.to_string_lossy().into_owned(),
        ass_text: std::fs::read_to_string(&ass).unwrap_or_default(),
        words: transcript.words.len(),
        language: transcript.language,
    })
}

/// What the preview should play after asking for a primary audio track.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewAudio {
    /// File the webview must play: the remux, or the original when nothing was needed.
    pub path: String,
    /// True when `path` is a new file with the chosen track first.
    pub remuxed: bool,
    /// Why the remux was skipped or failed; empty when it was unnecessary or worked.
    pub detail: String,
}

/// Remuxes the source with `primary_audio` first, so the preview plays the track the export will.
///
/// The video stream is copied, never re-encoded. Audio is copied when every track is already AAC
/// and re-encoded otherwise, which is the same rule the export follows.
#[tauri::command]
pub fn preview_audio(
    state: State<'_, AppState>,
    path: String,
    primary_audio: u32,
) -> Result<PreviewAudio, String> {
    let tools = state.tools()?;
    let info = ffprobe::probe(&tools.ffprobe, &path)?;

    // A single track, or the chosen one is already first: the original file is correct.
    if !preview::needs_remux(&info.audio_streams, primary_audio) {
        return Ok(PreviewAudio {
            path,
            remuxed: false,
            detail: String::new(),
        });
    }

    let dir = std::env::temp_dir().join("clipcrop-preview");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    clean_old_previews(&dir);
    // A fresh name every time: WebView2 keeps the previous file open, so overwriting it would fail
    // on Windows. The old files stay in %TEMP% and are cleaned by the system.
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out = dir.join(format!("preview-{}-{stamp}.mp4", std::process::id()));

    if let Err(detail) = preview::remux(&tools, &path, &info.audio_streams, primary_audio, &out) {
        log::warn!("preview remux failed: {detail}");
        return Ok(PreviewAudio {
            path,
            remuxed: false,
            detail,
        });
    }

    log::info!("preview remux -> {}", out.display());
    Ok(PreviewAudio {
        path: out.to_string_lossy().into_owned(),
        remuxed: true,
        detail: String::new(),
    })
}

/// Writes the sidecar project (`<video>.clipcrop.json`) atomically.
#[tauri::command]
pub fn save_project(source: String, data: String) -> Result<String, String> {
    let path = project::save(std::path::Path::new(&source), &data)?;
    log::info!("project saved -> {} ({} bytes)", path.display(), data.len());
    Ok(path.to_string_lossy().into_owned())
}

/// Reads the sidecar project, or `None` when the video has never been edited.
#[tauri::command]
pub fn load_project(source: String) -> Result<Option<String>, String> {
    let path = project::path_for(std::path::Path::new(&source));
    let text = project::load(std::path::Path::new(&source))?;
    match &text {
        Some(text) => log::info!(
            "project loaded <- {} ({} bytes)",
            path.display(),
            text.len()
        ),
        None => log::info!("project missing: {}", path.display()),
    }
    Ok(text)
}

/// Reads a small UTF-8 text file (the ASS behind a restored caption).
#[tauri::command]
pub fn read_text(path: String) -> Result<String, String> {
    std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))
}

/// Moves the caption block in an existing ASS to `caption_y` (fraction of the height).
///
/// The user drags the caption band on the preview after transcribing; re-running whisper for a
/// position change would be absurd, so the `\pos` lines are rewritten in place.
#[tauri::command]
pub fn set_caption_y(path: String, caption_y: f64) -> Result<String, String> {
    let ass = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let (moved, count) = whisper::move_captions(&ass, caption_y);
    std::fs::write(&path, &moved).map_err(|e| format!("{path}: {e}"))?;
    log::info!("caption anchor {caption_y:.3} -> {path} ({count} lines)");
    Ok(moved)
}

/// Removes the sidecar project, so the next open starts from the default area.
#[tauri::command]
pub fn delete_project(source: String) -> Result<(), String> {
    let path = project::path_for(std::path::Path::new(&source));
    match std::fs::remove_file(&path) {
        Ok(()) => {
            log::info!("project deleted: {}", path.display());
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("could not delete {}: {err}", path.display())),
    }
}

/// Opens Explorer with the log file selected, so a bug report can attach it.
#[tauri::command]
pub fn open_log(state: State<'_, AppState>) -> Result<(), String> {
    if state.log_path.is_empty() {
        return Err("o log não foi iniciado".into());
    }
    log::info!("opening log {}", state.log_path);
    // Explorer is long-lived and must not join the kill-on-close job.
    std::process::Command::new("explorer")
        .arg(format!("/select,{}", state.log_path))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("não foi possível abrir o Explorador: {e}"))
}

/// One line from the webview, so a frontend failure reaches the same log as ffmpeg.
#[tauri::command]
pub fn log_frontend(level: String, message: String) {
    match level.as_str() {
        "error" => log::error!("frontend: {message}"),
        "warn" => log::warn!("frontend: {message}"),
        _ => log::info!("frontend: {message}"),
    }
}

/// What the stage should play while a slow source is still opening.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSource {
    /// File the webview must load: the original, or a cached faststart remux.
    pub path: String,
    pub remuxed: bool,
    pub detail: String,
}

/// Deletes preview files older than a week, so the temp folder cannot grow forever.
fn clean_old_previews(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let Some(cutoff) =
        std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(7 * 24 * 3600))
    else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .is_some_and(|m| m < cutoff);
        if stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Container extensions WebView2 cannot stream directly.
const REMUX_EXTENSIONS: [&str; 3] = ["mkv", "avi", "ts"];

/// Remuxes a container the webview cannot read (MKV/AVI/TS) into a cached faststart MP4.
///
/// MP4/MOV/WebM are returned untouched: the asset protocol answers range requests, so the browser
/// reads the header it needs without copying the whole file.
#[tauri::command]
pub fn prepare_preview(state: State<'_, AppState>, path: String) -> Result<PreviewSource, String> {
    let ext = std::path::Path::new(&path)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if !REMUX_EXTENSIONS.contains(&ext.as_str()) {
        return Ok(PreviewSource {
            path,
            remuxed: false,
            detail: String::new(),
        });
    }

    let tools = state.tools()?;
    let dir = std::env::temp_dir().join("clipcrop-preview");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    clean_old_previews(&dir);
    let out = dir.join(format!("source-{}.mp4", cache_key(&path)));
    if out.exists() {
        log::info!("preview cache hit: {}", out.display());
        return Ok(PreviewSource {
            path: out.to_string_lossy().into_owned(),
            remuxed: true,
            detail: String::new(),
        });
    }

    let part = out.with_file_name(format!(
        "{}.part",
        out.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-nostdin".into(),
        "-i".into(),
        path.clone(),
        "-map".into(),
        "0:v:0".into(),
        "-map".into(),
        "0:a?".into(),
        "-c".into(),
        "copy".into(),
        "-movflags".into(),
        "+faststart".into(),
        // The part file has no .mp4 extension, so name the muxer explicitly.
        "-f".into(),
        "mp4".into(),
        part.to_string_lossy().into_owned(),
    ];

    let mut cmd = std::process::Command::new(&tools.ffmpeg);
    cmd.args(&args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let output = job::spawn(&mut cmd)
        .map_err(|e| format!("could not run ffmpeg: {e}"))?
        .wait_with_output()
        .map_err(|e| e.to_string())?;

    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr)
            .lines()
            .last()
            .unwrap_or("")
            .to_string();
        let _ = std::fs::remove_file(&part);
        log::warn!("preview remux failed for {path}: {detail}");
        return Ok(PreviewSource {
            path,
            remuxed: false,
            detail,
        });
    }

    std::fs::rename(&part, &out).map_err(|e| e.to_string())?;
    log::info!("preview remux -> {}", out.display());
    Ok(PreviewSource {
        path: out.to_string_lossy().into_owned(),
        remuxed: true,
        detail: String::new(),
    })
}

/// Cache key from path, size and mtime: a re-encoded file gets a new key instead of a stale remux.
fn cache_key(path: &str) -> String {
    let meta = std::fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in format!("{path}|{size}|{mtime}").bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Writes a poster frame (720p PNG) so the stage shows a picture while a slow video opens.
#[tauri::command]
pub fn poster(state: State<'_, AppState>, path: String, seconds: f64) -> Result<String, String> {
    let tools = state.tools()?;
    let png = ffmpeg::grab_frame(&tools.ffmpeg, &path, seconds)?;
    let dir = std::env::temp_dir().join("clipcrop-preview");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    clean_old_previews(&dir);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let out = dir.join(format!("poster-{}-{stamp}.png", std::process::id()));
    std::fs::write(&out, png).map_err(|e| e.to_string())?;
    log::info!("poster -> {}", out.display());
    Ok(out.to_string_lossy().into_owned())
}

/// Payload the frontend sends to start an export.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportPayload {
    pub source: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub crop: RectI,
    pub display_width: i32,
    pub display_height: i32,
    pub rotation: i32,
    /// Every audio track of the source (from `probe`); all of them are kept.
    #[serde(default)]
    pub audio_streams: Vec<AudioStream>,
    /// "none", "embed" or "burn".
    #[serde(default)]
    pub subtitle_mode: Option<String>,
    #[serde(default)]
    pub subtitle_file: Option<String>,
    #[serde(default)]
    pub subtitle_language: Option<String>,
    /// "mp4" (default) or "gif".
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub gif_fps: Option<u32>,
    #[serde(default)]
    pub gif_max_width: Option<i32>,
    /// Source index of the audio track that must come out first.
    #[serde(default)]
    pub primary_audio: Option<u32>,
    /// Areas to concatenate, in output order. One or none keeps the single-selection path.
    #[serde(default)]
    pub segments: Vec<SegmentPayload>,
    /// Region copied over the composition, in display pixels (source) and canvas pixels (dest).
    #[serde(default)]
    pub overlay: Option<export_job::OverlaySpec>,
    /// "black" (default) or "blur": what fills the margin when the crop leaves the picture.
    #[serde(default)]
    pub background: Option<String>,
}

/// One area of a multi-area export.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentPayload {
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub crop: RectI,
    /// ASS file burned into this segment.
    #[serde(default)]
    pub subtitle_file: Option<String>,
}

#[derive(Clone, Serialize)]
struct ProgressEvent {
    percent: f32,
    seconds: f64,
    speed: f64,
}

#[derive(Clone, Serialize)]
struct DoneEvent {
    ok: bool,
    cancelled: bool,
    path: String,
    error: String,
    used_cpu: bool,
}

/// Starts the export in a background thread and returns the destination path immediately.
#[tauri::command]
pub fn start_export(
    app: AppHandle,
    state: State<'_, AppState>,
    payload: ExportPayload,
) -> Result<String, String> {
    let tools = state.tools()?;
    let cancel = Arc::new(AtomicBool::new(false));
    state.cancel.store(false, Ordering::Relaxed);

    // The command holds `State`, so clone what the thread needs.
    let cancel_for_thread = Arc::clone(&cancel);
    let cancel_slot = Arc::clone(&state.cancel);
    let nvenc = state.nvenc;

    let format = match payload.format.as_deref() {
        Some("gif") => OutputFormat::Gif,
        _ => OutputFormat::Mp4,
    };

    let destination = export_job::next_free_destination_for(
        std::path::Path::new(&payload.source),
        format.extension(),
    )?;
    let part = export_job::part_path(&destination);

    let segments: Vec<export_job::Segment> = payload
        .segments
        .iter()
        .map(|s| export_job::Segment {
            start_seconds: s.start_seconds,
            end_seconds: s.end_seconds,
            crop: s.crop,
            subtitle_file: s.subtitle_file.clone(),
        })
        .collect();

    // The output size comes from the first area; every other one is fitted to it.
    let output_crop = segments.first().map(|s| s.crop).unwrap_or(payload.crop);

    let mut request = ExportRequest {
        source: payload.source.clone(),
        start_seconds: payload.start_seconds,
        end_seconds: payload.end_seconds,
        crop: payload.crop,
        display_size: SizeI::new(payload.display_width, payload.display_height),
        output_size: cm::output_size(0, 0, output_crop),
        rotation: payload.rotation,
        audio_streams: payload.audio_streams.clone(),
        // GIF has no GPU path and no audio.
        force_x264: !nvenc || format == OutputFormat::Gif,
        format,
        gif_fps: payload.gif_fps.unwrap_or(export_job::GIF_FPS),
        gif_max_width: payload.gif_max_width.unwrap_or(export_job::GIF_MAX_WIDTH),
        subtitle_mode: match payload.subtitle_mode.as_deref() {
            Some("embed") => SubtitleMode::Embed,
            Some("burn") => SubtitleMode::Burn,
            _ => SubtitleMode::None,
        },
        subtitle_file: payload.subtitle_file.clone(),
        subtitle_language: payload.subtitle_language.clone().unwrap_or_default(),
        primary_audio: payload.primary_audio,
        segments,
        background: match payload.background.as_deref() {
            Some("blur") => export_job::BackgroundMode::Blur,
            _ => export_job::BackgroundMode::Black,
        },
        overlay: payload.overlay,
        audio_gain_db: 0.0,
    };

    log::info!(
        "export start {:?} {:.3}..{:.3} crop={}x{}@ {},{} out={}x{} audio_tracks={} -> {}",
        request.format,
        request.start_seconds,
        request.end_seconds,
        request.crop.w,
        request.crop.h,
        request.crop.x,
        request.crop.y,
        request.output_size.w,
        request.output_size.h,
        request.audio_streams.len(),
        destination.display()
    );

    let selection = request.duration().max(0.001);
    let destination_for_thread = destination.clone();
    let part_for_thread = part.clone();

    std::thread::spawn(move || {
        // Mirror the request's cancel flag into the shared slot so `cancel_export` can reach it.
        let watch = {
            let cancel_slot = Arc::clone(&cancel_slot);
            let cancel_for_thread = Arc::clone(&cancel_for_thread);
            std::thread::spawn(move || {
                while !cancel_for_thread.load(Ordering::Relaxed) {
                    if cancel_slot.load(Ordering::Relaxed) {
                        cancel_for_thread.store(true, Ordering::Relaxed);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            })
        };

        // Constant gain from the selection's loudness: one audio-only pass, then the whole clip is
        // raised (or lowered) by that fixed amount. Never rides the level mid-clip.
        request.audio_gain_db = export_job::measure_gain_db(&tools.ffmpeg, &request);
        log::info!(
            "audio loudness: gain {:+.2} dB -> target {:.1} LUFS",
            request.audio_gain_db,
            export_job::TARGET_LUFS
        );

        let mut last_percent = 0.0f32;
        let run = |request: &ExportRequest| {
            let args = export_job::build_args(request, &part_for_thread.to_string_lossy());
            let app = app.clone();
            let mut on_progress = move |p: ffmpeg::Progress| {
                let mut percent = ((p.seconds / selection) * 100.0).clamp(0.0, 100.0) as f32;
                // A retried run starts again at zero, so the bar must not jump back to 0%.
                if percent + 0.5 < last_percent {
                    percent = last_percent;
                }
                last_percent = percent;
                let _ = app.emit(
                    "export-progress",
                    ProgressEvent {
                        percent,
                        seconds: p.seconds,
                        speed: p.speed,
                    },
                );
            };
            ffmpeg::run_export(
                &tools.ffmpeg,
                &args,
                Arc::clone(&cancel_for_thread),
                &mut on_progress,
            )
        };

        let mut used_cpu = request.force_x264;
        let mut outcome = run(&request);

        if let Ok(result) = &outcome
            && !result.success
            && !result.cancelled
            && !request.force_x264
        {
            log::warn!(
                "nvenc failed ({}), retrying with libx264: {}",
                result.exit_code,
                result.stderr_tail.lines().next().unwrap_or("")
            );
            used_cpu = true;
            let retry = ExportRequest {
                force_x264: true,
                ..request.clone()
            };
            outcome = run(&retry);
        }

        let result = outcome.unwrap_or(ffmpeg::ExportOutcome {
            success: false,
            cancelled: false,
            exit_code: -1,
            stderr_tail: "ffmpeg could not be started".into(),
        });

        let done = if result.success {
            let _ = std::fs::rename(&part_for_thread, &destination_for_thread);
            log::info!("export ok -> {}", destination_for_thread.display());
            DoneEvent {
                ok: true,
                cancelled: false,
                path: destination_for_thread.to_string_lossy().into_owned(),
                error: String::new(),
                used_cpu,
            }
        } else {
            let _ = std::fs::remove_file(&part_for_thread);
            let error = result.stderr_tail.lines().next().unwrap_or("").to_string();
            log::error!(
                "export failed: cancelled={} exit={} {error}",
                result.cancelled,
                result.exit_code
            );
            DoneEvent {
                ok: false,
                cancelled: result.cancelled,
                path: String::new(),
                error,
                used_cpu,
            }
        };

        let _ = app.emit("export-done", done);
        cancel_for_thread.store(true, Ordering::Relaxed);
        let _ = watch.join();
    });

    Ok(destination.to_string_lossy().into_owned())
}

#[tauri::command]
pub fn cancel_export(state: State<'_, AppState>) {
    log::info!("cancel requested");
    state.cancel.store(true, Ordering::Relaxed);
}

#[tauri::command]
pub fn set_shell(enabled: bool) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy().into_owned();

    if enabled {
        shell::install(&exe, "Editar com ClipCrop", shell::DEFAULT_ROOT)?;
        log::info!("shell verb installed");
        Ok("Menu do botão direito ativado.".into())
    } else {
        shell::uninstall(shell::DEFAULT_ROOT)?;
        log::info!("shell verb removed");
        Ok("Menu do botão direito removido.".into())
    }
}

#[tauri::command]
pub fn shell_installed() -> bool {
    shell::is_installed(shell::DEFAULT_ROOT)
}

/// Collects one line of diagnostics from the webview (`--uitest`).
#[tauri::command]
pub fn report(state: State<'_, AppState>, msg: String) {
    log::info!("uitest: {msg}");
    if let Ok(mut reports) = state.reports.lock() {
        reports.push(msg);
    }
}

/// Ends a `--uitest` run: prints what the webview reported and exits.
#[tauri::command]
pub fn uitest_done(app: AppHandle, state: State<'_, AppState>, failed: bool) {
    let reports = state.reports.lock().map(|r| r.clone()).unwrap_or_default();

    println!("ClipCrop (Tauri) uitest");
    for line in &reports {
        println!("REPORT {line}");
    }
    println!("result: {}", if failed { "FAIL" } else { "PASS" });

    let alive = job::active_processes();
    println!("child processes alive at end: {alive}");

    let exit = if failed || alive > 0 { 1 } else { 0 };

    // A diagnostic run must terminate deterministically: ask Tauri to close, then make sure the
    // process really ends even if a webview child keeps the loop alive.
    app.exit(exit);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        std::process::exit(exit);
    });
}
