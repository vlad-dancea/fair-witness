use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::event::Events;
use super::retry::{FailedSets, RETRY_WAITS, Retries};
use super::review_loop::ReviewLoop;
use crate::dmp::{Dmp, DmpSource};
use crate::review::Reviewer;
use crate::watcher::Filter;

/// The options for reviewing that a session and a replay have in common.
pub(super) struct Reviews {
    review: Option<ReviewSettings>,
    dmp_source: Option<Arc<dyn DmpSource>>,
    retry_waits: Vec<Duration>,
}

struct ReviewSettings {
    dmp: Dmp,
    reviewer: Arc<dyn Reviewer>,
}

impl Reviews {
    pub(super) fn new() -> Self {
        Self {
            review: None,
            dmp_source: None,
            retry_waits: RETRY_WAITS.to_vec(),
        }
    }

    pub(super) fn reviewing(self, dmp: Dmp, reviewer: Arc<dyn Reviewer>) -> Self {
        Self {
            review: Some(ReviewSettings { dmp, reviewer }),
            ..self
        }
    }

    pub(super) fn following(self, source: Arc<dyn DmpSource>) -> Self {
        Self {
            dmp_source: Some(source),
            ..self
        }
    }

    pub(super) fn retry_waits(self, waits: Vec<Duration>) -> Self {
        Self {
            retry_waits: waits,
            ..self
        }
    }

    /// The loop that does the reviews, or `None` when nothing reviews. It keeps no state and has
    /// no other model to choose, which the caller sets when it has them.
    pub(super) fn into_loop(
        self,
        root: PathBuf,
        filter: Filter,
        events: Arc<Events>,
    ) -> Option<ReviewLoop> {
        let Self {
            review,
            dmp_source,
            retry_waits,
        } = self;
        let ReviewSettings { dmp, reviewer } = review?;
        let retries = Retries::new(retry_waits);
        Some(ReviewLoop {
            reviewer,
            dmp,
            dmp_source,
            root,
            filter,
            events,
            state: None,
            failed: FailedSets::new(retries.clone()),
            retries,
            another_model: Arc::default(),
        })
    }
}
