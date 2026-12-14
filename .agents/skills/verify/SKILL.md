---
name: verify
description: Drive fair-witness the way a researcher does and capture proof, without an API key. Covers `fair-witness setup` against TU Wien's DAMAP, the full-screen `run` in tmux, `run --headless` and the scenario runner, all with the fake model. Use to prove a change to what users see, type or get back, beyond what `mise run check` covers.
---

# Verify fair-witness as a user

`drive.sh` next to this file does the steps below. Run it from the repository root as
`.agents/skills/verify/drive.sh`. Each verification run gets its own folder under `/tmp`, which
holds the project, the fake models it started, a tmux server on its own socket and the evidence.
Two runs never share any of these, so runs can go side by side.

The fake model is `fair_witness_core::testing::fake_model`, served on its own by the example
`crates/fair-witness-scenarios/examples/fake-model.rs`. It answers one request per argument in
order and exits after the last:

- `models` answers the model list that `setup` and the `m` panel ask for, with one model, `fake`.
- `check` answers the model check that `setup` and `run` make once as they start.
- A JSON object, such as `{"contradicts":false,"explanation":"Fits the plan."}`, is the verdict on
  the next change set. `updates`, a list of
  `{"field":...,"value":...}`, is optional.

## Launch

```sh
.agents/skills/verify/drive.sh build       # the binary, the scenario runner and the fake model
RUN=$(.agents/skills/verify/drive.sh new)  # prints the run folder, with project/ and evidence/
```

Build again after every source change. There is no server to keep alive. Each journey starts its
own `fair-witness` and fake model in `$RUN`.

## Doctor

```sh
.agents/skills/verify/drive.sh doctor "$RUN"
```

It prints the binary's version, the checkout and how many files differ from its commit, a
`STALE` line when sources changed after the build, the tmux sessions of this run with their exit
codes, the fake models still waiting and whether TU Wien's DAMAP answers. Run it first whenever a
journey does something unexpected. A `STALE` line means the binary is not the code under test.

## Drive

Read [features/README.md](features/README.md) and the file for the feature you changed. The
surfaces are:

- `fair-witness run --headless` with `--dmp-file` and the fake model, for events, verdicts and
  exit codes. It needs no DAMAP and no terminal.
- The scenario runner, for how the watcher groups a sequence of changes into sets. Write the
  sequence as a scenario in `$RUN/scenarios/edge-cases/<name>/` in the format of
  `scenarios/README.md`, then run
  `cargo run -q --locked -p fair-witness-scenarios -- --scenarios "$RUN/scenarios" --output "$RUN/evidence/scenarios"`.
  It exits with 0 only when every set matched.
- `setup` and the full-screen `run` in tmux, through `drive.sh tui`, `keys` and `look`. They
  download the DMP from TU Wien's DAMAP, logged in as `user` with password `user`.

## Evidence

Everything goes into `$RUN/evidence/`. `drive.sh look` saves each screen it prints there with
`[running]` or `[exited <code>]` at the end, and each fake model writes the first line of every
request it got to `fake-<n>-requests.txt`. Headless journeys redirect stdout and stderr there.

A proof has the action and the state after it: the screen before and after a key, the
`changes` event and the `verdict` event, the request lines the fake model got. Check side effects
in the project as well, such as `.fair-witness/config.toml` after `setup`, `state.json` and
`log/` after `run` in a set-up folder, and no `.fair-witness/` at all after a headless run in a
folder that never ran `setup`. Name the commit you drove, from `doctor`.

The fake model proves what fair-witness does with a model's answers, not how well a model judges.
These need the maintainer's API key and stay unverified here, so say so in the report:

- what a real model answers, its tool use and its accuracy (`mise run scenarios -- --model`)
- rate limits, retries and errors that a real API sends
- the browser login of a DAMAP that offers it, since TU Wien's offers only username and password
- desktop notifications, which `drive.sh tui` sends to a bus that does not exist so that they do
  not reach the maintainer's desktop. The diagnostics log and the Changes pane show the attempt.

## Cleanup

```sh
.agents/skills/verify/drive.sh cleanup "$RUN"
```

It logs out of DAMAP if the project has a saved login, which ends the session on the server,
stops this run's tmux server and stops the fake models it started, by the PID it recorded and
only after checking the command line. It leaves `$RUN` and its evidence in place. Run it after
every journey, including failed ones.

## Helpers

`drive.sh` with no arguments prints its usage:

```
drive.sh build
drive.sh new
drive.sh doctor  RUN
drive.sh fake    RUN REPLY...          (REPLY: models, check or a verdict as JSON)
drive.sh tui     RUN NAME COMMAND...   (in RUN/project, with fair-witness on PATH)
drive.sh keys    RUN NAME KEY...       (tmux send-keys; -l TEXT types literal text)
drive.sh look    RUN NAME [LABEL]      (prints the screen and saves it in RUN/evidence)
drive.sh cleanup RUN
```

`fake` prints the URL to pass as `--ai-url`. `tui` starts `COMMAND` in a 100 by 30 tmux window
that stays open after the command exits, so `look` can still read it and its exit code.
