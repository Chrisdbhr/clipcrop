//! Transcription with faster-whisper, and the subtitle files built from it.
//!
//! Detection is deliberately configuration-first: the app never guesses a machine path. It reads
//! `whisper.json` next to the executable (or in `%APPDATA%\ClipCrop`), then environment variables,
//! then falls back to whatever `python` is on PATH. The model is a name resolved by faster-whisper
//! itself, so a cached model is reused and a missing one is downloaded on first use.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::crop_math::SizeI;
use super::job;

/// One recognised word with its timing, in seconds relative to the clip start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// A full transcription.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Transcript {
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub words: Vec<Word>,
}

impl Transcript {
    /// True when there is nothing to write.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Plain text, one line per caption chunk.
    pub fn plain_text(&self) -> String {
        chunk_words(&self.words, 3, 0.5, 2.2)
            .iter()
            .map(|c| c.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Where faster-whisper lives and how to run it.
#[derive(Debug, Clone, PartialEq)]
pub struct WhisperSetup {
    pub python: PathBuf,
    pub model: String,
    pub language: String,
}

/// Optional overrides read from `whisper.json`.
#[derive(Debug, Default, Deserialize)]
struct WhisperConfig {
    python: Option<String>,
    model: Option<String>,
    language: Option<String>,
}

/// The Python program embedded in the binary and written to a temp file at run time.
pub const TRANSCRIBE_SCRIPT: &str = include_str!("whisper_transcribe.py");

/// Finds a usable faster-whisper installation.
///
/// Order: `whisper.json` (next to the exe, then `%APPDATA%\ClipCrop`), environment variables,
/// then `python`/`py` on PATH. Returns a readable reason when nothing works.
pub fn detect() -> Result<WhisperSetup, String> {
    let config = load_config();
    let mut reasons: Vec<String> = Vec::new();

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(path) = std::env::var("CLIPCROP_WHISPER_PYTHON")
        && !path.trim().is_empty()
    {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = config.python.as_ref().filter(|p| !p.trim().is_empty()) {
        candidates.push(PathBuf::from(path));
    }
    candidates.push(PathBuf::from("python"));
    candidates.push(PathBuf::from("py"));

    let model = std::env::var("CLIPCROP_WHISPER_MODEL")
        .ok()
        .filter(|m| !m.trim().is_empty())
        .or(config.model)
        .unwrap_or_else(|| "medium".to_string());

    let language = std::env::var("CLIPCROP_WHISPER_LANGUAGE")
        .ok()
        .filter(|l| !l.trim().is_empty())
        .or(config.language)
        .unwrap_or_else(|| "pt".to_string());

    for candidate in candidates {
        match has_faster_whisper(&candidate) {
            Ok(true) => {
                log::info!("faster-whisper found: {}", candidate.display());
                return Ok(WhisperSetup {
                    python: candidate,
                    model,
                    language,
                });
            }
            Ok(false) => reasons.push(format!(
                "{}: faster_whisper not importable",
                candidate.display()
            )),
            Err(err) => reasons.push(format!("{}: {err}", candidate.display())),
        }
    }

    Err(format!(
        "faster-whisper não encontrado. Instale com `pip install faster-whisper`, ou aponte o \
         interpretador em whisper.json (chave \"python\"). Tentativas: {}",
        reasons.join("; ")
    ))
}

/// Reads `whisper.json` from the executable folder, then from `%APPDATA%\ClipCrop`.
fn load_config() -> WhisperConfig {
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        paths.push(dir.join("whisper.json"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        paths.push(Path::new(&appdata).join("ClipCrop").join("whisper.json"));
    }

    for path in paths {
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<WhisperConfig>(&text) {
                Ok(config) => {
                    log::info!("whisper config: {}", path.display());
                    return config;
                }
                Err(err) => log::warn!("whisper config {} is invalid: {err}", path.display()),
            }
        }
    }
    WhisperConfig::default()
}

/// Runs `python -c "import faster_whisper"` to decide whether this interpreter can transcribe.
pub fn has_faster_whisper(python: &Path) -> Result<bool, String> {
    let mut cmd = Command::new(python);
    cmd.args(["-c", "import faster_whisper"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = job::spawn(&mut cmd).map_err(|e| e.to_string())?;
    let status = child.wait().map_err(|e| e.to_string())?;
    Ok(status.success())
}

/// Arguments for the embedded transcription script.
pub fn script_args(input: &Path, output: &Path, setup: &WhisperSetup, vad: bool) -> Vec<String> {
    let mut args = vec![
        "-u".to_string(),
        String::new(), // filled by the caller with the script path
        "--input".to_string(),
        input.to_string_lossy().into_owned(),
        "--output".to_string(),
        output.to_string_lossy().into_owned(),
        "--model".to_string(),
        setup.model.clone(),
        "--language".to_string(),
        setup.language.clone(),
    ];
    if vad {
        args.push("--vad".to_string());
    }
    args
}

/// Runs the transcription and parses the JSON it writes.
pub fn transcribe(setup: &WhisperSetup, input: &Path, vad: bool) -> Result<Transcript, String> {
    let dir = std::env::temp_dir().join(format!("clipcrop-whisper-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let script = dir.join("transcribe.py");
    std::fs::write(&script, TRANSCRIBE_SCRIPT).map_err(|e| e.to_string())?;
    let json = dir.join("transcript.json");

    let mut args = script_args(input, &json, setup, vad);
    args[1] = script.to_string_lossy().into_owned();

    log::info!(
        "whisper: {} {} (model {})",
        setup.python.display(),
        args.join(" "),
        setup.model
    );

    let mut cmd = Command::new(&setup.python);
    cmd.args(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let child = job::spawn(&mut cmd).map_err(|e| format!("could not run python: {e}"))?;
    let output = child
        .wait_with_output()
        .map_err(|e| format!("python failed: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!(
            "faster-whisper falhou: {}",
            stderr.lines().last().unwrap_or("sem saída")
        ));
    }

    let text = std::fs::read_to_string(&json).map_err(|e| format!("no transcript: {e}"))?;
    let transcript = parse_json(&text)?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(transcript)
}

/// Parses the JSON written by the embedded script.
pub fn parse_json(text: &str) -> Result<Transcript, String> {
    serde_json::from_str::<Transcript>(text).map_err(|e| format!("transcript json: {e}"))
}

// ---------------------------------------------------------------- caption chunks

/// A group of words shown at once.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// Groups words into captions of at most `max_words`, breaking on a pause or a long chunk.
pub fn chunk_words(words: &[Word], max_words: usize, max_gap: f64, max_seconds: f64) -> Vec<Chunk> {
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut current: Vec<&Word> = Vec::new();

    let flush = |current: &mut Vec<&Word>, chunks: &mut Vec<Chunk>| {
        if current.is_empty() {
            return;
        }
        let start = current[0].start;
        let end = current[current.len() - 1].end.max(start + 0.35);
        let text = current
            .iter()
            .map(|w| w.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        chunks.push(Chunk { start, end, text });
        current.clear();
    };

    for word in words {
        if let Some(previous) = current.last() {
            let gap = word.start - previous.end;
            let span = word.end - current[0].start;
            if gap > max_gap || span > max_seconds || current.len() >= max_words {
                flush(&mut current, &mut chunks);
            }
        }
        current.push(word);
    }
    flush(&mut current, &mut chunks);
    chunks
}

// ---------------------------------------------------------------- SRT

fn srt_time(seconds: f64) -> String {
    let total = (seconds.max(0.0) * 1000.0).round() as u64;
    let ms = total % 1000;
    let s = (total / 1000) % 60;
    let m = (total / 60_000) % 60;
    let h = total / 3_600_000;
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// Builds a SubRip file. Lines are capped at 8 words so the embedded track stays readable.
pub fn build_srt(transcript: &Transcript) -> String {
    let chunks = chunk_words(&transcript.words, 8, 0.8, 4.0);
    let mut out = String::new();
    for (index, chunk) in chunks.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            index + 1,
            srt_time(chunk.start),
            srt_time(chunk.end),
            chunk.text
        ));
    }
    out
}

// ---------------------------------------------------------------- ASS

fn ass_time(seconds: f64) -> String {
    let total = (seconds.max(0.0) * 100.0).round() as u64;
    let cs = total % 100;
    let s = (total / 100) % 60;
    let m = (total / 6000) % 60;
    let h = total / 360_000;
    format!("{h}:{m:02}:{s:02}.{cs:02}")
}

/// Where and how big the captions are drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptionLayout {
    pub font_size: i32,
    pub centre_y: i32,
    pub margin_x: i32,
    /// True for anything narrower than 16:9: the short-form style (centred, 3 words).
    pub short_form: bool,
}

/// Aspect ratio from which a video counts as "wide": 16:9.
pub const WIDE_ASPECT: f64 = 16.0 / 9.0;

/// Caption geometry for an output size.
///
/// Only **16:9 or wider** gets a conventional lower third. Everything narrower — 4:3, square,
/// vertical — follows the short-form style: the block sits a little below the centre (58% of the
/// height), which is where TikTok and Reels put it and where the eye is already looking. A 4:3
/// frame with captions at 90% would sit on the very edge of the picture.
pub fn caption_layout(size: SizeI) -> CaptionLayout {
    let aspect = if size.h > 0 {
        size.w as f64 / size.h as f64
    } else {
        0.0
    };
    let short_form = aspect < WIDE_ASPECT - 1e-6;
    if short_form {
        CaptionLayout {
            font_size: ((size.h as f64 * 0.040).round() as i32).max(24),
            centre_y: (size.h as f64 * 0.58).round() as i32,
            margin_x: (size.w as f64 * 0.08).round() as i32,
            short_form,
        }
    } else {
        CaptionLayout {
            font_size: ((size.h as f64 * 0.045).round() as i32).max(20),
            centre_y: (size.h as f64 * 0.90).round() as i32,
            margin_x: (size.w as f64 * 0.05).round() as i32,
            short_form,
        }
    }
}

fn ass_escape(text: &str) -> String {
    text.replace('\\', "")
        .replace('{', "(")
        .replace('}', ")")
        .replace(['\n', '\r'], " ")
}

/// Builds an Advanced SubStation Alpha file with short caption chunks.
///
/// Every caption holds at most **3 words**, on any aspect: a sentence is fragmented into
/// three-word bursts, which is what short-form editing looks like and what keeps a long line from
/// covering the picture. A pause or a long chunk also ends one early.
///
/// `anchor_y` is a fraction of the height (0..1) where the block sits; `None` uses the default for
/// the aspect. The user can drag the caption band on the preview, and that value lands here.
pub fn build_ass(transcript: &Transcript, size: SizeI, anchor_y: Option<f64>) -> String {
    let layout = caption_layout(size);
    let centre_y = anchor_y
        .map(|y| (size.h.max(2) as f64 * y.clamp(0.05, 0.95)).round() as i32)
        .unwrap_or(layout.centre_y);
    let chunks = chunk_words(&transcript.words, 3, 0.5, 2.2);

    let mut out = String::new();
    out.push_str("[Script Info]\n");
    out.push_str("ScriptType: v4.00+\n");
    out.push_str(&format!("PlayResX: {}\n", size.w.max(2)));
    out.push_str(&format!("PlayResY: {}\n", size.h.max(2)));
    out.push_str("WrapStyle: 2\n");
    out.push_str("ScaledBorderAndShadow: yes\n\n");

    out.push_str("[V4+ Styles]\n");
    out.push_str(
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, \
         BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, \
         BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
    );
    out.push_str(&format!(
        "Style: ClipCrop,Arial,{},&H00FFFFFF,&H00FFFFFF,&H00000000,&H80000000,-1,0,0,0,100,100,0,0,1,{},0,5,{},{},0,1\n\n",
        layout.font_size,
        (layout.font_size as f64 * 0.07).round().max(2.0) as i32,
        layout.margin_x,
        layout.margin_x
    ));

    out.push_str("[Events]\n");
    out.push_str(
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for chunk in chunks {
        out.push_str(&format!(
            "Dialogue: 0,{},{},ClipCrop,,0,0,0,,{{\\pos({},{})}}{}\n",
            ass_time(chunk.start),
            ass_time(chunk.end),
            size.w / 2,
            centre_y,
            ass_escape(&chunk.text)
        ));
    }
    out
}

/// Writes `<stem>.srt` and `<stem>.ass` next to the given video and returns both paths.
pub fn write_subtitles(
    transcript: &Transcript,
    video: &Path,
    size: SizeI,
    anchor_y: Option<f64>,
) -> Result<(PathBuf, PathBuf), String> {
    let srt = video.with_extension("srt");
    let ass = video.with_extension("ass");
    std::fs::write(&srt, build_srt(transcript)).map_err(|e| e.to_string())?;
    std::fs::write(&ass, build_ass(transcript, size, anchor_y)).map_err(|e| e.to_string())?;
    Ok((srt, ass))
}

/// Moves every caption in an existing ASS to `anchor_y` (a fraction of PlayResY).
///
/// The transcript is not kept around, so a drag after transcribing rewrites the `\pos` lines
/// instead of re-running whisper. Returns how many lines moved.
pub fn move_captions(ass_text: &str, anchor_y: f64) -> (String, usize) {
    let play_res_y = ass_text
        .lines()
        .find_map(|line| line.strip_prefix("PlayResY:"))
        .and_then(|v| v.trim().parse::<f64>().ok())
        .unwrap_or(1080.0);
    let y = (play_res_y * anchor_y.clamp(0.05, 0.95)).round() as i32;

    let mut moved = 0usize;
    let mut out = String::with_capacity(ass_text.len());
    for line in ass_text.lines() {
        // `{\pos(x,y)}` is the only override we write; keep x, replace y.
        if let Some(pos) = line.find("\\pos(")
            && let Some(close) = line[pos..].find(')')
            && let Some((x, _)) = line[pos + 5..pos + close].split_once(',')
        {
            out.push_str(&line[..pos + 5]);
            out.push_str(&format!("{x},{y}"));
            out.push_str(&line[pos + close..]);
            out.push('\n');
            moved += 1;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(start: f64, end: f64, text: &str) -> Word {
        Word {
            start,
            end,
            text: text.into(),
        }
    }

    fn transcript() -> Transcript {
        Transcript {
            language: "pt".into(),
            words: vec![
                word(0.0, 0.3, "olá"),
                word(0.3, 0.6, "pessoal"),
                word(0.6, 0.9, "hoje"),
                word(0.9, 1.2, "vamos"),
                word(1.2, 1.5, "ver"),
                // 1.0 s pause: a new caption must start here
                word(2.5, 2.8, "isso"),
                word(2.8, 3.1, "funciona"),
            ],
        }
    }

    #[test]
    fn chunks_respect_the_word_limit() {
        let chunks = chunk_words(&transcript().words, 3, 0.5, 2.2);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].text, "olá pessoal hoje");
        assert_eq!(chunks[1].text, "vamos ver");
        assert_eq!(chunks[2].text, "isso funciona");
    }

    #[test]
    fn chunks_break_on_a_pause() {
        let chunks = chunk_words(&transcript().words, 8, 0.5, 10.0);
        assert_eq!(chunks.len(), 2, "the 1 s gap must split the caption");
        assert_eq!(chunks[0].text, "olá pessoal hoje vamos ver");
        assert_eq!(chunks[1].text, "isso funciona");
    }

    #[test]
    fn chunks_break_on_duration() {
        let words: Vec<Word> = (0..10)
            .map(|i| word(i as f64 * 0.4, i as f64 * 0.4 + 0.35, "palavra"))
            .collect();
        let chunks = chunk_words(&words, 10, 0.5, 1.0);
        assert!(
            chunks.len() >= 4,
            "long chunks must be split: {}",
            chunks.len()
        );
        for chunk in &chunks {
            assert!(
                chunk.end - chunk.start <= 1.5,
                "chunk too long: {:?}",
                chunk
            );
        }
    }

    #[test]
    fn chunks_never_produce_empty_text() {
        let words = vec![word(0.0, 0.2, "  "), word(0.2, 0.4, "")];
        let chunks = chunk_words(&words, 3, 0.5, 2.0);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, "");
    }

    #[test]
    fn srt_has_sequential_cues_and_valid_timestamps() {
        let srt = build_srt(&transcript());
        assert!(srt.starts_with("1\n00:00:00,000 --> "));
        assert!(srt.contains("\n2\n"));
        assert!(srt.contains("olá pessoal hoje vamos ver"));
        assert!(srt.ends_with("\n\n"));
    }

    #[test]
    fn srt_time_formats_hours_correctly() {
        assert_eq!(srt_time(0.0), "00:00:00,000");
        assert_eq!(srt_time(61.5), "00:01:01,500");
        assert_eq!(srt_time(3661.25), "01:01:01,250");
    }

    #[test]
    fn ass_time_uses_centiseconds() {
        assert_eq!(ass_time(0.0), "0:00:00.00");
        assert_eq!(ass_time(61.5), "0:01:01.50");
        assert_eq!(ass_time(3661.25), "1:01:01.25");
    }

    #[test]
    fn vertical_captions_sit_just_below_the_centre() {
        let layout = caption_layout(SizeI::new(1080, 1920));
        assert!(layout.short_form);
        // 58% of 1920 = 1114, a little below the centre and above the 484 px bottom dead zone.
        assert_eq!(layout.centre_y, 1114);
        assert!(layout.centre_y < 1920 - 484, "must clear the bottom UI");
        assert!(layout.centre_y > 130, "must clear the top bar");
        assert_eq!(layout.margin_x, 86);
        assert_eq!(layout.font_size, 77);
    }

    #[test]
    fn square_video_uses_the_same_short_form_layout() {
        let layout = caption_layout(SizeI::new(1080, 1080));
        assert!(layout.short_form, "a square frame is not wide");
        assert_eq!(layout.centre_y, 626);
        assert_eq!(layout.margin_x, 86);
        assert_eq!(layout.font_size, 43);
    }

    #[test]
    fn four_by_three_is_short_form_too() {
        // 4:3 is narrower than 16:9: captions belong near the centre, not on the bottom edge.
        let layout = caption_layout(SizeI::new(1440, 1080));
        assert!(layout.short_form);
        assert_eq!(layout.centre_y, 626);
    }

    #[test]
    fn horizontal_captions_use_a_lower_third() {
        let layout = caption_layout(SizeI::new(1920, 1080));
        assert!(!layout.short_form);
        assert_eq!(layout.centre_y, 972);
        assert_eq!(layout.font_size, 49);
    }

    #[test]
    fn vertical_ass_uses_three_words_per_caption() {
        let ass = build_ass(&transcript(), SizeI::new(1080, 1920), None);
        assert!(ass.contains("PlayResX: 1080"));
        assert!(ass.contains("PlayResY: 1920"));
        assert!(ass.contains("{\\pos(540,1114)}olá pessoal hoje"));
        assert!(ass.contains("{\\pos(540,1114)}vamos ver"));
        assert!(ass.contains("{\\pos(540,1114)}isso funciona"));
        assert!(
            !ass.contains("olá pessoal hoje vamos"),
            "must not exceed 3 words"
        );
    }

    #[test]
    fn square_ass_also_caps_at_three_words() {
        let ass = build_ass(&transcript(), SizeI::new(1080, 1080), None);
        assert!(ass.contains("{\\pos(540,626)}olá pessoal hoje"));
        assert!(
            !ass.contains("olá pessoal hoje vamos"),
            "must not exceed 3 words"
        );
    }

    #[test]
    fn a_wide_video_also_caps_at_three_words() {
        let ass = build_ass(&transcript(), SizeI::new(1920, 1080), None);
        assert!(
            !ass.contains("olá pessoal hoje vamos"),
            "must not exceed 3 words"
        );
        assert!(ass.contains("{\\pos(960,972)}olá pessoal hoje"));
    }

    #[test]
    fn a_custom_anchor_moves_every_caption() {
        let ass = build_ass(&transcript(), SizeI::new(1080, 1920), Some(0.25));
        assert!(ass.contains("{\\pos(540,480)}olá pessoal hoje"));
        assert!(!ass.contains("{\\pos(540,1114)}"));
    }

    #[test]
    fn move_captions_rewrites_the_y_and_keeps_the_rest() {
        let ass = build_ass(&transcript(), SizeI::new(1080, 1920), None);
        let (moved_ass, moved) = move_captions(&ass, 0.75);
        assert!(moved >= 3, "moved {moved}");
        assert!(moved_ass.contains("{\\pos(540,1440)}olá pessoal hoje"));
        assert!(moved_ass.contains("PlayResY: 1920"));
        assert!(moved_ass.contains("[Events]"));
        assert!(
            moved_ass.contains("0:00:00.00,0:00:00.90"),
            "timing must survive"
        );
    }

    #[test]
    fn ass_escapes_braces_that_would_break_the_override_block() {
        let t = Transcript {
            language: "pt".into(),
            words: vec![word(0.0, 0.5, "{test}")],
        };
        let ass = build_ass(&t, SizeI::new(1080, 1920), None);
        assert!(ass.contains("(test)"));
        assert!(!ass.contains("{{"));
    }

    #[test]
    fn json_round_trips() {
        let json = r#"{"language":"pt","words":[{"start":0.0,"end":0.5,"text":"oi"}]}"#;
        let parsed = parse_json(json).expect("parsed");
        assert_eq!(parsed.language, "pt");
        assert_eq!(parsed.words.len(), 1);
        assert_eq!(parsed.words[0].text, "oi");
        assert!(!parsed.is_empty());
    }

    #[test]
    fn json_without_words_is_empty() {
        let parsed = parse_json(r#"{"language":"pt"}"#).expect("parsed");
        assert!(parsed.is_empty());
        assert_eq!(build_srt(&parsed), "");
    }

    #[test]
    fn script_args_carry_input_output_and_model() {
        let setup = WhisperSetup {
            python: PathBuf::from("python"),
            model: "medium".into(),
            language: "pt".into(),
        };
        let args = script_args(Path::new("in.wav"), Path::new("out.json"), &setup, true);
        let line = args.join(" ");
        assert!(line.contains("--input in.wav"));
        assert!(line.contains("--output out.json"));
        assert!(line.contains("--model medium"));
        assert!(line.contains("--language pt"));
        assert!(line.contains("--vad"));
    }

    #[test]
    fn plain_text_joins_the_chunks() {
        assert_eq!(
            transcript().plain_text(),
            "olá pessoal hoje\nvamos ver\nisso funciona"
        );
    }
}
