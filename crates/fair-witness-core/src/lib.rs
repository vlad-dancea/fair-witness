//! Watching a research project folder and reviewing its changes against the project's DMP,
//! without a terminal interface.

#![deny(clippy::print_stdout, clippy::print_stderr)]

pub mod auth;
pub mod damap;
pub mod dmp;
pub mod escape;
pub mod model;
pub mod net;
pub mod project;
pub mod review;
pub mod secret;
pub mod session;
pub mod state;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod watcher;
