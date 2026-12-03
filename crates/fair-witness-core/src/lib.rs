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
