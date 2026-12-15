use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::Duration;

use tokio::time::Instant;

use super::event::{Event, Events};
use crate::millis;
use crate::review::{Refused, TooSlow};
use crate::watcher::Change;

/// How long a change set whose review failed waits before each further attempt. Its reviews have
/// already waited out what goes away within minutes, so these outlast an API that is down for
/// half an hour, without asking again and again one that stays down.
pub const RETRY_WAITS: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(15 * 60),
];

/// A change set on its way to a verdict.
pub(super) struct PendingSet {
    /// What is left of it, without what a newer set's verdict covered.
    pub(super) changes: Vec<Change>,
    pub(super) since_last_run: bool,
    failures: usize,
    /// Whether a review of it already ran out of time while the model answered.
    slow_before: bool,
    /// How many of the waits it has had.
    waited: usize,
    /// When it goes again by itself, if it does.
    due: Option<Instant>,
}

impl PendingSet {
    pub(super) fn new(changes: Vec<Change>, since_last_run: bool) -> Self {
        Self {
            changes,
            since_last_run,
            failures: 0,
            slow_before: false,
            waited: 0,
            due: None,
        }
    }
}

/// How long a change set whose review failed waits before its next attempt, if it gets one.
#[derive(Clone)]
pub(super) struct Retries {
    waits: Vec<Duration>,
}

impl Retries {
    pub(super) fn new(waits: Vec<Duration>) -> Self {
        Self { waits }
    }

    /// Counts a review of `pending` that failed with `error`, and gives the event that says so
    /// and how long to wait before the next attempt, if there is one. A refusal gets no timed
    /// attempts, since it would only come back. A review the model was too slow for gets one: the
    /// same model reasons for a different time on each try, and with g22 of the evaluation 3 of 7
    /// such attempts ended in time, but every further one holds up the newer sets for the whole
    /// time a review may take.
    pub(super) fn after_failure(
        &self,
        set: usize,
        pending: &mut PendingSet,
        error: &anyhow::Error,
    ) -> (Event, Option<Duration>) {
        pending.failures += 1;
        let last = error.is::<Refused>() || (error.is::<TooSlow>() && pending.slow_before);
        pending.slow_before |= error.is::<TooSlow>();
        let wait = if last {
            None
        } else {
            self.waits.get(pending.waited).copied()
        };
        pending.waited += usize::from(wait.is_some());
        let event = Event::ReviewFailed {
            set,
            error: format!("{error:#}"),
            attempt: pending.failures,
            retry_in_ms: wait.map(millis),
        };
        (event, wait)
    }
}

/// The change sets whose reviews failed, oldest first, which never merge, so that each number
/// keeps one verdict.
pub(super) struct FailedSets {
    retries: Retries,
    sets: BTreeMap<usize, PendingSet>,
}

impl FailedSets {
    pub(super) fn new(retries: Retries) -> Self {
        Self {
            retries,
            sets: BTreeMap::new(),
        }
    }

    /// Takes the oldest set that is due at `now`.
    pub(super) fn take_due(&mut self, now: Instant) -> Option<(usize, PendingSet)> {
        let set = self
            .sets
            .iter()
            .find(|(_, pending)| pending.due.is_some_and(|due| due <= now))
            .map(|(set, _)| *set)?;
        self.sets.remove_entry(&set)
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        self.sets.values().filter_map(|set| set.due).min()
    }

    /// Keeps `set` for its next attempt after a review that failed with `error`, and gives the
    /// event that says so.
    pub(super) fn add(
        &mut self,
        set: usize,
        mut pending: PendingSet,
        error: &anyhow::Error,
    ) -> Event {
        let (event, wait) = self.retries.after_failure(set, &mut pending, error);
        pending.due = wait.map(|wait| Instant::now() + wait);
        self.sets.insert(set, pending);
        event
    }

    /// Takes in the verdict on the set `by`, for `changes`. A review reads the folder as it is
    /// then, so the verdict also covers those paths in older sets, and it shows that the API
    /// works again, so the waits end. A set without a timed attempt stays, since a verdict does
    /// not make a refusal or a slow model go away.
    pub(super) fn settle(&mut self, by: usize, changes: &[Change], events: &Events) {
        let covered: HashSet<&Path> = changes.iter().flat_map(Change::paths).collect();
        self.sets.retain(|&set, pending| {
            if set > by {
                return true;
            }
            pending
                .changes
                .retain(|change| !change.paths().iter().all(|path| covered.contains(path)));
            if pending.changes.is_empty() {
                events.send(Event::Settled { set, by });
            }
            !pending.changes.is_empty()
        });
        let now = Instant::now();
        for pending in self.sets.values_mut() {
            if pending.due.is_some() {
                pending.due = Some(now);
            }
        }
    }

    /// Makes every set due at once, with all its waits still to come.
    pub(super) fn start_over(&mut self) {
        let now = Instant::now();
        for pending in self.sets.values_mut() {
            pending.waited = 0;
            pending.due = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn covers_a_rename_only_with_both_its_names() {
        let changed = |path: &str| Change::Changed(path.into());
        let renamed = Change::Renamed {
            from: "a.csv".into(),
            to: "b.csv".into(),
        };
        let (sender, mut received) = mpsc::unbounded_channel();
        let events = Events::new(sender, None);
        let mut failed = FailedSets::new(Retries::new(Vec::new()));
        failed.add(
            2,
            PendingSet::new(vec![renamed.clone()], false),
            &anyhow::anyhow!("down"),
        );

        failed.settle(3, &[changed("b.csv")], &events);
        assert_eq!(failed.sets[&2].changes, [renamed]);
        failed.settle(1, &[changed("a.csv"), changed("b.csv")], &events);
        assert!(received.try_recv().is_err());

        failed.settle(3, &[changed("a.csv"), changed("b.csv")], &events);
        assert!(failed.sets.is_empty());
        assert_eq!(
            received.try_recv().unwrap().event,
            Event::Settled { set: 2, by: 3 }
        );
    }
}
