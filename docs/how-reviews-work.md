# How reviews work

fair-witness groups the changes in a project folder into change sets and has an AI model check each set against the project's DMP.

## How changes become sets

Changes less than two seconds apart go into one set. In a folder that never stays quiet that long, such as during a long copy, a set ends a minute after its first change. Writes to a file that a program keeps open, such as a log, show up only once they pause for two seconds. [`--debounce-ms`](commands.md#run-options) changes these times. [What is ignored](configuration.md#what-is-ignored) lists the files that `run` leaves out.

When a set has more than 50 changes, the Changes pane and the model get one line per folder instead, such as `created: 412 paths under data/raw/`. The model can still ask for every changed path, 200 at a time.

Changes you make while the model checks a set show up at once as new sets. The model checks them in turn, and each verdict appears under its own set. A file can be gone by the time the model gets to its set. The set still lists the file, and fair-witness tells the model that the file can no longer be read.

## What the model reads

The model gets the DMP as RDA DMP JSON, the JSON format of the RDA DMP Common Standard, with the plan under `dmp`. The model also gets the list of changed paths. When the names alone are not enough, the model can list folders, 200 entries at a time, and read the first 16 KB of files. It cannot look outside the project folder or at what `run` ignores, such as `.fair-witness/`.

`run` downloads the DMP from DAMAP's RDA export, `/api/rda/dmps/<id>`, which needs DAMAP 5.0.1 or later. DAMAP 5.0.0 has the export but fails it for a dataset over 2 GB. A file given with `--dmp-file` needs the same `dmp` object.

The export leaves out some of what a plan in DAMAP holds, so the model does not see it. Examples are the measures that protect personal and sensitive data, such as informed consent or pseudonymisation, and the plan-wide answers about legal restrictions.

## When the DMP changes

Before each review, `run` downloads the DMP again, which takes a fraction of a second. Each set is therefore checked against the plan as it is when its review starts. When the plan has changed, the header says so and names the version that the checks use from then on. Verdicts already given stay as they are, since each holds for the version it was given against. The events log names that version for every review. An edit to the plan starts no review by itself, and fair-witness does not check earlier sets again.

After `run` has started, it asks nobody to log in, and a DAMAP failure never fails a review. Before each review, `run` tries for up to 20 seconds to download the DMP, or to read the file that `--dmp-file` names. When that fails, such as when DAMAP does not answer or the saved login has expired, the review uses the last version `run` has. The header warns about it, and the next review tries again. The warning goes away once a download works. That includes a download after you log in again with `fair-witness setup` in another terminal, without restarting `run`.

## When a review fails

When a review fails, fair-witness keeps the set and reviews it again under its own number. The line under the set says when. The attempts come after 1, 2, 5, 15 and 15 minutes, oldest set first, and fair-witness checks newer sets in the meantime. A verdict on any set shows that the API works again, so fair-witness then reviews the waiting sets at once. Each failing set gives one desktop notification, however many attempts it takes.

fair-witness stops trying after the last attempt. It also stops at once when the API refuses the request with a `4xx` status other than `408`, `409` or `429`. Examples are `401`, `403` and `404`. The line then says that no more attempts come until you pick another model or start `run` again. Picking a model with `m` sends every waiting set again and starts its waits over, even when you pick the same model.

When you quit `run`, the attempts end. The changes of the waiting sets come back at the next start, as [While `run` is off](#while-run-is-off) describes. A folder that never ran `setup` has no saved state. There, the line says that no more attempts come in this run, and the changes stay unchecked.

A review reads the folder as it is at that time. A verdict on a newer set therefore also covers its paths in an older failed set. fair-witness does not review those paths again, and when none are left, the older set says which verdict covers it. Sets never merge, so each number gets one verdict at most.

### When a request fails

A review sends several requests to the API. When a request fails in a way that usually goes away, fair-witness sends it again within the same review. These failures count:

- `408 Request Timeout`, `409 Conflict`, `429 Too Many Requests` and any `5xx` status
- a connection that could not be made or broke off
- a request that timed out
- a reply that is not the API's JSON, such as a proxy's error page

Before each retry, fair-witness waits as long as the API asks with `Retry-After`. Without that header, it waits 2 seconds and doubles the wait each time, up to a minute. It sends each request up to 10 more times, which adds up to about 6 minutes. The debug pane shows each wait.

The review fails at once when the API asks to wait more than a minute, as for a daily quota. It also fails at once on any other status, such as `400`, `401`, `403` or `404`, because a retry would get the same answer.

fair-witness waits up to 5 minutes for each reply and sends a request that got none again. A whole review gets 10 minutes, waits included. When fair-witness cannot read a reply, such as a tool call that a small model wrote wrong, it asks again up to two times.

## When the folder moves

`run` stops watching when the project folder or a folder above it is moved, renamed, deleted or replaced. The header and the Changes pane say so. `run` drops the reviews still running or waiting, including those of failed sets, since they could no longer read the folder. To watch the folder again, start `fair-witness run` where it is now, or once a deleted folder is back. The changes of the dropped reviews come back then.

## While `run` is off

`run` remembers what the folder looked like, in `.fair-witness/state.json`. When it starts, it compares the folder with that state. What was created, changed or deleted since then comes as a change set of its own, which the Changes pane marks:

```
since the last run:                                              #1
deleted: data/old.csv                                            #1
created: data/patients.csv                                       #1
changed: notes.md                                                #1
 ↳ contradicts the DMP (dataset[0].personal_data → "yes"): The file
   holds names and diagnoses of patients, but the DMP says the
   project collects no personal data.
```

The model checks this set like any other, and fair-witness tells the model that nothing watched the folder when these changes were made. The screen opens before the comparison ends, and the set appears once the comparison is done.

- A file counts as changed when its size or its modification time differs. That holds even when the new time is older, as `cp -p` or `rsync -t` leave it. A `touch` counts too. An edit that keeps both the size and the time goes unseen, since reading every file at each start could take a long time.
- A file renamed while `run` is off shows up as deleted and created.
- The first `run` in a folder has nothing to compare with and reports nothing.
- `run` moves past a change only once its set has a verdict. A set that failed, was still waiting or was being checked when `run` stopped therefore comes back at the next start. Its changes join the one set of changes made while `run` was off, without their old numbers.
- With no DMP or no model, `run` checks nothing and moves past a change as soon as it lists it.
- An edit made while the model checks a set counts as a new change, and still does at the next start.
- `run` saves what it remembers at most once a minute and when it stops. If `run` is killed or the computer crashes, the next start at worst reports a change again.
- When the saved state cannot be read, the Changes pane warns about it and `run` starts over from the folder as it is.

[What is ignored](configuration.md#what-is-ignored) explains how a change to `.fair-witness/ignore` counts while `run` is off.

## When `run` starts

If `run` finds no DMP or no model, it still watches and lists changes but does not check them. The header says so.

Before it watches, `run` asks the API once whether it accepts the model and effort. The request is like the first of a review but stops after one token. If the API refuses, `run` stops with the API's message, which often names the efforts the model accepts. A wrong choice then fails once at the start instead of in every review.

`run` starts anyway when the API cannot be reached, fails on its side, or answers that it is busy with `408 Request Timeout`, `409 Conflict` or `429 Too Many Requests`. The header then warns that the model could not be checked.

If DAMAP cannot be reached when `run` starts, `run` checks changes against the copy of the DMP that it saved last time, in `.fair-witness/madmp.json`. The header warns about it. This works only for the DMP chosen in `setup`, even when `--dmp` names that DMP. It does not work for another DMP given with `--dmp`. A copy saved by a fair-witness version from before the RDA export is not used, and the next download replaces it.
