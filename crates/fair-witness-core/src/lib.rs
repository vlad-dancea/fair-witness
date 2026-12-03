//! Watching a research project folder and reviewing its changes against the project's DMP,
//! without a terminal interface.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod boundary;
pub mod damap;
pub mod dmp;
pub mod escape;
mod history;
pub mod model;
pub mod net;
pub mod project;
pub mod recorder;
pub mod review;
pub mod session;
pub mod state;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod watcher;

use jiff::{Timestamp, Unit};

/// The time to the millisecond, which is as fine as the logs and the recording need.
pub(crate) fn now() -> Timestamp {
    let now = Timestamp::now();
    now.round(Unit::Millisecond).unwrap_or(now)
}
