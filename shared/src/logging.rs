//! File logging. One append-only log under the temp folder, capped by rotation, so a user report
//! can be traced: every ffmpeg spawn, every exit code, every playback start/stop.

use std::fs::OpenOptions;
use std::path::PathBuf;

use simplelog::{Config, LevelFilter, WriteLogger};

/// Log file location. Kept next to the self-test log for easy collection.
pub fn log_path() -> PathBuf {
    std::env::temp_dir().join("clipcrop-rs.log")
}

/// Starts logging. Safe to call once; later calls are ignored.
pub fn init(level: LevelFilter) -> Option<PathBuf> {
    let path = log_path();

    // Keep the previous run around instead of growing one file forever.
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > 2 * 1024 * 1024
    {
        let _ = std::fs::rename(&path, path.with_extension("log.old"));
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok()?;
    let config = Config::default();
    if WriteLogger::init(level, config, file).is_ok() {
        Some(path)
    } else {
        None
    }
}

/// Logs a line and flushes; used for one-line diagnostics outside the `log` macros.
pub fn note(message: impl AsRef<str>) {
    log::info!("{}", message.as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_path_sits_in_the_temp_folder() {
        let path = log_path();
        assert!(path.to_string_lossy().ends_with("clipcrop-rs.log"));
        assert_eq!(path.parent(), Some(std::env::temp_dir().as_path()));
    }
}
