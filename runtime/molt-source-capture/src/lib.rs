//! Stable source generations shared by discovery and retained build records.

#[cfg(unix)]
mod unix;

#[cfg(unix)]
pub use unix::{SourceCapture, open_regular_source};
