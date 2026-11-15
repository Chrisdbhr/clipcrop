//! The sidecar project file: areas, crops and captions for one video.
//!
//! It lives beside the source (`video.mp4.clipcrop.json`), so it survives reinstalls and travels
//! with the file. The JSON shape belongs to the frontend; this module only owns the naming and the
//! atomic write, which are the parts worth testing.

use std::path::{Path, PathBuf};

/// Appended to the full source file name, extension included, so `a.mp4` and `a.mkv` never clash.
pub const SUFFIX: &str = ".clipcrop.json";

/// `<source file name>.clipcrop.json`, in the same folder as the source.
pub fn path_for(source: &Path) -> PathBuf {
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".into());
    source.with_file_name(format!("{name}{SUFFIX}"))
}

/// Writes the project atomically: a temp file first, then a rename.
///
/// A crash mid-write leaves the previous project intact instead of a truncated JSON that would be
/// discarded as corrupt on the next open.
pub fn save(source: &Path, json: &str) -> Result<PathBuf, String> {
    let path = path_for(source);
    let part = part_path(&path);
    std::fs::write(&part, json)
        .map_err(|e| format!("could not write {}: {e}", part.display()))?;
    std::fs::rename(&part, &path)
        .map_err(|e| format!("could not replace {}: {e}", path.display()))?;
    Ok(path)
}

/// Reads the project, or `None` when the video has never been edited.
pub fn load(source: &Path) -> Result<Option<String>, String> {
    let path = path_for(source);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("could not read {}: {err}", path.display())),
    }
}

fn part_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".into());
    path.with_file_name(format!("{name}.part"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "clipcrop-project-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_project_sits_beside_the_video_with_the_full_name() {
        let path = path_for(Path::new(r"C:\videos\praia.mp4"));
        assert_eq!(path, PathBuf::from(r"C:\videos\praia.mp4.clipcrop.json"));

        // Two files with the same stem must not share a project.
        let other = path_for(Path::new(r"C:\videos\praia.mkv"));
        assert_ne!(path, other);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let source = dir.join("clip.mp4");
        std::fs::write(&source, b"not a real video").unwrap();

        let json = r#"{"version":1,"areas":[{"trimIn":1.5}]}"#;
        let path = save(&source, json).expect("saved");
        assert_eq!(path, path_for(&source));
        assert_eq!(load(&source).expect("loaded").as_deref(), Some(json));

        // The temp file must not linger.
        assert!(!part_path(&path).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_project_is_not_an_error() {
        let dir = temp_dir("missing");
        let source = dir.join("clip.mp4");
        assert_eq!(load(&source).expect("no error"), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn saving_again_replaces_the_previous_project() {
        let dir = temp_dir("replace");
        let source = dir.join("clip.mp4");
        save(&source, "first").unwrap();
        save(&source, "second").unwrap();
        assert_eq!(load(&source).unwrap().as_deref(), Some("second"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
