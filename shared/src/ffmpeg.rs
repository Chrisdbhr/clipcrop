//! ffmpeg supervision: tool discovery, NVENC probe, frame grabbing, cropdetect and export with
//! progress parsing and cancellation.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::crop_math::{RectI, SizeI, clamp};
use super::job;

/// Which required tool is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingTool {
    Both,
    Ffmpeg,
    Ffprobe,
}

impl MissingTool {
    pub fn describe(self) -> &'static str {
        match self {
            MissingTool::Both => "ffmpeg + ffprobe",
            MissingTool::Ffmpeg => "ffmpeg",
            MissingTool::Ffprobe => "ffprobe",
        }
    }
}

/// Resolved tool paths.
#[derive(Debug, Clone)]
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

/// Resolves ffmpeg and ffprobe from the process PATH.
pub fn resolve_tools() -> Result<Tools, MissingTool> {
    let path_var = std::env::var("PATH").unwrap_or_default();
    resolve_tools_in(&path_var)
}

/// Resolves the tools inside an explicit PATH value. Pure enough to unit-test.
pub fn resolve_tools_in(path_var: &str) -> Result<Tools, MissingTool> {
    let ffmpeg = resolve_tool("ffmpeg.exe", path_var);
    let ffprobe = resolve_tool("ffprobe.exe", path_var);

    match (ffmpeg, ffprobe) {
        (Some(ffmpeg), Some(ffprobe)) => Ok(Tools { ffmpeg, ffprobe }),
        (None, None) => Err(MissingTool::Both),
        (None, Some(_)) => Err(MissingTool::Ffmpeg),
        (Some(_), None) => Err(MissingTool::Ffprobe),
    }
}

/// Finds an executable by walking a PATH value.
pub fn resolve_tool(file_name: &str, path_var: &str) -> Option<PathBuf> {
    let direct = Path::new(file_name);
    if direct.is_absolute() && direct.exists() {
        return Some(direct.to_path_buf());
    }

    for raw in path_var.split(';') {
        let dir = raw.trim().trim_matches('"');
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join(file_name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// One parsed line of `-progress pipe:1` output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub seconds: f64,
    pub frame: u64,
    pub speed: f64,
}

/// Outcome of an export run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportOutcome {
    pub success: bool,
    pub cancelled: bool,
    pub exit_code: i32,
    pub stderr_tail: String,
}

/// Checks that the build lists h264_nvenc and that a tiny encode really works.
pub fn detect_nvenc(ffmpeg: &Path) -> bool {
    let Ok((ok, stdout, _)) = run_capture(ffmpeg, &["-hide_banner", "-encoders"]) else {
        return false;
    };
    if !ok || !stdout.contains("h264_nvenc") {
        return false;
    }

    matches!(
        run_capture(
            ffmpeg,
            &[
                "-hide_banner",
                "-v",
                "error",
                "-nostdin",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=256x144:r=30:d=0.2",
                "-frames:v",
                "2",
                "-pix_fmt",
                "yuv420p",
                "-c:v",
                "h264_nvenc",
                "-f",
                "null",
                "-",
            ],
        ),
        Ok((true, _, _))
    )
}

/// Arguments for grabbing a single preview frame as PNG on stdout.
pub fn frame_args(source: &str, seconds: f64, height: u32) -> Vec<String> {
    vec![
        "-v".into(),
        "error".into(),
        "-nostdin".into(),
        "-ss".into(),
        format!("{seconds:.3}"),
        "-i".into(),
        source.into(),
        "-frames:v".into(),
        "1".into(),
        "-vf".into(),
        format!("scale=-2:min({height}\\,'ih')"),
        "-f".into(),
        "image2pipe".into(),
        "-vcodec".into(),
        "png".into(),
        "-".into(),
    ]
}

/// Decodes one frame at the given timestamp, returning PNG bytes.
pub fn grab_frame(ffmpeg: &Path, source: &str, seconds: f64) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(frame_args(source, seconds, 720))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = job::spawn(&mut cmd).map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let mut png = Vec::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout
            .read_to_end(&mut png)
            .map_err(|e| format!("could not read frame: {e}"))?;
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() || png.is_empty() {
        return Err(format!(
            "ffmpeg could not decode a frame at {seconds:.3}s: {}",
            tail(&String::from_utf8_lossy(&output.stderr), 300)
        ));
    }
    Ok(png)
}

/// Arguments for the cropdetect pass.
pub fn autocrop_args(source: &str, seconds: f64, frames: u32) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-ss".into(),
        format!("{seconds:.3}"),
        "-i".into(),
        source.into(),
        "-frames:v".into(),
        frames.to_string(),
        "-vf".into(),
        "cropdetect=24:2:0".into(),
        "-f".into(),
        "null".into(),
        "-".into(),
    ]
}

/// Extracts the largest `crop=W:H:X:Y` occurrence from cropdetect output.
pub fn parse_cropdetect(stderr: &str) -> Option<RectI> {
    let mut best: Option<RectI> = None;
    let mut best_area = 0;

    for chunk in stderr.split("crop=").skip(1) {
        let digits: String = chunk
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == ':')
            .collect();
        let parts: Vec<&str> = digits.split(':').collect();
        if parts.len() != 4 {
            continue;
        }
        let nums: Option<Vec<i32>> = parts.iter().map(|p| p.parse::<i32>().ok()).collect();
        let Some(nums) = nums else { continue };
        let (w, h, x, y) = (nums[0], nums[1], nums[2], nums[3]);
        if w <= 0 || h <= 0 {
            continue;
        }
        let area = w * h;
        if area > best_area {
            best_area = area;
            best = Some(RectI::new(x, y, w, h));
        }
    }
    best
}

/// Runs cropdetect and returns the detected rectangle, clamped to the display size.
pub fn autocrop(ffmpeg: &Path, source: &str, seconds: f64, display: SizeI) -> Option<RectI> {
    let (_, _, stderr) = run_capture_owned(ffmpeg, autocrop_args(source, seconds, 30)).ok()?;
    parse_cropdetect(&stderr).map(|r| clamp(r, display))
}

/// Runs an export. `on_progress` is called from the calling thread; `cancel` aborts the child.
pub fn run_export(
    ffmpeg: &Path,
    args: &[String],
    cancel: Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<ExportOutcome, String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = job::spawn(&mut cmd).map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let log: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let stderr_thread = {
        let log = Arc::clone(&log);
        stderr.map(|pipe| {
            std::thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let mut log = log.lock().unwrap();
                    log.push_back(line);
                    while log.len() > 400 {
                        log.pop_front();
                    }
                }
            })
        })
    };

    let shared = Arc::new(Mutex::new(child));
    let done = Arc::new(AtomicBool::new(false));
    let watchdog = {
        let shared = Arc::clone(&shared);
        let cancel = Arc::clone(&cancel);
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            while !done.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    if let Ok(mut child) = shared.lock() {
                        let _ = child.kill();
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };

    let mut seconds: f64;
    let mut frame = 0u64;
    let mut speed = 0.0f64;

    if let Some(stdout) = stdout {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "out_time_us" => {
                    if let Ok(us) = value.parse::<i64>() {
                        seconds = us as f64 / 1_000_000.0;
                        on_progress(Progress {
                            seconds,
                            frame,
                            speed,
                        });
                    }
                }
                "frame" => {
                    if let Ok(v) = value.parse::<u64>() {
                        frame = v;
                    }
                }
                "speed" => {
                    speed = value.trim_end_matches('x').parse().unwrap_or(0.0);
                }
                _ => {}
            }
        }
    }

    let status = shared
        .lock()
        .map_err(|_| "ffmpeg process lock poisoned".to_string())?
        .wait()
        .map_err(|e| format!("ffmpeg wait failed: {e}"))?;

    done.store(true, Ordering::Relaxed);
    let _ = watchdog.join();
    if let Some(thread) = stderr_thread {
        let _ = thread.join();
    }

    let stderr_text = {
        let log = log.lock().unwrap();
        log.iter().cloned().collect::<Vec<_>>().join("\n")
    };

    let cancelled = cancel.load(Ordering::Relaxed);
    Ok(ExportOutcome {
        success: status.success() && !cancelled,
        cancelled,
        exit_code: status.code().unwrap_or(-1),
        stderr_tail: tail(&stderr_text, 1200),
    })
}

fn tail(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().skip(text.chars().count() - max).collect()
}

fn run_capture(exe: &Path, args: &[&str]) -> Result<(bool, String, String), String> {
    run_capture_owned(exe, args.iter().map(|s| s.to_string()).collect())
}

/// Runs ffmpeg to completion and returns its stderr, where measurement filters print their JSON.
pub fn capture_stderr(exe: &Path, args: &[String]) -> Result<String, String> {
    let (ok, _stdout, stderr) = run_capture_owned(exe, args.to_vec())?;
    if ok { Ok(stderr) } else { Err(stderr) }
}

fn run_capture_owned(exe: &Path, args: Vec<String>) -> Result<(bool, String, String), String> {
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let child =
        job::spawn(&mut cmd).map_err(|e| format!("could not run {}: {e}", exe.display()))?;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tools_are_reported_by_name() {
        assert_eq!(resolve_tools_in("").unwrap_err(), MissingTool::Both);
        assert_eq!(
            resolve_tools_in(r"C:\definitely\not\here").unwrap_err(),
            MissingTool::Both
        );
        assert_eq!(
            resolve_tools_in("").unwrap_err().describe(),
            "ffmpeg + ffprobe"
        );
    }

    #[test]
    fn resolve_tool_tolerates_quoted_and_empty_entries() {
        let dir = std::env::temp_dir().join(format!("clipcrop-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tool = dir.join("ffmpeg.exe");
        std::fs::write(&tool, b"").unwrap();

        let path_var = format!("\"{}\";;;", dir.display());
        assert_eq!(resolve_tool("ffmpeg.exe", &path_var), Some(tool));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn frame_args_seek_before_input_and_pipe_png() {
        let args = frame_args(r"C:\videos\clip with space.mp4", 12.25, 720);
        let line = args.join(" ");

        let ss = args.iter().position(|a| a == "-ss").unwrap();
        let i = args.iter().position(|a| a == "-i").unwrap();
        assert!(ss < i);
        assert!(line.contains("12.250"));
        assert!(line.contains("-vcodec png"));
        assert!(line.contains("scale=-2:min(720"));
        assert_eq!(args.last().unwrap(), "-");
    }

    #[test]
    fn autocrop_args_use_cropdetect() {
        let line = autocrop_args("clip.mp4", 3.0, 30).join(" ");
        assert!(line.contains("-vf cropdetect=24:2:0"));
        assert!(line.contains("-f null"));
    }

    #[test]
    fn cropdetect_output_yields_the_largest_rectangle() {
        let stderr = "[Parsed_cropdetect_0 @ 000] x1:1800 x2:1800 y1:900 y2:900 w:120 h:60 x:900 y:400\n\
                      [Parsed_cropdetect_0 @ 000] crop=120:60:900:400\n\
                      [Parsed_cropdetect_0 @ 000] crop=1520:880:200:100\n\
                      [Parsed_cropdetect_0 @ 000] crop=1518:878:202:102\n";

        assert_eq!(
            parse_cropdetect(stderr),
            Some(RectI::new(200, 100, 1520, 880))
        );
        assert_eq!(parse_cropdetect("nothing here"), None);
        assert_eq!(parse_cropdetect(""), None);
    }
}
