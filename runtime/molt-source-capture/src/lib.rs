//! Stable source generations shared by discovery and retained build records.

const _: Option<&str> = option_env!("MOLT_CARGO_INPUT_MOLT_SOURCE_CAPTURE");

#[cfg(any(unix, windows))]
mod capture;
pub mod host;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(any(unix, windows))]
pub use capture::SourceCapture;
#[cfg(any(unix, windows))]
pub use platform::open_regular_source;
#[cfg(unix)]
pub use unix::FileGeneration;
