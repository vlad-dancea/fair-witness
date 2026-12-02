# How reviews work

fair-witness watches a project folder and flags changes that contradict its data management plan (DMP) in [DAMAP](https://github.com/tuwien-csd/damap-backend). Each time files in the folder are created, changed, renamed or deleted, an AI model compares them with the DMP and tells you whether they are in line with it, for example when patient data lands in a project whose DMP says it holds no personal data.

## How changes become sets

Changes less than two seconds apart go into one set. In a folder that never stays quiet that long, such as during a long copy, a set ends a minute after its first change. Writes to a file that a program keeps open, such as a log, show up only once they pause for two seconds. Files that are not research data are left out, as described in [What is ignored](configuration.md#what-is-ignored).

A set of more than 50 changes is listed per folder instead, for you and for the AI, such as `created: 412 paths under data/raw/`. The AI can still ask for every changed path, 200 at a time.

Changes you make while the AI checks a set show up right away as sets of their own, and the AI checks them in turn, each verdict under its own set. A file that is gone by the time the AI gets to its set stays listed, and the AI is told that it can no longer be read.

## What the AI reads

To check its verdict, the AI only gets the DMP and the list of changed paths. When the names alone are not enough, it can list folders, 200 entries at a time, and read the first 16 KB of files. It cannot look outside the project folder or at what `run` ignores, such as `.fair-witness/`, as described in [What is ignored](configuration.md#what-is-ignored).

## When the DMP changes

Before each review, `run` downloads the DMP again, which takes a fraction of a second, so each set is checked against the plan as it is when its review starts. When the plan has changed, the header says so with the version the checks use from then on. Verdicts already given stay as they are, since each holds for the version it was given against, and the events log names that version for every review. An edit to the plan starts no review by itself, and earlier sets are not checked again.

## When a review fails

A set whose review failed is kept and reviewed again under its own number, and the line under it says when. The attempts come after 1, 2, 5, 15 and 15 minutes, the oldest set first, and newer sets are checked in the meantime. Any verdict shows that the API works again, so the waiting sets go at once. Each failing set gives one desktop notification, however many attempts it takes.

After the last attempt, or at once when the API refuses the request with a `4xx` status other than `408`, `409` or `429`, such as `401`, `403` or `404`, the line says that no more attempts come until you pick another model or start `run` again. Picking a model with `m`, also the same one, sends every waiting set again and starts its waits over. Quitting `run` ends the attempts, and what the waiting sets held comes back at the next start, as described in [While `run` is off](#while-run-is-off). In a folder that never ran `setup`, nothing is saved, so the line says that no more attempts come in this run and the changes stay unchecked.

A review reads the folder as it is then, so a verdict on a newer set also covers its paths in an older failed set. Those paths are not reviewed again, and when none are left, the older set says which verdict covers it. Sets never merge, so each number gets one verdict at most.

## When the folder moves

`run` also stops watching when the project folder or a folder above it is moved, renamed, deleted or replaced, and says so in the header and the Changes pane. Reviews still running or waiting, also of failed sets, are dropped, since they could no longer read the folder. To watch it again, start `fair-witness run` where the folder is now, or once a deleted folder is back. Their changes come back then.

## While `run` is off

`run` remembers what the folder looked like, as `state.json` in `.fair-witness/`. When it starts, it compares the folder with that, and what was created, changed or deleted since comes as a change set of its own, which the Changes pane marks:

```
since the last run:                                              #1
deleted: data/old.csv                                            #1
created: data/patients.csv                                       #1
changed: notes.md                                                #1
 ↳ contradicts the DMP (dataset[0].personal_data): The file holds
   names and diagnoses of patients, but the DMP says the project
   collects no personal data.
```

The AI checks it like any other set and is told that nothing watched the folder when these changes were made. The screen is up in the meantime, and the set comes when the comparison is done.

- A file counts as changed when its size or its modification time differs, also when that time is older, as `cp -p` or `rsync -t` leave it. A `touch` counts too. An edit that keeps both is not seen, since reading every file at each start could take very long.
- A file renamed while `run` is off shows up as deleted and created.
- The first `run` in a folder has nothing to compare with and reports nothing.
- `run` moves past a change only once its set has a verdict, so a set that failed, was still waiting or was being checked when `run` stopped comes back at the next start. All of it comes as one set, not with the old numbers. With no DMP or no model, nothing is checked, and `run` moves past a change as soon as it lists it.
- An edit made while the AI checks a set counts as new, also at the next start.
- `run` saves what it remembers at most once a minute and when it stops. If it is killed or the computer crashes, the next start at worst reports a change again.
- A rule added to `.fair-witness/ignore` while `run` is off does not make the files it skips look deleted. A rule taken back makes them count as created.
- When the saved state cannot be read, the Changes pane warns about it and `run` starts over from the folder as it is.

## When `run` starts

If `run` finds no DMP or no model, it still watches and lists changes, but does not check them. The header says so.

Before it watches, `run` asks the API once whether it takes the model and effort, with a request like the first of a review but cut off after one token. If the API refuses them, `run` stops with the API's message, which often names what the model takes, instead of failing every review later. If the API cannot be reached, answers that it is busy with `408 Request Timeout`, `409 Conflict` or `429 Too Many Requests`, or fails on its side, `run` starts anyway, and the header warns that the model could not be checked.

If DAMAP cannot be reached when `run` starts, `run` checks changes against the copy of the DMP it saved last time, in `.fair-witness/madmp.json`, and the header warns about it. This works only for the DMP chosen in `setup`, also when `--dmp` names it, and not for another DMP given with `--dmp`.

Once the screen is up, nobody is asked to log in and DAMAP failing never fails a review. When the DMP cannot be downloaded before a review within 20 seconds, because DAMAP does not answer or the saved login has expired, the review goes on with the last version it has, the header warns about it and the next review tries again. The warning goes away by itself once a download works, also after you log in again with `fair-witness setup` in another terminal, without restarting `run`.
