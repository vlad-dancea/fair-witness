# Watch on the screen

`fair-witness run` without `--headless` draws the header, the Changes pane and a line of keys.
Each change set shows up in the Changes pane with the verdict under it, and `d` opens the debug
pane with what the model saw and answered.

## Sub-features

- `screen-header`: the folder, the DMP, the deciding pre-filters and the model in the header.
- `screen-verdict`: a change set and its verdict, `contradicts the DMP (<field> → <value>): <explanation>`.
- `screen-debug`: `d` shows `Debug: what the AI sees and does`, `Tab` switches panes, `c` expands.
- `screen-model`: `m` lists the API's models and chooses one.
- `screen-quit`: `q` quits with exit code 0 and saves `state.json`.

## How to get to it (user POV)

- Run `fair-witness run` in a folder that ran `setup`, then change files in it.

## Driving it with drive.sh

Preconditions: the run's project is set up, as in [setup.md](setup.md), and `doctor` says TU
Wien's DAMAP is reachable.

- **Start.** `URL=$($D fake "$RUN" check '{"contradicts":true,"updates":[{"field":"dataset[0].personal_data","value":"yes"}],"explanation":"Patient names, but the DMP says no personal data."}')`,
  then `$D tui "$RUN" screen fair-witness run --ai-url "$URL" --model fake --pre-filters=none`. After 6 seconds
  `$D look "$RUN" screen started` shows `Watching <project>`, `Comparing changes with project
  #<id> - <title>.`, `Using fake from <URL>.` and `No changes yet.`
- **Change.** `printf 'name\nAnna Gruber\n' > "$RUN/project/patients.csv"`. After 8 seconds
  `look` shows `created: patients.csv` with `#1` and
  `↳ contradicts the DMP (dataset[0].personal_data → "yes"): Patient names, ...` under it.
- **Debug.** `$D keys "$RUN" screen d`, then `look`. The debug pane shows the prompt with
  `created: patients.csv` and a box `✗ contradicts the DMP` with the update and the explanation.
- **Quit.** `$D keys "$RUN" screen q`, then `look`, which ends with `[exited 0]`. The project
  now has `.fair-witness/state.json`, `madmp.json` and a `log/` with the events and diagnostics.

## Gotchas

- Without `--pre-filters=none`, `jev-files` asks Jev at OpenRouter first, so the window ends at
  once with `[exited 2]` unless `FAIR_WITNESS_JEV_API_KEY` is set or `--jev-url` names a server on
  this machine. The header then also says `Jev clears harmless change sets first (jev-files).`
- With a new `--ai-url`, the model saved for the old URL does not apply. Without `--model fake`
  the window ends at once with `[exited 2]` and an empty screen. To read such an error, start
  `sh -c 'fair-witness run ... 2>"$RUN/evidence/err.txt"'` in `tui`.
- `m` asks the API for its models. Add `models` to the fake model's replies where the journey
  presses `m`, such as `check <verdict> models` to press it after the first verdict.
- A contradiction sends a desktop notification. Under `drive.sh tui` it fails on purpose, so the
  Changes pane and `log/*-diagnostics.log` show `could not show a notification`. That line is
  expected, and the notification itself is not verified.
- The watcher reports a change about 2.5 debounces after it, 5 seconds at the default. Take the
  screen after that, not right after the write.
