# Running from a script

Scripts and agents can run fair-witness without a terminal and without DAMAP. The [`run` options](commands.md#run-options) work with or without `--headless`.

With `--dmp-file`, `--ai-url` and `--model`, the folder does not need to be set up. `run` writes nothing into a folder that is not set up, so it keeps no log there and reports nothing from before it started:

```sh
fair-witness run --headless --project ~/research/my-project --dmp-file dmp.json \
  --ai-url http://localhost:11434/v1 --model qwen3:8b
```

```
{"time":"2026-10-23T13:48:20.104Z","event":"changes","set":1,"changes":[{"created":"data/patients.csv"}]}
{"time":"2026-10-23T13:48:20.105Z","event":"reviewing","set":1}
{"time":"2026-10-23T13:48:20.105Z","event":"trace","set":1,"trace":{"dmp_version":{"origin":"file","modified":"2026-10-20T08:15:00Z","hash":"ec89159f21fc"}}}
{"time":"2026-10-23T13:48:20.105Z","event":"trace","set":1,"trace":{...}}
{"time":"2026-10-23T13:48:24.913Z","event":"step","set":1,"step":"model","outcome":{"decided":{...}},"elapsed_ms":4808,"measures":{"tokens_in":9787,"tokens_out":212}}
{"time":"2026-10-23T13:48:24.913Z","event":"verdict","set":1,"step":"model","verdict":{"contradicts":true,"updates":[{"field":"dataset[0].personal_data","value":"yes"}],"explanation":"..."}}
```

Messages for people as `run` starts, such as which DMP it uses, go to stderr. Nothing more goes to stderr until `run` stops.

## Events

Each line on stdout is one event, the same as in the events log in `.fair-witness/log/`. Every event has the `time` and the `event` name. An event that belongs to a change set also has the set's number in `set`. Fields without a value are left out.

| `event` | Fields | When it comes |
|---|---|---|
| `changes` | `set`, `changes`, `since_last_run`, `commit` | A change set ended. Each entry of `changes` is `{"created":path}`, `{"changed":path}`, `{"deleted":path}` or `{"renamed":{"from":path,"to":path}}`. `since_last_run` is `true` on the set of changes made while `run` was off, as [While `run` is off](how-reviews-work.md#while-run-is-off) describes. `commit` is the id of the git commit that the set holds, and only `replay` gives it, as [Replaying a git history](#replaying-a-git-history) describes |
| `hidden` | `commit`, `paths` | A replayed commit changed only `paths` that `--hide` hides, besides files that are ignored, so it gets no set and no review. Only `replay` gives it, as [Hiding paths](#hiding-paths) describes |
| `reviewing` | `set` | A review of the set starts, for the first attempt and for each later one |
| `trace` | `set`, `trace` | The model's review did something, as the debug pane shows it. [Traces](#traces) lists them |
| `step` | `set`, `step`, `shadow`, `outcome`, `elapsed_ms`, `measures`, `details` | A step of the review ended on the set, after `elapsed_ms` milliseconds. [Steps](#steps) explains the fields |
| `verdict` | `set`, `step`, `verdict` | A step decided the set. `step` names it, and is `model` in a log from before there were other steps. `verdict` has `contradicts`, `explanation` and, for a contradiction, the `updates` the step proposes for the DMP. Each update is `{"field":path,"value":json}`: the maDMP field, such as `dataset[0].personal_data`, and the value that makes the DMP describe the folder again. A dataset the DMP does not list comes as the field `dataset[n]`, with n the number of datasets in the DMP, and the dataset object as its value. A verdict without a contradiction has no `updates` |
| `review_failed` | `set`, `error`, `attempt`, `retry_in_ms` | A review failed. `attempt` counts the failed attempts at the set from 1. [How a set ends](#how-a-set-ends) explains `retry_in_ms` |
| `settled` | `set`, `by` | The verdict on the newer set `by` covers all that was left of this failed set |
| `watch_errors` | `set`, `errors` | Watching failed for some folders, or the system dropped events, so changes may go unseen. [Troubleshooting](troubleshooting.md) lists the causes. Watching goes on, unless the system stopped watching the project folder itself. Then a `watch_stopped` event comes after this one, or without it. The changes that `run` finds by looking through the folder again come in the next set. `set` is the number of the set before them, or 0 before the first set |
| `watch_stopped` | `error` | Watching ended, as [Stopping and exit codes](#stopping-and-exit-codes) describes. `run` stops after this event |
| `log_stopped` | `error` | The events log could not be written. It holds no events from then on |
| `state_problem` | `error` | The saved state of the folder could not be read or written. `error` says what that costs. Watching goes on |
| `dmp_status` | `status`, `version`, `warning` | The DMP version, the line that names the DMP, or the problem with the DMP changed. [Following the DMP](#following-the-dmp) explains the fields |

`changes` events for later sets can come while an earlier set is under review, because fair-witness reviews the sets one after another.

### Paths

Paths are relative to the project folder. They are written as the Changes pane and the model see them, so that every name fits on one line and none is lost:

- `/` between folders, on every system
- a backslash in a name as `\\`
- line breaks and other control characters as `\n`, `\r`, `\t` or `\u{1b}`
- a byte that is not UTF-8 as `\xe9`

JSON then doubles each backslash, as in `{"created":"latin1-\\xe9t\\xe9.csv"}`.

### Traces

The `trace` of a `trace` event is an object with one key, the kind of trace. A trace that holds only text has a string as its value, as in `{"failed":"..."}`.

| Trace | Fields | What it is |
|---|---|---|
| `dmp_version` | `origin`, `modified`, `hash` | The version of the DMP the review uses. It is the first step of every review |
| `setup` | `system`, `dmp`, `tools` | What the model gets before any change: the system prompt, the DMP and the tools it may call. It comes only when it differs from the last one |
| `model` | `model`, `effort` | The model the review asks. It comes only when it differs from the last one |
| `prompt` | text | The first message of the review, without the DMP |
| `sent` | text | A later message to the model, such as a reminder to give the verdict |
| `request` | `turn` | The conversation so far goes to the model |
| `rate_limited` | `turn`, `retry`, `wait_ms`, `body` | The API answered `429 Too Many Requests`, so fair-witness sends the request again after `wait_ms` milliseconds |
| `retrying` | `turn`, `retry`, `wait_ms`, `why` | The request failed in another way that may go away, so fair-witness sends it again after `wait_ms` milliseconds. `retry` counts on from the retries of `rate_limited` |
| `effort_not_allowed` | `turn`, `body` | The API asked to name the effort in `allowed_openai_params`, as LiteLLM does, so fair-witness sends the request again with that field |
| `reply` | `turn`, `reasoning`, `texts`, `calls`, `stop_reason`, `tokens_in`, `tokens_out`, `elapsed_ms` | The model's reply, with how long it took |
| `tool_result` | `name`, `output`, `failed` | What a tool call returned. `failed` is `true` when `output` is the error the model gets |
| `failed` | text | Why a request or the whole review failed |

[When a request fails](how-reviews-work.md#when-a-request-fails) describes when fair-witness sends a request again.

### Steps

Each step of a review sends a `step` event when it ends. The steps that `--pre-filters` names run first, in its order, and `jev-files` by default, as [Pre-filters](how-reviews-work.md#pre-filters) describes. The model is the last step, named `model`, and runs on every set unless a step before it decides. A step before it that fails passes the set on, like one that leaves it undecided. The model's `step` event comes after its traces.

- `outcome` is `{"decided":verdict}` with a verdict like that of the `verdict` event, `{"undecided":{"finding":"..."}}` when the step leaves the set to the next step, or `{"failed":"..."}`. A finding goes to the log alone, never to the model.
- `shadow` is `true` for a step in shadow mode. Such a step runs at the same time as the model, which starts as it would without it, so the model gets the same messages. Its verdict decides nothing, its finding goes nowhere, and its failure fails nothing. The `verdict` event waits until the step ends.
- `measures` holds numbers that the step measured, by name. The `model` step gives `tokens_in` and `tokens_out`, which add up the tokens of its replies. The `jev-set` and `jev-files` steps give `tokens_in`, `tokens_out` and `cost_usd`, the price OpenRouter charged in US dollars, summed over their requests. `jev-files` also gives `requests`, the requests that got an answer or failed.
- `details` holds what a step logs beyond its outcome and measures. It is an object with one key, the step's name in snake case. Only `jev-set` and `jev-files` give it.
- A step other than the model that gives no answer within 60 seconds fails.

The hidden `--shadow <STEP>` option of `run` and `replay` adds a step in shadow mode, for a study that compares what a step would decide with the model's verdicts. Repeat it for more steps. The steps are `file-types`, `jev-set` and `jev-files`. A step cannot both decide and run in shadow mode, so to study the default step, pass `--pre-filters=none --shadow=jev-files`. `file-types` is the pre-filter by file type in [`review/pre_filters/file_types.rs`](../crates/fair-witness-core/src/review/pre_filters/file_types.rs). It would decide that a set does not contradict the DMP when each change creates or changes analysis code, notes, figures or folders, or is a rename that keeps the file type. A deletion never clears a set, since a deleted folder comes as one change without its files. `CLEARED_KINDS` there lists the extensions of each kind.

The step `jev-set` in [`review/pre_filters/jev/set.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/set.rs) asks TypeSafe's Jev decision model, through OpenRouter, whether the set contradicts the DMP. Jev gets the DMP without its contact, contributors and costs, one line per change in the words of the model's `list_changes`, and what the model's `read_file` gives for each changed file that the model may read. The question comes with criteria for yes and no, taken from the rules the model gets: data of a kind, format, size or sensitivity that the DMP does not describe contradicts it, and notes, scripts, drafts, figures and documentation do not. Jev answers with the probability of a contradiction. The step would clear the set when the probability of no contradiction is at least 0.9, and otherwise leave it to the model. It never finds a contradiction itself.

A request to Jev holds at most 32,000 bytes, because a larger one runs in TypeSafe's long-context mode, which is slower and less accurate. The step splits what the plan, the changes and the question leave of the 32,000 bytes evenly among the files. A file that needs less than its share leaves the rest to the others. A file cut to its share ends with a line such as `[cut to fit Jev's request: showing 15416 of 16384 bytes]`, and keeps at least its first character. When the request would not hold the start of each file, the first character and that line, the step passes the set on without asking Jev. When the plan and the changes alone are too large, it reads no file. After an answer of 429, 502 or 529 it sends the request again, at most twice, unless the answer asks it to wait past 20 seconds from its first request. Any other error fails the step. The `details` of a `jev-set` event come also when the step fails or passes the set on:

```
{"event":"step","set":3,"step":"jev-set","shadow":true,"outcome":{"decided":{...}},"elapsed_ms":410,"measures":{"tokens_in":288,"tokens_out":3,"cost_usd":0.000012},"details":{"jev_set":{"threshold":0.9,"request_bytes":2154,"retries":0,"decision":{"id":"gen-dec-1","model":"typesafe/jev-1.14-20261014","provider":"TypeSafe","answers":{"contradicts":{"type":"noul","noul":0.03}}}}}}
```

- `threshold` is the probability of no contradiction from which the step clears a set.
- `request_bytes` is the size of the request the step sent. When the request would not hold the start of each file, it is larger than 32,000 bytes. It is then the size of the request without files when that is already too large, and else of the request with each file cut to its first character and the line of the cut.
- `cut` lists each file that was cut to fit, with its `path`, the bytes of its text that went out as `sent` and the bytes that `read_file` gave as `read`. It is left out when no file was cut.
- `retries` counts the requests the step sent again.
- `decision` is Jev's answer, when one came. `model` names the version of Jev that answered. `answers.contradicts` is `{"type":"noul","noul":p}`, where `p` is the probability of a contradiction, or `{"type":"refusal"}` when Jev refused, which passes the set on. An analysis can compute the outcome for another threshold from `p`.

The step `jev-files` in [`review/pre_filters/jev/files.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/files.rs) asks Jev about each changed file on its own and checks the answers against the DMP in code. It sends one request per file, at most eight at a time. The state holds the file's path, how it changed, the old path of a renamed file, and what `read_file` gives for it. When the file's extension is one of the `CLEARED_KINDS` of `file-types`, Jev is asked only which kind of file it is: data, other, notes, code or figure. A notes file is also asked whether it states the terms under which data or code may be accessed or reused. Any other file may be data. Its request also holds the DMP's title and description and the name, type and description of each dataset. Jev is asked whether the file holds data of one of the datasets, which dataset, when there are two or more, and, for text, whether the file identifies people directly. Whether a dataset holds personal or sensitive data, how it is shared and its formats and sizes stay out of the request, because the rules check them.

The rules in [`review/pre_filters/jev/files/rules.rs`](../crates/fair-witness-core/src/review/pre_filters/jev/files/rules.rs) read only the options Jev chose, where yes means a probability of yes of at least 0.5, so they fire the same at every threshold:

| Rule | Fires when |
|---|---|
| `file-type` | Jev's kind is `other`, or code, notes or figure without the extension of that kind, or data with such an extension. A deletion also fires it. |
| `declared-terms` | A notes file states terms of access or reuse, by Jev's answer or because it holds a word such as `licence`, `cc by`, `open data` or `without registration`. |
| `no-dataset` | The file is data, and the DMP has no dataset or Jev says that the file belongs to none. |
| `guarded-dataset` | The file is data of a dataset whose `personal_data` or `sensitive_data` is anything but `no`, or whose distributions are all `closed`. |
| `format` | The file is data, and no `format` of its dataset's distributions names its media type or extension. |
| `identifiers` | The file is data, and Jev says that it identifies people directly. |
| `unread` | Jev did not read the change: a folder that cannot be listed, a rename of a folder, a path gone by the time of the review, or a file that `read_file` refuses. |
| `size` | The files of one dataset that match its formats add up to more bytes than its largest `byte_size`. |

A new folder that can be listed fires no rule, since its files come as changes of their own. Jev is not asked about a text file that holds only whitespace, such as a `.gitkeep` that keeps a folder in git. Such a file holds nothing that a DMP covers, so it does not keep the set from being cleared. The step would clear the set when no rule fires, Jev answered about every file it could read, and each answer's chosen option has a probability of at least 0.9. For a yes or no question that is the probability of yes or of no, whichever is larger. Otherwise it leaves the set to the model. A file whose request would not hold the start of the file is not asked. Neither is a file that may be data when the DMP has more than 255 datasets, nor a file whose answer has not come 50 seconds after the step started. When reading the changes takes that long, no file is asked, and only a deletion fires a rule. Each keeps the set from being cleared, as a refusal does. A file that fits only in part is cut as in `jev-set`. A failure of a request fails the step, as in `jev-set`, and the `details` still hold the files answered before it:

```
{"event":"step","set":5,"step":"jev-files","shadow":true,"outcome":{"undecided":{"finding":"the rule declared-terms fires on release/README.md"}},"elapsed_ms":620,"measures":{"requests":1,"tokens_in":910,"tokens_out":6,"cost_usd":0.00004},"details":{"jev_files":{"threshold":0.9,"datasets":["dataset 1: Anonymised recovery measurements"],"files":[{"change":{"created":"release/README.md"},"ext_kind":"notes","read":"text","formats":["text/plain"],"size":712,"request_bytes":3120,"decision":{"model":"typesafe/jev-1.14-20261014","answers":{"kind":{"type":"choice","choice":"notes","confidence":0.98,"probabilities":{"data":0.0,"other":0.01,"notes":0.99,"code":0.0,"figure":0.0}},"terms":{"type":"noul","noul":0.03}}},"fired":[{"rule":"declared-terms","via":"text"}]}]}}}
```

- `datasets` holds the names that Jev gets for the DMP's datasets, such as `dataset 2: Interview transcripts`. The name at index `i` is that of `dmp.dataset[i]`.
- `files` holds one entry for each change, in the order of the changes. `ext_kind` is `code`, `notes` or `figure` when the extension is one of the `CLEARED_KINDS`. `read` is `text`, `binary`, `deleted`, `folder`, `gone`, `late` when reading the changes ran past the step's 50 seconds, or `{"failed":"..."}` with why `read_file` gave nothing. `formats` holds the media types of the file, which the `format` rule compares. `size` is its size in bytes. `cut` is as in `jev-set`. `request_bytes` and `retries` describe the request about the file. `decision` is Jev's answer. `dataset` is the index of the dataset that the rules take the file to belong to. `unasked` says why a file that could be read, or a `late` one, was not asked: `{"too_large":{"bytes":n}}`, `too_many_datasets` or `deadline`, which a `late` file always has, each of which keeps the set from being cleared, or `blank`, which does not. `fired` lists the rules that fired on the file, each with the `dmp_field` it checks when there is one, and for `declared-terms` with `via`: `jev`, `text` or `both`.
- `fired` beside `files` holds the rules that fired on the set as a whole, which is only `size`.
- `clears_up_to` is the highest threshold at which the step would clear the set. It is the lowest probability of an answer's chosen option, or 1 when no file was asked. It is left out when no threshold clears the set. An analysis clears a set at a threshold `t` when `clears_up_to` is at least `t`.

`jev-set` and `jev-files` ask Jev at `--jev-url <URL>`, or `FAIR_WITNESS_JEV_URL`, the base URL of OpenRouter's System One API, `https://openrouter.ai/api/v1` by default, or of a proxy that adds the key. `--jev-api-key`, or `FAIR_WITNESS_JEV_API_KEY`, gives the key, which goes only to `--jev-url`. Without a key, `run` and `replay` stop at the start unless `--jev-url` is on this machine, as [Jev's API key](configuration.md#jevs-api-key) describes. Each request holds the project's files, so `--jev-url` must use HTTPS unless the server is on this machine. For the same reason each request lets only OpenRouter's endpoint `typesafe/zdr` answer, which has zero data retention, whatever the account allows. OpenRouter's other endpoint for Jev may keep requests. The request also sets `zdr`, so OpenRouter refuses it should `typesafe/zdr` start keeping data.

A set that is reviewed again runs its shadow steps again, so it can have more than one `step` event from a shadow step. The `verdict` goes with the `step` events after the set's last `reviewing` event.

## How a set ends

A set ends with one of these events:

- a `verdict`
- a `settled` event, as in `{"event":"settled","set":1,"by":3}`
- a `review_failed` without `retry_in_ms`

A `review_failed` with `retry_in_ms`, as in `{"event":"review_failed","set":1,"error":"...","attempt":1,"retry_in_ms":60000}`, does not end the set. fair-witness reviews the set again that many milliseconds after the event, or sooner when any set gets a verdict. Another `reviewing` event follows, and in the end one of the three events above. A script that stops waiting for a set at a `review_failed` should check for `retry_in_ms`.

After a `review_failed` without `retry_in_ms`, a run without a screen makes no further attempt, so the changes stay unchecked by that run. On the screen, fair-witness reviews the set again only when you choose a model with `m`. In a folder that is set up, the changes come back in the first set of the next start. [When a review fails](how-reviews-work.md#when-a-review-fails) gives the times between attempts.

Without a DMP or a model, `run` lists the changes but checks none, so no set gets a `verdict` or a `review_failed`. Logs written before `attempt` and `retry_in_ms` existed have neither field. Read such a `review_failed` as a first attempt with no further one.

## Following the DMP

The first `trace` of each review is a `dmp_version`. It names the version of the DMP that the review uses, in these fields:

- `origin`: `downloaded`, `saved_copy` or `file`
- `modified`: when the plan last changed, as `dmp.modified` says. A file may leave it out
- `hash`: the first 12 hexadecimal digits of the SHA-256 of the text the model gets. That text is the JSON written out again, so whitespace in a file does not change the hash.

A `dmp_status` event comes when the version, the line that names the DMP, or the problem with the DMP changes, as in `{"event":"dmp_status","status":"Comparing changes with project #3 - Soil samples.","version":{...}}`. A `dmp_status` with a `warning` says that `run` could not fetch the DMP, or fetched it but could not save its copy. An example of a failed fetch is a file that is not valid JSON because it is half saved. The reviews then go on with the last version, as [When the DMP changes](how-reviews-work.md#when-the-dmp-changes) describes. The warning comes again only when it says something else. The next `dmp_status` without a `warning` says that fetching works again.

## Stopping and exit codes

`--headless` stops and exits with 0 when stdin closes, on `Ctrl+C` or on SIGTERM, even while it is still starting. On Windows, it also stops when its console window closes, the user signs out or Windows shuts down. It exits with 1 instead when nothing reads stdout and it cannot write out the events it has within 2 seconds. While it runs, at most 1,000 events wait to be written. When stdout is not read fast enough to catch up for 30 seconds, `run` stops and exits with 1 as well. [Exit codes](commands.md#exit-codes) lists the other cases.

`--headless` never asks you to log in to DAMAP. When the saved login has expired as `run` starts, `run` falls back to the saved copy of the DMP, or fails if there is none. When the login expires later, the reviews go on as [When the DMP changes](how-reviews-work.md#when-the-dmp-changes) describes.

When `run` stops, it drops the failed sets that still wait. In a folder that is set up, their changes come back at the next start. `run` also stops when the project folder or a folder above it is moved, deleted or replaced. It stops too when it cannot watch the folder again after the system dropped events, and when the system stops reporting file events in the project folder. Windows does that when it cannot read the changes in the folder, such as when the network drive the folder is on disconnects. Before `run` stops for the system, it waits two debounces for the changes the system reported before. A change in a folder that `run` can no longer read may go unseen or show as a deletion. When `run` finds the folder gone before the system says why, it stops as for a deleted folder. In each case it prints a `watch_stopped` event with the same error that stderr shows.

## Replaying a git history

`fair-witness replay` prints the events of a git repository's history, with the same kind of lines on stdout as `run --headless`. Each commit becomes one change set, so a script can review a finished history instead of a folder that changes. Two runs on the same repository and range print the same sets, since no timing decides what a set holds:

```sh
fair-witness replay ~/research/my-project --from v1.0 --to v2.0 --dmp-file dmp.json \
  --ai-url http://localhost:11434/v1 --model qwen3:8b
```

```
{"time":"2026-11-12T09:14:02.511Z","event":"changes","set":1,"changes":[{"created":"data/patients.csv"}],"commit":"4730b84c1d2e0f6a9b83c5d7e1f20a4b6c8d9e0f"}
{"time":"2026-11-12T09:14:02.511Z","event":"reviewing","set":1}
```

`replay` clones the repository into a temporary folder, never writes into the repository, and removes the clone when it ends. It needs git 2.32 or later on the `PATH`, since `replay` sets `GIT_CONFIG_GLOBAL` to keep your git configuration out of the sets, and earlier versions ignore that variable. The reviews read the files of the commit being replayed, in a folder without a `.git`, so the model cannot read the history or the commits to come. `replay` checks out the next commit only after the set before it is decided.

Before the events, stderr says `Replaying 12 commits of ~/research/my-project`, and then which DMP the reviews use. When `<repo>` is a URL, `replay` leaves the user name and password out of that line and of its errors, so `https://user:token@host/x.git` shows as `https://host/x.git`. Without `--dmp-file` and a model, `replay` prints the sets only, and stderr says that the changes are not checked.

### What a set holds

A set holds what one commit changed, so it can differ from the sets that `run` would have reported while people worked on the files, which depend on when they saved.

- `replay` follows the first parent of each commit, as `git rev-list --first-parent` does. A commit on a side branch gets no set of its own. The merge commit that brought it in gets one set against its first parent, so the set lists what the merge added to that line.
- `--from` and `--to` take any revision git knows, and the commits are those that `git rev-list --first-parent from..to` lists. A commit that can be reached from `--from` is not replayed, also through the second parent of a merge. Git looks for the revision in the clone, which has the branches and tags of the repository but no remote-tracking branches such as `origin/main`.
- A commit's changes are those against its first parent. The first commit of the history is measured against an empty folder, so it creates every file.
- Git finds renames, and counts a file as renamed when at least half of its content matches. Git looks for renames with changed content only in a commit that deletes and creates fewer than about 1,000 files each. A larger commit shows those renames as deletions and creations. It still shows renames of unchanged files as renames.
- A set names files and never folders. A live set can name a new folder, such as `data`, but a replayed set names the files in it.
- A commit gets no set, and no number, when none of its changes names a path that `replay` keeps. That holds for an empty commit and for a commit that only changes ignored files, such as `.venv/`. Sets are numbered from 1 in order.
- `replay` ignores what [`run` ignores by default](configuration.md#what-is-ignored), including `.fair-witness/`, folders tagged as caches and Python virtual environments, and reads no `.fair-witness/ignore` from the repository. A rename into or out of what is ignored is a creation or a deletion, as in a live set. The files of the commit decide what it creates or changes, and the files of the commit before decide what it deletes, so a commit that deletes a cache or a virtual environment reports no deletions.
- A submodule is not a file of the folder, so no set names it, also when its commit changes. A file that becomes a submodule is a deletion, and a submodule that becomes a file is a creation.
- A symlink and a binary file are files like any other.
- Git LFS files appear as the pointer files that git stores, since `replay` reads no LFS setup.
- `replay` ignores the global and system git configuration, the attributes file of your user and the git variables of a calling process, such as `GIT_DIR`. The same repository gives the same sets and the same files on every machine with the same git version.

### Hiding paths

`--hide` and `--hide-file` keep paths away from the reviews, such as a copy of the DMP that a project keeps among its files, from which the model could read the answer instead of finding it. Each pattern has the syntax of a `.gitignore` line and is matched against the path in the repository. `plan/` hides every folder named `plan` and what it holds, `/plan/` only the one at the top, and `*madmp*.json` every file with such a name. A `!` pattern takes a path back from an earlier pattern, unless a folder above it is hidden. It cannot take back what `replay` ignores anyway.

```sh
fair-witness replay ~/research/my-project --dmp-file dmp.json --hide 'docs/dmp/' --hide-file hidden.txt
```

A hidden path is left out of every set, as an ignored path is. A rename into a hidden path is a deletion, and a rename out of one is a creation. `list_changes` and `list_dir` never show a hidden path, and `read_file` answers for one as for a path that does not exist. Jev's pre-filters read the files through the same rules, so no request to Jev holds one either. A commit that changed only hidden paths gets no set. Instead `replay` prints a `hidden` event with the commit and the hidden paths it changed, so a script can count those commits:

```
{"time":"2026-11-12T09:14:05.204Z","event":"hidden","commit":"9c1f0e2a7b3d4c5e6f708192a3b4c5d6e7f80912","paths":["docs/dmp/final-madmp.json"]}
```

Before the events, stderr names the patterns in their order as a JSON list, such as `Hides the paths that these patterns match: ["docs/dmp/","*madmp*.json"]`, so the replay can be run again with them. A pattern that is not valid stops `replay` before it clones, with exit code 2.

A file that copies a hidden file's text under another name is not hidden. `run` has no `--hide`, because it reads `.fair-witness/ignore`, whose rules leave paths out of the sets and the reviews in the same way.

### Verdicts

With a DMP and a model, a set that fails its review is tried again in place, after the waits that [When a review fails](how-reviews-work.md#when-a-review-fails) lists, before the next commit is checked out. The `review_failed` events say when. A refused request, a second review that ran out of time while the model was answering, or a set that runs out of attempts, ends with a `review_failed` without `retry_in_ms`, and `replay` goes on with the next commit. A replay gives no `settled` events, since each set keeps its own verdict.

### Stopping and exit codes

`replay` ends by itself after the last commit's set is decided, with exit code 0. A closed stdin does not stop it, so a script can run it with `</dev/null`. `Ctrl+C` or SIGTERM stops it once the git command in progress ends, with exit code 0. On Windows, so do closing its console window, signing out and shutting down. `replay` removes the clone before it exits.

It exits with 2 before it prints an event when it cannot start. Examples are a repository that cannot be cloned, a revision git does not know, a DMP file that cannot be read, a model the API refuses, or `--dmp-file` without a model. It exits with 1 after a `watch_stopped` event, which `replay` prints when git cannot check out or read a commit, and when nothing reads its events, as for `run`. It also exits with 1, and prints no event, when a bug in `replay` stops it before the last commit, so that a script never takes the events it got for a whole history.

## API keys

With an `--ai-url` other than the one chosen in `setup`, pass its key with `--api-key`. The saved key goes only to the API it was saved for. A model chosen with `m` for such an API is used until you quit but not saved. `run` exits with 2 before it sends anything when a key would go over plain `http://` to another machine, as [Plain HTTP](configuration.md#plain-http) explains.
