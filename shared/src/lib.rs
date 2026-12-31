//! Core of ClipCrop: geometry, ffprobe/ffmpeg supervision, argv building, registry integration.
//!
//! Deliberately free of any UI toolkit, so the GPUI build and the Tauri build share one
//! implementation and one test suite.

pub mod crop_math;
pub mod export_job;
pub mod ffmpeg;
pub mod ffprobe;
pub mod icon;
pub mod job;
pub mod logging;
pub mod preview;
pub mod project;
pub mod shell;
pub mod whisper;

pub use crop_math::{RectF, RectI, SizeI};
