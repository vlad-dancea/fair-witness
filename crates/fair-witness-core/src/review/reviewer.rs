use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use anyhow::Result;

use super::{Trace, Verdict};
use crate::watcher::{Change, Filter};

/// What a review looks at.
pub struct Input<'a> {
    pub(crate) root: &'a Path,
    /// What in `root` is not research data, which the watcher leaves out and a review may not
    /// read.
    pub(crate) filter: &'a Filter,
    pub(crate) dmp: &'a str,
    pub(crate) changes: &'a [Change],
    /// Whether `changes` were made while nothing watched the folder, since the last run.
    pub(crate) since_last_run: bool,
}

/// The error of a review that the API refused and would refuse again until another model is
/// chosen, so that trying again later would change nothing.
#[derive(Debug)]
pub struct Refused(pub String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// The error of a review that ran out of time while the model was still answering. Trying again
/// later can end in time, since the model reasons for a different time on each try, but each try
/// holds up the next sets for as long as a review may take.
#[derive(Debug)]
pub struct TooSlow(pub String);

impl fmt::Display for TooSlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooSlow {}

pub type ReviewFuture<'a> = Pin<Box<dyn Future<Output = Result<Verdict>> + Send + 'a>>;

/// Whatever gives a verdict on a change set, which is the model outside tests.
pub trait Reviewer: Send + Sync {
    fn review<'a>(
        &'a self,
        input: &'a Input<'a>,
        trace: &'a (dyn Fn(Trace) + Sync),
    ) -> ReviewFuture<'a>;
}
