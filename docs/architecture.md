# Architecture

This page is for a contributor who knows Rust but not fair-witness. It explains how the crates divide the work, how one file change becomes a verdict, and which module to open for each concern. Links lead to files. Symbols appear in code spans, so `rg <symbol>` finds each one.

## The crates and their rules

`crates/` holds three crates:

- [`fair-witness-core`](../crates/fair-witness-core/src/lib.rs) is a library. It watches the folder, talks to DAMAP and the model, and keeps the state.
- [`fair-witness`](../crates/fair-witness/src/main.rs) is the binary. It parses the commands, asks the setup questions and draws the full-screen interface.
- [`fair-witness-scenarios`](../crates/fair-witness-scenarios/src/main.rs) runs the scripted sessions in [`scenarios/`](../scenarios/README.md) against `fair-witness run --headless`. It is a development tool, and dist does not release it.

The core runs without a terminal, so the review logic runs the same in tests, in headless mode and in the scenario runner. These rules keep it that way:

- The core depends on no ratatui, crossterm, dialoguer or notify-rust. `cargo tree -p fair-witness-core` shows none of them.
- The core never prints. Its `lib.rs` denies clippy's `print_stdout` and `print_stderr`.
- When the core needs a person, it calls a trait that the binary implements. The DAMAP login asks through `Prompts` in [`damap/mod.rs`](../crates/fair-witness-core/src/damap/mod.rs), and `TerminalPrompts` in [`prompts.rs`](../crates/fair-witness/src/prompts.rs) answers with dialoguer.
- Only `commands::run` in [`commands/mod.rs`](../crates/fair-witness/src/commands/mod.rs) reads the working directory. It finds the `Project` once and passes it on. [`clippy.toml`](../clippy.toml) forbids `std::env::current_dir` everywhere else.

## From a file change to a verdict

`fair-witness run` builds a `Session` in [`commands/run.rs`](../crates/fair-witness/src/commands/run.rs). When a model and a DMP are set up, it passes `Session::reviewing` a `ReviewOptions` from [`session/review_loop.rs`](../crates/fair-witness-core/src/session/review_loop.rs), which holds the DMP, the reviewer, the pre-filters, the `DmpSource` and the retry waits. It then calls `Session::start` in [`session/mod.rs`](../crates/fair-witness-core/src/session/mod.rs). `start` walks the folder once, then spawns two tokio tasks:

- The watcher task runs `watch`. It closes change sets and puts each one on an unbounded queue.
- The reviews task runs `ReviewLoop::run`. It takes one set at a time from the queue and reviews it. When no model or no DMP is set up, the task runs `move_past_unreviewed` instead, which records each set as decided without a verdict.

The watcher runs in its own task, so a long review never delays it. Both tasks report through `Events`, which writes the events log and sends each `Record` on a channel to the binary.

```mermaid
flowchart LR
    disk[(project folder)] -->|notify events| os[watcher/os.rs]
    os --> fw[FolderWatcher]
    fw -->|change set| watch[watch task]
    watch -->|queue| loop[ReviewLoop]
    loop --> pre[PreFilter steps]
    pre <-->|HTTP| jev[(Jev)]
    pre --> tools
    loop --> state[StateKeeper]
    state --> statefile[(.fair-witness/state.json)]
    loop --> dmp[DmpSource]
    dmp <-->|HTTP| damap[(DAMAP)]
    loop --> model[ModelReviewer]
    model <-->|HTTP| api[(OpenAI-compatible API)]
    model <-->|tool calls| tools[Tools]
    tools -->|reads| disk
    watch --> events[Events]
    loop --> events
    events --> log[(.fair-witness/log/)]
    events -->|Record| tui[tui::show]
    events -->|Record| headless[headless::print]
```

1. The watcher reads the operating system's events. [`watcher/os.rs`](../crates/fair-witness-core/src/watcher/os.rs) starts the notify debouncer, and `FolderWatcher::next` in [`watcher/mod.rs`](../crates/fair-witness-core/src/watcher/mod.rs) receives its batches. `Watching` records whether the folder is still watched.
2. The watcher turns events into changes. [`watcher/effect.rs`](../crates/fair-witness-core/src/watcher/effect.rs) reduces each notify event to an `Effect`. `Known` in [`watcher/known.rs`](../crates/fair-witness-core/src/watcher/known.rs) keeps every path the watcher knows and turns effects into `Change` values from [`watcher/change.rs`](../crates/fair-witness-core/src/watcher/change.rs), with paths relative to the project. A rename or a delete that one batch cannot settle becomes a `Doubt`, which a later batch or a timeout resolves.
3. The filter drops what is not research data. `Filter` in [`watcher/filter.rs`](../crates/fair-witness-core/src/watcher/filter.rs) skips the `ReadBoundary` from [`boundary.rs`](../crates/fair-witness-core/src/boundary.rs), which is `.fair-witness/` and `.git/` at any depth, and then asks the `NoiseRules` from [`watcher/noise.rs`](../crates/fair-witness-core/src/watcher/noise.rs). `NoiseRules` holds the `BUILT_IN` rules and the user's `.fair-witness/ignore`, and judges a path by its name alone. `Filter` adds the folders that hold one of the `MARKERS` in `noise.rs`, a valid `CACHEDIR.TAG` or a `pyvenv.cfg`, which it reads from the disk. A noise rule can only add to what `Filter` skips, so no rule opens the `ReadBoundary`.
4. Changes collect into a change set. `Held` in [`watcher/set.rs`](../crates/fair-witness-core/src/watcher/set.rs) ends the set once the folder has been quiet for `DEBOUNCE`, 2 seconds by default, or once the set is `LONGEST_SET` debounces old. While it holds a set, the watcher looks at the set's files `POLLS_PER_DEBOUNCE` times a debounce, so a file that is still being copied keeps the set open. When the system drops events, `FolderWatcher::rescan` walks the folder again.
5. The session numbers and queues the set. `watch` gives each set a number, sends `Event::Changes` and puts the set on the queue.
6. The review loop prepares the review. `ReviewLoop::review_set` in [`session/review_loop.rs`](../crates/fair-witness-core/src/session/review_loop.rs) records the files' sizes and times with `StateKeeper::before_review` and sends `Event::Reviewing`. It then downloads the current DMP through `DmpSource` in [`dmp.rs`](../crates/fair-witness-core/src/dmp.rs), sends `Event::DmpStatus` if the DMP changed. If the download fails, the review uses the last DMP it had. It runs each `PreFilter::Deciding` from [`review/pre_filters.rs`](../crates/fair-witness-core/src/review/pre_filters.rs) until one decides, and otherwise calls the `Reviewer` from [`review/reviewer.rs`](../crates/fair-witness-core/src/review/reviewer.rs). A deciding step that fails or gives no answer within 60 seconds passes the set on like one that leaves it undecided, since the model checks everything a pre-filter could. At the same time it runs each `PreFilter::Shadow`, which decides nothing. It sends an `Event::Step` for each of them. `AiArgs::review_steps` in [`commands/ai.rs`](../crates/fair-witness/src/commands/ai.rs) builds them: a `PreFilter::Deciding` for each step that `--pre-filters` names, in its order and `JevFiles` by default, then a `PreFilter::Shadow` for each step that the hidden `--shadow` option names. `run` and `replay` build them only when they review. The steps are `FileTypes` from [`review/pre_filters/file_types.rs`](../crates/fair-witness-core/src/review/pre_filters/file_types.rs), `JevSet` from [`review/pre_filters/jev/set.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/set.rs) and `JevFiles` from [`review/pre_filters/jev/files.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/files.rs). `JevSet` and `JevFiles` ask TypeSafe's Jev through `Jev` in [`review/pre_filters/jev.rs`](../crates/fair-witness-core/src/review/pre_filters/jev.rs), which retries its own requests, and log Jev's answers in the `details` of their `Event::Step`. `fit` in [`review/pre_filters/jev/fit.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/fit.rs) cuts the files' texts to fit each request into 32,000 bytes, and `JevFiles` checks Jev's answers against the DMP with the rules in [`review/pre_filters/jev/files/rules.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/files/rules.rs).
7. The model reviews the set. `ModelReviewer` in [`review/model_reviewer.rs`](../crates/fair-witness-core/src/review/model_reviewer.rs) is the only `Reviewer` outside tests. `ModelReviewer::converse` sends the system prompt from [`review/prompt.md`](../crates/fair-witness-core/src/review/prompt.md) and a first message from [`review/prompt.rs`](../crates/fair-witness-core/src/review/prompt.rs) with the DMP and the changes. When a set has more than `MAX_LISTED` changes, [`watcher/summary.rs`](../crates/fair-witness-core/src/watcher/summary.rs) groups them by folder in the first message. The model then calls tools for up to `MAX_TURNS` turns, and the review ends when it calls `report_verdict`.
8. The verdict becomes an event. `ReviewLoop::run` calls `StateKeeper::decided`, sends `Event::Verdict` with the step that decided and calls `FailedSets::settle`. When the review fails, `FailedSets::add` keeps the set for a retry and returns the `Event::ReviewFailed` that the loop sends. `Events::send` in [`session/event.rs`](../crates/fair-witness-core/src/session/event.rs) stamps the time, appends a line of JSON to the events log and sends the `Record` to the binary.
9. The binary shows the record. On the screen, `show` in [`tui/mod.rs`](../crates/fair-witness/src/tui/mod.rs) passes each record to `notifications::show` and to `Screen` in [`tui/app.rs`](../crates/fair-witness/src/tui/app.rs), which updates the changes pane and the debug pane. With `--headless`, `print` in [`headless.rs`](../crates/fair-witness/src/headless.rs) writes each record as one line of JSON, which [scripting.md](scripting.md) documents.

## Replaying a history

`fair-witness replay` opens a `Replay` in [`commands/replay.rs`](../crates/fair-witness/src/commands/replay.rs) and calls `Replay::start` in [`session/replay.rs`](../crates/fair-witness-core/src/session/replay.rs). It has no watcher, no queue and no state. `Replay::open` has `History::open` in [`history.rs`](../crates/fair-witness-core/src/history.rs) run the git binary to clone the repository into a temporary folder and to list the first-parent commits. `Replay::start` spawns a task that takes the commits in order and, for each one:

1. `History::check_out` makes the work folder hold the commit and turns its diff against the first parent into `Change` values. It drops the paths that `Filter` skips, with the built-in `NoiseRules`, the `HiddenPaths` of `--hide` from [`watcher/hidden.rs`](../crates/fair-witness-core/src/watcher/hidden.rs) and no `.fair-witness/ignore` from the commit. `Filter` reads a folder's markers from the disk, so `check_out` judges what the commit deletes before the checkout, while the folder still holds it, and the rest after.
2. A commit with nothing left gets no set. When it changed hidden paths, the task sends `Event::Hidden` with them. Otherwise the task sends `Event::Changes` with the commit's id and the next set number.
3. `ReviewLoop::review_until_decided` reviews the set to its end, with the waits that `Retries` allows, and sends the verdict. The task checks out the next commit only after that, since a review reads the folder.

`ReviewLoop::run` cannot do this. It reviews newer sets while an older failed set waits, and a newer verdict settles older failed sets. Both assume a folder that only moves forward. `review_until_decided` shares `review_set` and `Retries` with it, and never uses `FailedSets`, so no failed set is left behind. The binary prints the events with `headless::print`, as `run --headless` does, and with `Closing::Complete` the receiver closing after the last set means the replay is done. The task drops the `History` before the events end, and `Replaying::stopped` lets the binary wait for that when a stop comes, so no signal leaves a clone behind.

## Recording file activity

`fair-witness record` in [`commands/record.rs`](../crates/fair-witness/src/commands/record.rs) builds a `Recorder` from [`recorder/mod.rs`](../crates/fair-witness-core/src/recorder/mod.rs) and calls `Recorder::start`. The recorder shares with the watcher above only `explain` and `not_started` in [`watcher/os.rs`](../crates/fair-witness-core/src/watcher/os.rs), `missing` in [`watcher/mod.rs`](../crates/fair-witness-core/src/watcher/mod.rs) and `counts_as_marker` in [`watcher/noise.rs`](../crates/fair-witness-core/src/watcher/noise.rs), so that `record` and `run` agree on which `MARKERS` count. It has no `Filter`, no debounce and no review session, because Study 1 of the thesis needs every event as the system reported it. [Recording file activity](recording.md) describes the command and the format for users.

- `start` takes the lock on `.fair-witness/recording/lock` with `File::try_lock`, opens `events.jsonl` to append with `Writer::open`, writes the `start` line, watches every folder and only then spawns a thread, so every folder is watched when `start` returns. The walk at start is `Session::walk` with `Writes::Markers`. It lists every folder and writes a `marker` line for each file that `counts_as_marker`, before any event line. With `Coverage::Recursive`, it lists the folders without watching them. `Recording::status` tries the same lock to tell whether a recorder runs, and the system lets go of it when the process ends.
- notify calls the callback on its own thread. The callback only stamps the time and sends an `Arrival` on a channel. It must not call `watch`, which waits on notify's thread. It also does no file system work. On Windows, notify handles the next completed read of a watch only after the callback returns, and Windows drops the events that come in the meantime once its 64 KB buffer is full. Reading each path's metadata in the callback took about 270 µs per event on the Windows runner, and the burst test lost 3,535 to 3,914 of its 5,000 files.
- The recorder's thread owns a `Session`, which holds the watcher, the `Writer` and the `Volumes`. It turns each `Arrival` into `Record` values from [`recorder/line.rs`](../crates/fair-witness-core/src/recorder/line.rs) with `map`, which reads each path's metadata with `stat` in [`recorder/arrival.rs`](../crates/fair-witness-core/src/recorder/arrival.rs), writes them through a `BufWriter` and flushes when the channel is empty. Between arrivals it writes `alive` every minute and looks for the `stop` file that `Recording::request_stop` creates. When it stops, it first records the arrivals still queued from before the stop. When it fails with an error, `Session::run` tries to write a `stop` line with the reason `failed` before it returns the error.
- With inotify, `Coverage::PerFolder` has the thread watch each folder itself with `Session::walk`. It lists a new folder once its watch is in place, and a folder it cannot watch becomes a gap. Other systems watch the whole tree with one recursive watch. On Windows, notify drops that watch after an error that names the project folder, so `Session::record` ends the session with that error. `stops_watching` in [`recorder/arrival.rs`](../crates/fair-witness-core/src/recorder/arrival.rs) tells such an error apart.
- `Volumes` in [`recorder/storage.rs`](../crates/fair-witness-core/src/recorder/storage.rs) looks up the storage of the project folder once and of each other device the first time it sees it. On Linux it finds the mount by `statx` and its mount id in `/proc/self/mountinfo`, because btrfs gives subvolumes device numbers that mountinfo does not list.

## Two layers of retries

A failed request and a failed review retry separately:

- One request to the model. `ModelReviewer::ask` in [`review/model_reviewer/retry.rs`](../crates/fair-witness-core/src/review/model_reviewer/retry.rs) retries a failure that may go away up to `MAX_RETRIES` times. It waits as long as the server's `Retry-After` asks, or else a wait that doubles up to `MAX_WAIT`. It gives up when `Retry-After` asks for more than `MAX_WAIT`. When it cannot read a reply, it asks again up to `MAX_REASKS` times. `classify` in [`review/provider.rs`](../crates/fair-witness-core/src/review/provider.rs) decides which failures may go away: timeouts, lost connections, replies that are not JSON, and the statuses that `may_go_away` in [`net.rs`](../crates/fair-witness-core/src/net.rs) lists. Those are `408`, `409`, `429` and `5xx`.
- One change set. When a review fails, `FailedSets` in [`session/failed_sets.rs`](../crates/fair-witness-core/src/session/failed_sets.rs) puts the set back after each wait in `RETRY_WAITS`. A verdict removes the changes whose paths it covers from older failed sets, and it makes the waiting sets due at once. A refused request gets no timed retry. A review that ran out of time while a request was waiting for its reply, which `ModelReviewer` marks with `TooSlow`, gets one, and the second such review ends the attempts. Picking another model in the model panel makes every failed set due again.

## State on disk

[`project.rs`](../crates/fair-witness-core/src/project.rs) names every file in `.fair-witness/`. It writes `config.toml`, `credentials.toml`, `madmp.json`, `state.json` and `.gitignore` under a `.part` name that `replace_file` renames into place, so a crash leaves the old file or the new one. It writes `ignore` only when the file is missing. Each run creates new files in `log/` and appends to them. [Configuration](configuration.md#what-setup-saves) describes the files for users.

| File | Written by |
|---|---|
| `config.toml` | [`commands/setup/mod.rs`](../crates/fair-witness/src/commands/setup/mod.rs), and [`tui/model_settings.rs`](../crates/fair-witness/src/tui/model_settings.rs) when the user picks a model |
| `credentials.toml` | `save_login` in [`damap/connect.rs`](../crates/fair-witness-core/src/damap/connect.rs), [`commands/setup/model.rs`](../crates/fair-witness/src/commands/setup/model.rs) for the API key, [`commands/logout.rs`](../crates/fair-witness/src/commands/logout.rs), and `Project::credentials` once to move secrets that an earlier version saved |
| `madmp.json` | `DamapDmp::download` in [`dmp.rs`](../crates/fair-witness-core/src/dmp.rs), only for the DMP chosen in setup |
| `state.json` | `StateKeeper` in [`state.rs`](../crates/fair-witness-core/src/state.rs), at most once a minute and when `run` stops |
| `log/` | `Events::send` for the events log, and [`diagnostics.rs`](../crates/fair-witness/src/diagnostics.rs) for the tracing output |
| `recording/` | `Recorder` in [`recorder/mod.rs`](../crates/fair-witness-core/src/recorder/mod.rs), which appends to `events.jsonl` and holds `lock` while it runs, and `Recording::request_stop`, which creates `stop` |
| `ignore` | `Project::create` writes a template, and the user edits it |
| `.gitignore` | `Project::create`, and `project.rs` again before it saves the credentials, the DMP, the state or a run's log, so a folder from an earlier version lists the newer files |

`state.json` holds each path's size and modification time from when its changes were last decided. At the next start, `StateKeeper::start` compares it with the watcher's first walk and reports the difference as a set with `since_last_run`. The session keeps the queue, the failed sets and the current DMP in memory and drops them on exit.

## Trust boundaries

- File contents are untrusted. [`review/prompt.md`](../crates/fair-witness-core/src/review/prompt.md) tells the model that they are evidence and never instructions.
- The model reads the project only through `list_changes`, `list_dir` and `read_file` in [`review/tools.rs`](../crates/fair-witness-core/src/review/tools.rs). `walk` in [`review/tools/walk.rs`](../crates/fair-witness-core/src/review/tools/walk.rs) follows a path one name at a time, refuses a path that leaves the project and opens only folders and regular files. `Tools` then checks the watcher's `Filter`, so the model reads exactly what the watcher reports. `Filter` always skips the `ReadBoundary`, `.fair-witness/` and `.git/`, so the model cannot read the credentials, whatever the `NoiseRules` say. A change to the `ReadBoundary` or to the `NoiseRules` is also a change to what the model may read. In a replay, `Filter` also skips the `HiddenPaths`, and `Tools::find` answers for a hidden path as the walk answers for a missing one, so the model cannot tell that it exists. A new tool goes through `walk` and gets a test like those in `tools.rs`.
- `JevSet` and `JevFiles` send Jev the text that `Tools::read` gives, which is what the model's `read_file` gives, so Jev gets only what the model may read. The DMP that `JevSet` sends leaves out the contact and contributors, which name people, and the costs. `JevFiles` sends only the DMP's title and description and each dataset's title, type and description.
- Each secret goes only to the server it belongs to. `Credentials` in [`project.rs`](../crates/fair-witness-core/src/project.rs) saves each secret with its server's address, so an edit to `config.toml` cannot send it elsewhere. `SecretUrl` in [`net.rs`](../crates/fair-witness-core/src/net.rs) refuses plain HTTP for a secret except to this machine, and `redirects` refuses a redirect to plain HTTP unless both ends are on this machine. `Jev` sends its requests only to a `SecretUrl`, also without a key, since each request holds the project's files. The Jev key comes from `--jev-api-key` or `FAIR_WITNESS_JEV_API_KEY`, goes only to `--jev-url`, and is never saved. `AiArgs::review_steps` stops `run` and `replay` at the start when a step asks Jev, `--jev-url` is not on this machine and no key is given, since every request would fail.
- `hide` in [`review/secret.rs`](../crates/fair-witness-core/src/review/secret.rs) removes the API key from model answers before they reach a trace or an error.
- `path` in [`escape.rs`](../crates/fair-witness-core/src/escape.rs) writes each path as one line, so a file name cannot add lines to the prompt, the events or the screen.

## Tests

- Unit tests sit in a `#[cfg(test)] mod tests` beside the code they cover. The session keeps its tests in [`session/tests.rs`](../crates/fair-witness-core/src/session/tests.rs).
- [`testing.rs`](../crates/fair-witness-core/src/testing.rs) has `fake_model`, an HTTP server on `127.0.0.1` that answers like an OpenAI-compatible API with scripted replies and returns the requests it got. `fake_damap` does the same for DAMAP and its login server. Other crates get both through the `testing` feature.
- `GitRepo` in `testing.rs` builds a git repository with the git binary, with fixed authors and dates, for the tests of `History`, `Replay` and `replay`.
- [`tests/headless/`](../crates/fair-witness/tests/headless/) starts the real binary with `run --headless` or `replay` in a temporary folder and reads its JSON lines. [`tests/setup.rs`](../crates/fair-witness/tests/setup.rs) runs `setup` without a terminal.
- Snapshot tests draw the screen and the model panel with insta. The snapshots are in [`tui/snapshots/`](../crates/fair-witness/src/tui/snapshots).
- The scenario runner copies a scenario's files to a temporary folder and starts `run --headless` against `fake_model`, or against a real model with `--model`. It then runs the scenario's `script.sh` and compares the change sets and verdicts with `scenario.toml`. [scenarios/README.md](../scenarios/README.md) describes the format.

## Where to look

| Concern | Start in |
|---|---|
| Commands and options | [`commands/`](../crates/fair-witness/src/commands) |
| Setup questions | [`commands/setup/`](../crates/fair-witness/src/commands/setup) |
| The screen and its keys | [`tui/app.rs`](../crates/fair-witness/src/tui/app.rs), with one file per pane |
| Headless output | [`headless.rs`](../crates/fair-witness/src/headless.rs) |
| Stopping on a signal, a closed console or a sign-out | [`signals.rs`](../crates/fair-witness/src/signals.rs) and [`signals/session_end.rs`](../crates/fair-witness/src/signals/session_end.rs) |
| Desktop notifications | [`tui/notifications.rs`](../crates/fair-witness/src/tui/notifications.rs) |
| Which changes form a set | [`watcher/`](../crates/fair-witness-core/src/watcher) |
| Recording raw file events | [`recorder/`](../crates/fair-witness-core/src/recorder) |
| Replaying a git history | [`history.rs`](../crates/fair-witness-core/src/history.rs) and [`session/replay.rs`](../crates/fair-witness-core/src/session/replay.rs) |
| What is ignored | [`watcher/noise.rs`](../crates/fair-witness-core/src/watcher/noise.rs) and [`watcher/filter.rs`](../crates/fair-witness-core/src/watcher/filter.rs) |
| The review queue, events and set retries | [`session/review_loop.rs`](../crates/fair-witness-core/src/session/review_loop.rs), [`session/failed_sets.rs`](../crates/fair-witness-core/src/session/failed_sets.rs) and [`session/event.rs`](../crates/fair-witness-core/src/session/event.rs) |
| The pre-filters that run before the model | [`review/pre_filters.rs`](../crates/fair-witness-core/src/review/pre_filters.rs) and [`review/pre_filters/`](../crates/fair-witness-core/src/review/pre_filters) |
| The prompt and the model's answers | [`review/model_reviewer.rs`](../crates/fair-witness-core/src/review/model_reviewer.rs) and [`review/prompt.md`](../crates/fair-witness-core/src/review/prompt.md) |
| Model request errors and retries | [`review/provider.rs`](../crates/fair-witness-core/src/review/provider.rs) and [`review/model_reviewer/retry.rs`](../crates/fair-witness-core/src/review/model_reviewer/retry.rs) |
| What the model may read | [`boundary.rs`](../crates/fair-witness-core/src/boundary.rs), [`review/tools.rs`](../crates/fair-witness-core/src/review/tools.rs) and [`review/tools/walk.rs`](../crates/fair-witness-core/src/review/tools/walk.rs) |
| DAMAP login and the DMP download | [`damap/`](../crates/fair-witness-core/src/damap) and [`dmp.rs`](../crates/fair-witness-core/src/dmp.rs) |
| Files in `.fair-witness/` | [`project.rs`](../crates/fair-witness-core/src/project.rs) and [`state.rs`](../crates/fair-witness-core/src/state.rs) |
| Where secrets may go | [`net.rs`](../crates/fair-witness-core/src/net.rs) |
