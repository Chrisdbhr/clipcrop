//! Reordering the audio tracks for the preview.
//!
//! A `<video>` element always plays the container's default track, so hearing a different one
//! means writing a new file with the chosen track first. The video stream is copied, never
//! re-encoded, which keeps the remux fast enough to feel like switching a channel.

use std::path::Path;
use std::process::Stdio;

use super::ffmpeg::Tools;
use super::ffprobe::AudioStream;
use super::job;

/// True when the chosen track is not already the first one, so a remux is needed.
pub fn needs_remux(streams: &[AudioStream], primary: u32) -> bool {
    streams.len() > 1 && streams[0].index != primary
}

/// Output order: the chosen track first, the rest in source order.
pub fn order(streams: &[AudioStream], primary: u32) -> Vec<u32> {
    let mut order = vec![primary];
    for stream in streams {
        if stream.index != primary {
            order.push(stream.index);
        }
    }
    order
}

/// argv for the remux. Video is copied; audio is copied when every track is already AAC.
pub fn build_args(
    source: &str,
    streams: &[AudioStream],
    primary: u32,
    destination: &Path,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-v".into(),
        "error".into(),
        "-nostdin".into(),
        "-i".into(),
        source.to_string(),
        "-map".into(),
        "0:v:0".into(),
    ];

    for index in order(streams, primary) {
        args.push("-map".into());
        args.push(format!("0:a:{index}"));
    }

    args.extend(["-c:v", "copy"].iter().map(|s| s.to_string()));
    if streams
        .iter()
        .all(|s| s.codec.eq_ignore_ascii_case("aac"))
    {
        args.extend(["-c:a", "copy"].iter().map(|s| s.to_string()));
    } else {
        args.extend(
            ["-c:a", "aac", "-b:a", "192k"]
                .iter()
                .map(|s| s.to_string()),
        );
    }

    args.extend(
        ["-movflags", "+faststart"]
            .iter()
            .map(|s| s.to_string()),
    );
    args.push(destination.to_string_lossy().into_owned());
    args
}

/// Runs the remux. Returns the last ffmpeg stderr line on failure.
pub fn remux(
    tools: &Tools,
    source: &str,
    streams: &[AudioStream],
    primary: u32,
    destination: &Path,
) -> Result<(), String> {
    let args = build_args(source, streams, primary, destination);
    let mut cmd = std::process::Command::new(&tools.ffmpeg);
    cmd.args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let output = job::spawn(&mut cmd)
        .map_err(|e| format!("could not run ffmpeg: {e}"))?
        .wait_with_output()
        .map_err(|e| e.to_string())?;

    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr)
        .lines()
        .last()
        .unwrap_or("ffmpeg failed")
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(index: u32, codec: &str) -> AudioStream {
        AudioStream {
            index,
            codec: codec.into(),
            channels: 2,
            language: None,
            title: None,
        }
    }

    #[test]
    fn nothing_to_do_when_the_track_is_already_first() {
        let streams = vec![audio(0, "aac"), audio(1, "aac")];
        assert!(!needs_remux(&streams, 0));
        assert!(!needs_remux(&streams[..1], 0));
        assert!(needs_remux(&streams, 1));
    }

    #[test]
    fn the_chosen_track_is_mapped_first() {
        let streams = vec![audio(0, "aac"), audio(1, "aac"), audio(2, "aac")];
        let args = build_args("in.mp4", &streams, 2, Path::new("out.mp4"));
        let line = args.join(" ");

        assert_eq!(order(&streams, 2), vec![2, 0, 1]);
        let map2 = args.iter().position(|a| a == "0:a:2").unwrap();
        let map0 = args.iter().position(|a| a == "0:a:0").unwrap();
        assert!(map2 < map0, "{line}");
        assert!(line.contains("-c:v copy"), "{line}");
        assert!(line.contains("-c:a copy"), "{line}");
    }

    #[test]
    fn a_non_aac_track_is_re_encoded() {
        let streams = vec![audio(0, "ac3"), audio(1, "ac3")];
        let line = build_args("in.mp4", &streams, 1, Path::new("out.mp4")).join(" ");
        assert!(line.contains("-c:a aac -b:a 192k"), "{line}");
        assert!(!line.contains("-c:a copy"), "{line}");
    }
}
