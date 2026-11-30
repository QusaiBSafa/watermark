//! Core logic for the watermark app.
//!
//! Everything that touches FFmpeg lives here, with no GUI dependencies, so it
//! can be unit-tested and run headless:
//!
//! * [`locate`] finds the `ffmpeg` / `ffprobe` binaries and detects encoders.
//! * [`probe`] reads a source file's streams with `ffprobe`.
//! * [`command`] turns user [`settings::Settings`] into FFmpeg arguments.
//! * [`runner`] runs a job, reports progress, and supports cancelling.

pub mod command;
pub mod locate;
pub mod probe;
pub mod runner;
pub mod settings;

pub use command::{build_job, build_preview, output_path_for, Job};
pub use locate::{detect_env, Env, Tools};
pub use probe::{probe, ProbeInfo};
pub use runner::{run_job, run_to_completion, JobRegistry, Progress};
pub use settings::{Anchor, OutputFormat, Quality, Settings};
