# Watch headless

`fair-witness run --headless` prints each event as a line of JSON on stdout, prints messages for
people to stderr and stops when stdin closes. With `--dmp-file` and the AI flags it needs no
`setup` and no DAMAP. `docs/scripting.md` is the reference for its events and exit codes.

## Sub-features

- `headless-events`: `changes`, `reviewing`, `trace` and `verdict` for each set, with `time`.
- `headless-unset`: in a folder that never ran `setup`, it writes nothing into the folder.
- `headless-exit`: 0 when stdin closes, 2 when it cannot start, 1 when watching fails.
- `headless-sets`: how a sequence of changes becomes sets, through the scenario runner.

## How to get to it (user POV)

- A script or an agent runs `fair-witness run --headless --project <dir> --dmp-file <file>
  --ai-url <url> --model <model>` and reads stdout.

## Driving it with drive.sh

Preconditions: `drive.sh build` ran and `doctor` shows no `STALE` line.

- **Folder and DMP.** `mkdir "$RUN/headless"`, a folder that never ran `setup`, and
  `printf '%s\n' '{"dmp": {"title": "Soil samples", "dataset": [{"personal_data": "no"}]}}' > "$RUN/dmp.json"`.
- **Verdict.** `URL=$($D fake "$RUN" check '{"contradicts":true,"updates":[{"field":"dataset[0].personal_data","value":"yes"}],"explanation":"Patient names, but the DMP says no personal data."}')`, then
  `(sleep 3; printf 'name\nAnna Gruber\n' > "$RUN/headless/patients.csv"; sleep 5) | target/debug/fair-witness run --headless --project "$RUN/headless" --dmp-file "$RUN/dmp.json" --ai-url "$URL" --model fake --pre-filters=none --debounce-ms 200 > "$RUN/evidence/events.jsonl" 2> "$RUN/evidence/stderr.txt"; echo "exit $?"`.
  It prints `exit 0`. `events.jsonl` has `changes` with `{"created":"patients.csv"}`, then
  `reviewing`, `trace` lines and the `verdict` with the fake's JSON. `stderr.txt` has
  `Watching <project>` and `Comparing changes with the DMP in <file>.` `$RUN/headless` holds only
  `patients.csv`, no `.fair-witness/`.
- **Cannot start.** `target/debug/fair-witness run --headless --project "$RUN/headless" --dmp-file "$RUN/dmp.json" --ai-url http://127.0.0.1:9/v1 </dev/null; echo "exit $?"`
  prints `error: no model chosen for http://127.0.0.1:9/v1; pass --model` and `exit 2`.
- **Sets.** Write `$RUN/scenarios/edge-cases/<name>/` with `scenario.toml`, `dmp.json` and
  `script.sh` as `scenarios/README.md` describes, then
  `cargo run -q --locked -p fair-witness-scenarios -- --scenarios "$RUN/scenarios" --output "$RUN/evidence/scenarios"`.
  It prints `pass  <name>  <n> of <n>` and exits 0, and
  `$RUN/evidence/scenarios/<time>/fake/<name>-1.jsonl` holds the events. To run the repository's
  own scenarios, use `mise run scenarios -- <part of a name>`.

## Gotchas

- The `sleep` before the first change gives `run` time to check the model and start watching. A
  change made earlier is not reported.
- The fake model exits after its last reply, so a set it has no verdict for fails to connect.
  Start it with `check` and then one verdict per set the journey makes.
- By default `jev-files` asks Jev at OpenRouter before the model, and `run` stops at the start
  without `FAIR_WITNESS_JEV_API_KEY`. The journeys pass `--pre-filters=none`, so the fake model
  decides every set. To see Jev decide, point `--jev-url` at a server on this machine, which
  needs no key.
- An exported `FAIR_WITNESS_API_KEY`, `FAIR_WITNESS_AI_URL`, `FAIR_WITNESS_MODEL` or
  `FAIR_WITNESS_PRE_FILTERS` in the shell changes what `run` does. Check `env | grep FAIR_WITNESS` when a result surprises you.
- A scenario's `fake_tool_calls` and expected verdict drive the fake model, so a passing
  scenario proves the watcher, the sets, the tools and the events, not a model's judgment.
