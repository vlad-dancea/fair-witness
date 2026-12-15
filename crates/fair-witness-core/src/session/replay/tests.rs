use serde_json::json;
use std::fs;
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::model::{Effort, ModelChoice};
use crate::review::{Input, MODEL_STEP, ModelReviewer, ReviewFuture, Reviewer, Trace};
use crate::session::fixtures::{Scripted, describe, down, fine, refused};
use crate::testing::{GitRepo, api, empty_dmp, fake_model_by, held, no_answer, tool_call};
use crate::watcher::{Change, HiddenPaths};

/// A reviewer that notes what the folder holds when it is asked, and otherwise answers as
/// `Scripted` does.
struct ReadsFolder {
    scripted: Arc<Scripted>,
    read: Mutex<Vec<String>>,
}

impl ReadsFolder {
    fn new(scripted: Arc<Scripted>) -> Arc<Self> {
        Arc::new(Self {
            scripted,
            read: Mutex::default(),
        })
    }

    fn read(&self) -> Vec<String> {
        self.read.lock().unwrap().clone()
    }
}

impl Reviewer for ReadsFolder {
    fn review<'a>(
        &'a self,
        input: &'a Input<'a>,
        trace: &'a (dyn Fn(Trace) + Sync),
    ) -> ReviewFuture<'a> {
        let data = fs::read_to_string(input.root.join("data/a.csv")).unwrap();
        let moved = !input.root.join("b.csv").exists();
        self.read
            .lock()
            .unwrap()
            .push(format!("{}, b.csv gone: {moved}", data.trim()));
        self.scripted.review(input, trace)
    }
}

/// A repository whose commits give, in order, the sets #1 to #4, with the ids of those commits.
/// The others change nothing a review may see.
fn history() -> (GitRepo, Vec<String>) {
    let repo = GitRepo::new();
    repo.write("data/a.csv", "one\n");
    repo.write(".venv/x.py", "x = 1\n");
    let first = repo.commit("Start");
    repo.write("data/a.csv", "two\n");
    repo.write("b.csv", "id\n");
    let second = repo.commit("Change a file and add one");
    repo.commit("Change nothing");
    repo.git(["mv", "b.csv", ".venv/b.csv"]);
    let third = repo.commit("Move a file into the venv");
    repo.write(".venv/y.py", "y = 2\n");
    repo.commit("Add to the venv");
    repo.write("data/a.csv", "three\n");
    let fourth = repo.commit("Change a file");
    (repo, vec![first, second, third, fourth])
}

fn open(repo: &GitRepo) -> Replay {
    Replay::open(
        repo.path().to_str().unwrap(),
        &Range::default(),
        HiddenPaths::none(),
    )
    .unwrap()
}

/// What a replay reports, without the steps of the reviews, until it ends.
async fn reported(replay: Replay) -> Vec<Event> {
    let Replaying {
        mut records,
        stopped,
    } = replay.start();
    let mut events = Vec::new();
    while let Some(record) = records.recv().await {
        if !matches!(record.event, Event::Trace { .. } | Event::Step { .. }) {
            events.push(record.event);
        }
    }
    stopped.await.unwrap();
    events
}

fn changes(set: usize, changes: Vec<Change>, commit: &str) -> Event {
    Event::Changes {
        set,
        changes,
        since_last_run: false,
        commit: Some(commit.to_string()),
    }
}

fn verdicts(set: usize) -> [Event; 2] {
    let verdict = fine().unwrap();
    let step = MODEL_STEP.to_string();
    [
        Event::Reviewing { set },
        Event::Verdict { set, step, verdict },
    ]
}

#[tokio::test]
async fn reviews_each_commit_in_the_folder_of_the_commit_and_the_same_way_every_time() {
    let (repo, commits) = history();
    let created = |path: &str| Change::Created(path.into());
    let changed = |path: &str| Change::Changed(path.into());
    let expected: Vec<Event> = [
        vec![changes(1, vec![created("data/a.csv")], &commits[0])],
        verdicts(1).into(),
        vec![changes(
            2,
            vec![created("b.csv"), changed("data/a.csv")],
            &commits[1],
        )],
        verdicts(2).into(),
        // The commit that moved the file into the venv deleted it as far as a review can see,
        // and the ones that changed nothing it may read give no set.
        vec![changes(
            3,
            vec![Change::Deleted("b.csv".into())],
            &commits[2],
        )],
        verdicts(3).into(),
        vec![changes(4, vec![changed("data/a.csv")], &commits[3])],
        verdicts(4).into(),
    ]
    .concat();

    let mut runs = Vec::new();
    for _ in 0..2 {
        let reviewer = ReadsFolder::new(Scripted::new([fine(), fine(), fine(), fine()]));
        let replay = open(&repo);
        let root = replay.history.root().to_path_buf();
        // Without waits, a review that failed would end the test instead of holding it up.
        let replay = replay
            .reviewing(ReviewOptions::new(empty_dmp(), reviewer.clone()).retry_waits(Vec::new()));
        runs.push((reported(replay).await, reviewer.read()));
        assert!(!root.exists(), "the clone is removed when the replay ends");
    }

    // Each review sees the folder as its commit left it, also the one of the commit after which
    // `b.csv` is in the venv, where it is no longer in the project.
    let read = [
        "one, b.csv gone: true",
        "two, b.csv gone: false",
        "two, b.csv gone: true",
        "three, b.csv gone: true",
    ];
    assert_eq!(runs[0], (expected.clone(), read.map(String::from).to_vec()));
    assert_eq!(runs[1], runs[0]);
}

#[tokio::test]
async fn reports_the_sets_without_reviewing_them_when_nothing_reviews() {
    let (repo, commits) = history();

    let events = reported(open(&repo)).await;

    let commit_of = |event: &Event| match event {
        Event::Changes { commit, .. } => commit.clone().unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(events.iter().map(commit_of).collect::<Vec<_>>(), commits);
}

#[tokio::test]
async fn tries_a_failed_review_again_in_place_and_goes_on_after_one_it_gives_up() {
    let (repo, _) = history();
    let scripted = Scripted::new([
        // Set 1 gets its verdict at the second attempt.
        down(),
        fine(),
        // Set 2 runs out of waits, since there is one.
        down(),
        down(),
        // Set 3 is refused, which no wait would change.
        refused(),
        fine(),
    ]);
    let reviewer = ReadsFolder::new(scripted);
    let replay = open(&repo).reviewing(
        ReviewOptions::new(empty_dmp(), reviewer.clone())
            .retry_waits(vec![Duration::from_millis(1)]),
    );

    let events = reported(replay).await;

    let flow: Vec<String> = events.iter().map(describe).collect();
    let created = r#"[Created("data/a.csv")]"#;
    assert_eq!(
        flow,
        [
            format!("#1 changes {created}"),
            "#1 reviewing".to_string(),
            "#1 attempt 1 failed, again in 1 ms: the API is down".to_string(),
            "#1 reviewing".to_string(),
            "#1 verdict: contradicts false []: Fine.".to_string(),
            r#"#2 changes [Created("b.csv"), Changed("data/a.csv")]"#.to_string(),
            "#2 reviewing".to_string(),
            "#2 attempt 1 failed, again in 1 ms: the API is down".to_string(),
            "#2 reviewing".to_string(),
            "#2 attempt 2 failed, no more by itself: the API is down".to_string(),
            r#"#3 changes [Deleted("b.csv")]"#.to_string(),
            "#3 reviewing".to_string(),
            "#3 attempt 1 failed, no more by itself: the model failed: the key expired".to_string(),
            r#"#4 changes [Changed("data/a.csv")]"#.to_string(),
            "#4 reviewing".to_string(),
            "#4 verdict: contradicts false []: Fine.".to_string(),
        ]
    );
    // Every attempt reads the folder of its own commit, not of one that came after.
    assert_eq!(
        reviewer.read(),
        [
            "one, b.csv gone: true",
            "one, b.csv gone: true",
            "two, b.csv gone: false",
            "two, b.csv gone: false",
            "two, b.csv gone: true",
            "three, b.csv gone: true",
        ]
    );
}

#[tokio::test]
async fn tries_a_set_the_model_never_answers_once_more_and_waits_for_one_it_answers_slowly() {
    let (repo, _) = history();
    // Set 1 gets no answer at either attempt. Set 2 gets its answer half the review's time after
    // it asked, as from a model that reasons for minutes, and the others at once.
    let mut asked = 0;
    let (url, server) = fake_model_by(5, move |_| {
        asked += 1;
        let verdict = tool_call(
            "report_verdict",
            json!({ "contradicts": false, "explanation": "Fine." }),
        );
        match asked {
            1 | 2 => no_answer(),
            3 => {
                let (release, released) = std::sync::mpsc::channel::<()>();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(1));
                    drop(release);
                });
                held(verdict, released)
            }
            _ => verdict.into(),
        }
    });
    let reviewer = ModelReviewer::with_review_timeout(
        &api(&url, None),
        ModelChoice {
            model: "test".to_string(),
            effort: Effort::default(),
        },
        Duration::from_secs(2),
    )
    .unwrap();
    // As many waits as a failed set gets in `run`, but short.
    let replay =
        open(&repo).reviewing(
            ReviewOptions::new(empty_dmp(), Arc::new(reviewer))
                .retry_waits(vec![Duration::from_millis(1); 5]),
        );
    let started = std::time::Instant::now();

    let events = reported(replay).await;

    let took = started.elapsed();
    let flow: Vec<String> = events.iter().map(describe).collect();
    assert_eq!(
        flow,
        [
            r#"#1 changes [Created("data/a.csv")]"#,
            "#1 reviewing",
            "#1 attempt 1 failed, again in 1 ms: the model test gave no verdict within 2 s",
            "#1 reviewing",
            "#1 attempt 2 failed, no more by itself: the model test gave no verdict within 2 s",
            r#"#2 changes [Created("b.csv"), Changed("data/a.csv")]"#,
            "#2 reviewing",
            "#2 verdict: contradicts false []: Fine.",
            r#"#3 changes [Deleted("b.csv")]"#,
            "#3 reviewing",
            "#3 verdict: contradicts false []: Fine.",
            r#"#4 changes [Changed("data/a.csv")]"#,
            "#4 reviewing",
            "#4 verdict: contradicts false []: Fine.",
        ]
    );
    // The two reviews of set 1 and the wait for set 2, with no request sent again.
    assert!(
        took >= Duration::from_secs(5) && took < Duration::from_secs(9),
        "{took:?}"
    );
    assert_eq!(server.join().unwrap().len(), 5);
}

#[tokio::test]
async fn ends_with_why_when_a_commit_cannot_be_checked_out() {
    let (repo, _) = history();
    let replay = open(&repo);
    // Git takes no work folder that is gone, as one that a person cleaned up would be.
    fs::remove_dir_all(replay.history.root()).unwrap();

    let events = reported(replay).await;

    let [Event::WatchStopped { error }] = &events[..] else {
        panic!("{events:?}");
    };
    assert!(error.starts_with("could not check out commit "), "{error}");
}

/// A reviewer that never gives a verdict, as a model that takes its time.
struct Hangs;

impl Reviewer for Hangs {
    fn review<'a>(&'a self, _: &'a Input<'a>, _: &'a (dyn Fn(Trace) + Sync)) -> ReviewFuture<'a> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn stops_in_the_middle_of_a_review_and_removes_its_folder_when_nothing_reads_it() {
    let (repo, _) = history();
    let replay = open(&repo);
    let root = replay.history.root().to_path_buf();
    let Replaying {
        mut records,
        stopped,
    } = replay
        .reviewing(ReviewOptions::new(empty_dmp(), Arc::new(Hangs)))
        .start();
    let first = records.recv().await.unwrap();
    assert!(matches!(first.event, Event::Changes { set: 1, .. }));
    assert!(root.exists());

    drop(records);
    stopped.await.unwrap();

    assert!(!root.exists());
}

#[tokio::test]
async fn reports_a_commit_that_changed_only_hidden_paths_and_reviews_none_of_them() {
    let repo = GitRepo::new();
    repo.write("data/a.csv", "one\n");
    repo.write("dmp.md", "The plan\n");
    let first = repo.commit("Start with a plan");
    repo.write("dmp.md", "The final plan\n");
    repo.write(".venv/x.py", "x = 1\n");
    let second = repo.commit("Update the plan");
    repo.commit("Change nothing");
    repo.write("data/a.csv", "two\n");
    let third = repo.commit("Change the data");
    let hidden = HiddenPaths::new(vec!["dmp.md".to_string()]).unwrap();
    let replay = Replay::open(repo.path().to_str().unwrap(), &Range::default(), hidden)
        .unwrap()
        .reviewing(
            ReviewOptions::new(empty_dmp(), Scripted::new([fine(), fine()]))
                .retry_waits(Vec::new()),
        );

    let events = reported(replay).await;

    let changed = |path: &str| Change::Changed(path.into());
    let expected: Vec<Event> = [
        vec![changes(
            1,
            vec![Change::Created("data/a.csv".into())],
            &first,
        )],
        verdicts(1).into(),
        // The ignored venv does not make it a set, and the set numbers have no gap.
        vec![Event::Hidden {
            commit: second,
            paths: vec!["dmp.md".into()],
        }],
        vec![changes(2, vec![changed("data/a.csv")], &third)],
        verdicts(2).into(),
    ]
    .concat();
    assert_eq!(events, expected);
}
