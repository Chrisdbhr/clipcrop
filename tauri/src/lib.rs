//! ClipCrop — Tauri build: window bootstrap plus headless diagnostics.
//!
//! Commands live in [`commands`]; the media work itself is in the shared `clipcrop-core` crate.

pub mod commands;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clipcrop_core::crop_math as cm;
use clipcrop_core::export_job::{self, ExportRequest, OutputFormat, SubtitleMode};
use clipcrop_core::ffmpeg;
use clipcrop_core::ffprobe;
use clipcrop_core::job;

pub use commands::{AppState, set_shell, shell_installed};

/// Keeps the Explorer verb pointing at the executable that is running now.
///
/// The registry stores the path that existed when the verb was installed, so a newer build — a
/// downloaded release or a fresh local build — would otherwise leave "Editar com ClipCrop"
/// launching the old copy. Never installs the verb: with nothing registered this is a no-op.
/// Returns the path that was replaced, if any.
pub fn repair_shell() -> Result<Option<String>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    clipcrop_core::shell::repair(&exe.to_string_lossy(), clipcrop_core::shell::DEFAULT_ROOT)
}

/// Builds and runs the app. `uitest` keeps the window hidden and drives the frontend self-check.
pub fn run(uitest: bool, startup: Option<String>) -> Result<(), String> {
    // A hidden self-check must never hang the caller: fail loudly after two minutes.
    if uitest {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(120));
            println!("result: FAIL (uitest timed out)");
            std::process::exit(1);
        });
    }

    let app = tauri::Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::probe,
            commands::start_export,
            commands::cancel_export,
            commands::set_shell,
            commands::shell_installed,
            commands::whisper_status,
            commands::transcribe,
            commands::preview_audio,
            commands::prepare_preview,
            commands::poster,
            commands::save_project,
            commands::load_project,
            commands::read_text,
            commands::set_caption_y,
            commands::delete_project,
            commands::open_log,
            commands::log_frontend,
            commands::report,
            commands::uitest_done,
        ])
        .setup(move |app| {
            let mut builder = tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::App("index.html".into()),
            )
            .title("ClipCrop")
            .inner_size(1180.0, 760.0)
            .min_inner_size(900.0, 620.0)
            .resizable(true)
            // The editor lives on one screen: start maximized so the timeline has room.
            .maximized(true)
            .visible(!uitest);

            // `initialization_script` runs before any page script, so the frontend can read these.
            if let Some(clip) = startup.clone() {
                builder = builder
                    .initialization_script(format!("window.__STARTUP__ = {};", json_string(&clip)));
            }
            if uitest {
                builder = builder.initialization_script("window.__UITEST__ = true;");
                log::info!("uitest window (hidden)");
            }

            let window = builder
                .build()
                .map_err(|e| format!("could not create the window: {e}"))?;
            // Measured, not assumed: a hidden window may ignore `maximized` on some builds.
            log::info!(
                "window built: maximized={} visible={}",
                window.is_maximized().unwrap_or(false),
                window.is_visible().unwrap_or(false)
            );
            Ok(())
        })
        .build(tauri::generate_context!())
        .map_err(|e| format!("ClipCrop failed to start: {e}"))?;

    app.run(|_, _| {});
    Ok(())
}

fn json_string(text: &str) -> String {
    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Headless diagnostic: tools, NVENC, probe and a real export. Never opens a window.
pub fn selftest(clip: Option<String>) -> i32 {
    println!("ClipCrop (Tauri) selftest");
    let state = AppState::new();

    let tools = match &state.tools {
        Ok(tools) => tools.clone(),
        Err(err) => {
            println!("FAIL {err}");
            println!("result: FAIL");
            return 2;
        }
    };

    println!("ffmpeg: {}", tools.ffmpeg.display());
    println!("ffprobe: {}", tools.ffprobe.display());
    println!("nvenc: {}", state.nvenc);
    println!("log: {}", state.log_path);

    let mut failed = false;

    if let Some(path) = clip {
        match ffprobe::probe(&tools.ffprobe, &path) {
            Ok(info) => {
                println!(
                    "probe: {}x{} rot={} fps={:.3} dur={:.3} codec={} audio={}",
                    info.display_width(),
                    info.display_height(),
                    info.rotation,
                    info.fps,
                    info.duration,
                    info.video_codec,
                    info.has_audio
                );

                // A real export proves the whole chain, not just the probe.
                let dir =
                    std::env::temp_dir().join(format!("clipcrop-selftest-{}", std::process::id()));
                let _ = std::fs::create_dir_all(&dir);
                let crop = cm::full_frame(info.display_size());
                let mut request = ExportRequest {
                    source: path.clone(),
                    start_seconds: 0.0,
                    end_seconds: info.duration.min(1.0),
                    crop,
                    display_size: info.display_size(),
                    output_size: cm::output_size(0, 0, crop),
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
                request.audio_gain_db = export_job::measure_gain_db(&tools.ffmpeg, &request);
                println!(
                    "audio: gain {:+.2} dB -> target {:.1} LUFS",
                    request.audio_gain_db,
                    export_job::TARGET_LUFS
                );
                let out = dir.join("selftest_clip.mp4");
                let args = export_job::build_args(&request, &out.to_string_lossy());
                let cancel = Arc::new(AtomicBool::new(false));
                match ffmpeg::run_export(&tools.ffmpeg, &args, cancel, &mut |_| {}) {
                    Ok(result) if result.success => {
                        let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                        println!("export: ok ({size} bytes)");
                    }
                    Ok(result) => {
                        println!(
                            "export: FAILED exit={} {}",
                            result.exit_code, result.stderr_tail
                        );
                        failed = true;
                    }
                    Err(err) => {
                        println!("export: FAILED {err}");
                        failed = true;
                    }
                }
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(err) => {
                println!("probe: FAILED {err}");
                failed = true;
            }
        }
    }

    let alive = job::active_processes();
    println!("child processes alive at end: {alive}");
    let ok = !failed && alive == 0;
    println!("result: {}", if ok { "PASS" } else { "FAIL" });
    if ok { 0 } else { 1 }
}

/// Writes the code-drawn icon as `icons/icon.ico` (build input for tauri-build).
pub fn write_icon(path: &str) -> i32 {
    let size = 256u32;
    let pixels = clipcrop_core::icon::icon_rgba(size);
    let ico = clipcrop_core::icon::to_ico(&pixels, size);
    match std::fs::write(path, &ico) {
        Ok(()) => {
            println!("wrote {path} ({} bytes)", ico.len());
            0
        }
        Err(err) => {
            eprintln!("could not write {path}: {err}");
            1
        }
    }
}
