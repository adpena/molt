//! Stable source generations shared by discovery and retained build records.

#[cfg(any(unix, windows))]
mod capture;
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
