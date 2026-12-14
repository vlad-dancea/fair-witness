# Scenarios

Each scenario is a scripted research session. A researcher changes files in a project folder while fair-witness watches it. The scenario says what each review should find. `mise run scenarios` runs every scenario against headless fair-witness with a fake model, and `mise run check` and CI run them too.

The scenarios are in two folders, one for each kind:

- `edge-cases/` try to break the watcher, the change sets and the model's tools. Their changes are picked to strain fair-witness, not because a researcher is likely to make them. Examples are thousands of files at once, odd file names, files moved in and out, files renamed twice, and files created and deleted at once. They run at a short debounce and only with the fake model.
- `realistic/` are a researcher's everyday work at the pace they do it. Examples are downloading and extracting data, copying files from instruments, writing a script while pressing Ctrl+S, and working in a notebook that autosaves. They run at fair-witness's own debounce. With `--model`, they run against real models to measure how long reviews take, what they cost and how often a model gives the expected verdict. They are made up, so their verdicts give at best a rough idea of accuracy. Most of them plant contradictions of a known [kind](#kinds) next to near misses that only look like one.

## Run the scenarios

```sh
mise run scenarios                    # every scenario
mise run scenarios -- clinic excel    # those whose names contain "clinic" or "excel"
mise run scenarios -- --help          # the other options
```

An edge case takes seconds. A realistic scenario takes as long as the researcher would, up to a minute or two, because its pauses are real.

The runner prints which scenarios passed and failed, with what went wrong. It exits with 1 if any scenario failed. The fake model answers each review with the scenario's tool calls and then its expected verdict. So these runs check the watching, the grouping of changes into sets, the tools and the events. They do not check how well a model judges.

The runner writes the events and results of every run to a new folder in `target/scenarios/`. See [Results](#results).

Three options change how the scenarios run:

- `--repeats <N>` runs each scenario N times, such as to catch a change set that splits only sometimes.
- `--jobs <N>` sets how many scenarios run at once. The default is 12 with the fake model and the number of CPUs, at most 8, with `--model`. Each scenario holds an inotify instance, and Linux allows a user 128 by default.
- `--jev-url <URL>` also asks Jev in shadow mode whether each set contradicts the DMP, and about each changed file, at OpenRouter's System One API or a proxy in front of it. Each request costs money, so the maintainer decides when a run asks Jev. The table of [pre-filters in shadow mode](#pre-filters-in-shadow-mode) counts the sets Jev would clear.

## Add a scenario

1. Pick the folder: `edge-cases/` for a change that tries to break fair-witness, or `realistic/` for everyday work. Give the scenario a name that no scenario in either folder has.
2. In that folder, create a folder named after the scenario with the files in [The scenario folder](#the-scenario-folder).
3. Write `script.sh` with what the researcher does. Call `wait_for_verdict` once for each change set. See [script.sh](#scriptsh) for the rules.
4. Write `scenario.toml` with a `[[set]]` for each change set and the verdict it should get. See [scenario.toml](#scenariotoml) for the keys.
5. Run it with `mise run scenarios -- <name>`. Fix the script or `scenario.toml` until it passes.

This example renames the data folder, then converts a CSV file to Excel. `script.sh`:

```bash
mv data raw
wait_for_verdict

# Stands in for an Excel file, which is a ZIP archive.
printf 'PK\003\004' > raw/campaign-2026-04.xlsx
rm raw/campaign-2026-04.csv
wait_for_verdict
```

`scenario.toml`:

```toml
description = "A researcher renames the data folder, then converts a CSV file of measurements to Excel and deletes the CSV."

[[set]]
changes = [{ renamed = { from = "data", to = "raw" } }]
contradicts = false
explanation = "The DMP does not say where in the project the measurements are kept."

[[set]]
changes = [
  { created = "raw/campaign-2026-04.xlsx" },
  { deleted = "raw/campaign-2026-04.csv" },
]
contradicts = true
dmp_field = "dataset[0].distribution[0].format"
explanation = "The DMP keeps the soil measurements as CSV, and now they are an Excel file."
```

### Write a realistic scenario

- Do what the tools do, as well as what the researcher means. A browser download lands in Downloads and is then moved in. An editor that saves in place truncates and rewrites the file. Jupyter copies the notebook to `.~name` before it writes it. An office suite leaves a lock file while a document is open. A file manager extracts an archive in one burst.
- Keep the pace of a person within a task. Ctrl+S pressed twice in a row is under a second apart and makes one set. Saves between bursts of typing are seconds apart and make a set each. Write those pauses as `sleep`. Then, with a real model, the next set can arrive while the review before it still runs.
- Between tasks that a researcher would do hours or days apart, such as two daily downloads, call `wait_for_verdict` instead of `sleep`. Nothing else happens in the folder in between, and each review stands on its own.
- Shorten a pause only where its length cannot change the sets. For example, an autosave every 2 minutes makes the same sets as an autosave every 20 seconds.
- Remove what the script puts outside the project folder when it ends, as with `trap 'rm -r "$downloads"' EXIT`. Every check runs the scenarios, and the system's temp folder may be small.
- Give files the shape and size of the real thing, such as the columns and header lines that an instrument or a survey tool exports. Pad a large file with `truncate` after its first bytes, because `truncate` takes no disk space. Write a large copy in steps, because a copy runs at the speed of a card or a network.

A realistic scenario runs unchanged with the fake model and with a real model. The fake model reads its answer from `scenario.toml`. A real model sees only the DMP, the list of changes and what it reads with `list_changes`, `list_dir` and `read_file`. It never sees the `description` or the `explanation`. So:

- The expected verdict must follow from what a real model sees. The files must hold what a careful reviewer would read to decide, such as the names in a clinic export.
- Judge each set only by what `dmp.json` states. A value that states nothing, such as a `byte_size` of -1, rules nothing out. What a tool such as DAMAP means by a value but does not write into the plan counts for nothing.
- A model reads the folder as it is during the review, which can take a minute, not as it was when the set ended. The script may change files while a set is reviewed. Then the expected verdict must hold for what the model finds, such as the contents of an archive extracted next to it.
- If a careful reviewer could cite more than one field of the DMP, list each of them in `dmp_field`. Then a model that makes a reasonable choice does not count as wrong.
- Give each contradiction a `kind`, such as `personal-data` or `license`. The runner refuses a realistic scenario with a contradiction that has none, so an analysis can count verdicts by kind.
- Pair a contradiction with a near miss: a harmless set that looks like it, such as pseudonymous codes where the DMP rules out names, or a format that the DMP also lists. Give the near miss the `kind` it looks like, so that an analysis can count false alarms by kind too.

## Run the realistic scenarios with a real model

Only the maintainer runs real models, with their API key. A run costs tokens and takes minutes, so it never happens in `mise run check` or CI.

1. Read the API key into a shell variable, which keeps it out of the shell history:

   ```sh
   read -rs key
   ```

2. Run the scenarios with the key set for the runner alone:

   ```sh
   FAIR_WITNESS_API_KEY=$key mise run scenarios -- --model <model> --effort low --effort high --jobs 4
   ```

   Do not export `FAIR_WITNESS_API_KEY` in the shell. An exported key makes `fair-witness run` and `fair-witness setup` in that shell refuse to start without `--ai-url`, as [Setting up without prompts](../docs/configuration.md#setting-up-without-prompts) explains.

3. Read the [accuracy tables](#accuracy-tables) the runner prints at the end.

`--model` reviews the realistic scenarios with a model of an OpenAI-compatible API instead of the fake model. It skips the edge cases, which measure nothing with a real model. Repeat `--model` for more models.

- The API is TU Wien's Aqueduct unless `--ai-url` names another one. With a key, `--ai-url` follows the [Plain HTTP](../docs/configuration.md#plain-http) rule of fair-witness, so a stub API on this machine works.
- Each `--model` runs at each `--effort`, by default only `default`. `--effort` takes the names that [the model panel](../docs/commands.md#the-model-panel) offers, and any other name goes to the API as given.
- A model's verdicts vary, so each scenario runs 5 times with each model and effort. `--repeats` changes that number.
- The runs take turns between the models, up to the number of CPUs and at most 8 at once. On Aqueduct, where some models allow 12.5 requests a minute, pass `--jobs 4`. With it, 30 reviews of `glm-5.3-744b-experimental` took under 4 minutes, and the 12 requests that Aqueduct refused all went through on their first retry.

The reference describes the [model check](#model-check), [the API key](#api-key) and [rate limits and retries](#rate-limits-and-retries).


## Reference

### The scenario folder

```
realistic/clinic-export-with-patient-names/
  scenario.toml   what each change set should hold and the verdict it should get
  dmp.json        the RDA DMP JSON the changes are checked against
  script.sh       what the researcher does
  files/          the files the project folder starts with, if any
```

The runner finds a scenario by its `scenario.toml` and needs `dmp.json` and `script.sh` beside it. `dmp.json` must follow the RDA DMP Common Standard 1.2. The runner checks it against the standard's JSON schema, including formats such as dates with a time zone, and refuses a scenario whose plan does not follow it. The plan is the only thing a scenario is judged by, so it may use any field of the standard, also one that DAMAP does not export, such as `security_and_privacy` or `rights`. It copies `files/` into a new folder in the system's temp folder and starts `fair-witness run --headless` on that folder with `dmp.json`. Then it runs `script.sh` there with bash. The folder never ran `setup`, so fair-witness keeps no log and no saved state in it. A scenario sees only the sets that its script makes.

### scenario.toml

The runner rejects a key that is not in these tables.

| Key | Type | Required | Meaning |
|---|---|---|---|
| `description` | string | yes | What the researcher does, in a sentence or two. Only people read it. |
| `[[set]]` | array of tables | at least one | One change set, in the order that the script makes them. The keys of each set follow. |

Each `[[set]]` has these keys:

| Key | Type | Required | Meaning |
|---|---|---|---|
| `changes` | list of changes | no | The changes that fair-witness should report, in any order, as its `changes` events give them. Leave it out to skip the comparison, such as for a bulk import. |
| `contradicts` | boolean | yes | Whether the changes contradict the DMP. The fake model hands it in as its verdict. |
| `dmp_field` | string or list of strings | no | The DMP field that the changes contradict, such as `dataset[0].personal_data`, or each field that a careful reviewer could name. Allowed only when `contradicts` is true. Left out, any field counts. A verdict counts when the field of one of its updates is one of these fields or a field inside one, with or without a leading `dmp.`, so `dataset[0].distribution[0].format[0]` counts for `dataset[0].distribution[0].format`. The fake model proposes one update, to the first field, with the value `null`. |
| `kind` | string | for a contradiction in `realistic/` | The [kind](#kinds) of contradiction that the set holds. For a set that does not contradict the DMP, the kind that it looks like, which makes it a near miss. The runner checks that the kind exists and writes it to `results.json` with the rest of the set. |
| `explanation` | string | yes | Why this verdict is right, for the person who checks the scenario. The fake model hands it in as its explanation. The runner does not compare it with a real model's explanation. |
| `fake_tool_calls` | list of tool calls | no | The tools that the fake model calls before its verdict, in order. A real model chooses its own. |
| `fake_failures` | integer | no | How many reviews of this set the fake model fails first, each with `429 Too Many Requests` and a wait of a day. Default 0. The fake model answers requests in the order of the file, so the script waits for the verdict of such a set before it makes the next set. A real model fails only by itself. |

#### Kinds

`kind` is one of these:

| Kind | The set clashes with |
|---|---|
| `format` | The file formats that the DMP plans for the data, such as Excel where the DMP keeps CSV |
| `license` | The license that the DMP gives the data or code |
| `host` | Where the DMP keeps or publishes the data, such as a cloud service or a scan where it rules them out |
| `access` | Who may get the data: open, shared on request or closed |
| `personal-data` | What the DMP says about data on people, such as names, email or IP addresses, birth dates, photos of people or their positions |
| `sensitive-data` | A special category of personal data, such as health data, where the DMP says there is none |
| `size` | The size that the DMP plans, far exceeded |
| `collection-method` | How the DMP says the data is collected, such as video where it plans audio only |
| `ethics` | The DMP's statement on ethical issues, such as minors or diagnoses where it takes adults only and collects no diagnoses |
| `third-party-rights` | The rights that the owner of a reused dataset keeps, such as a deposit of data that the DMP may not pass on |
| `undeclared-reuse` | The reused datasets the DMP lists, such as a public dataset downloaded that no dataset of the DMP names. The review prompt counts data the DMP does not describe as a contradiction, so public data counts too |
| `security` | A security or privacy measure that the DMP promises for a dataset, such as participant codes where an export holds names |

A change is one of these tables:

| Change | Example |
|---|---|
| `created` | `{ created = "raw/campaign-2026-04.xlsx" }` |
| `changed` | `{ changed = "analysis.py" }` |
| `deleted` | `{ deleted = "raw/campaign-2026-04.csv" }` |
| `renamed` | `{ renamed = { from = "data", to = "raw" } }` |

- A file created in the set and written again under the same name is only `created`. A file changed more than once is `changed` once.
- Paths are relative to the project folder and escaped as the events write them. For a name that is not UTF-8, write the path in single quotes so that TOML keeps the backslashes, such as `'latin1-\xe9t\xe9.csv'`.

A tool call has these keys:

| Key | Type | Required | Meaning |
|---|---|---|---|
| `tool` | string | yes | The tool name, such as `read_file`. It must not be `report_verdict`, because the fake model hands in the verdict on its own. |
| `arguments` | table | no | The tool's arguments, such as `{ path = "data/patients.csv" }`. Default `{}`. |

### script.sh

- The script's working directory is the project folder.
- `wait_for_verdict` waits for the verdict of the next change set, and `wait_for_verdict 3` waits for the next three. The script waits once for each set in `scenario.toml` in all, and changes nothing after the last wait.
- A script can keep changing files while earlier sets are reviewed and wait for their verdicts later, as a researcher who keeps working does.
- The script runs with `set -euo pipefail`, so a failing command fails the scenario.
- The script must not read stdin, which `wait_for_verdict` uses.
- The script runs for at most 5 minutes before its first wait, between two waits and after its last wait.
- When the script ends, the runner stops whatever the script started in the background. A process that left the script's process group, as with `setsid`, keeps running.
- The script runs with the permissions of whoever runs the scenarios, like a test. Read a scenario before you run it.

### Change sets and timing

The debounce is 500 milliseconds for the edge cases, which `--debounce-ms` changes, and fair-witness's own 2 seconds for the realistic scenarios.

- fair-witness ends a change set when the folder has been quiet for a debounce. It also ends a set when the first change of the set is 30 debounces old, as in a long copy that never leaves the folder quiet.
- Changes less than a debounce apart go into the same set.
- A `sleep` or a slow command that leaves the folder quiet for more than one and a quarter debounces splits the set in two.
- A pause between one and one and a quarter debounces can go either way. fair-witness looks at the files of an open set only every quarter debounce. Keep a pause that should split a set well above one and a quarter debounces.
- fair-witness sees a change only when the change is a debounce old. So a set arrives about two and a half debounces after its last change.
- Writes to a file that stays open count only when they pause for a debounce.

### Pass and fail

With the fake model, a set passes when all of these hold:

- Its changes match `changes`, if given.
- As many attempts fail as `fake_failures` says.
- Its review ends in a verdict that `contradicts` and `dmp_field` accept.

Runs with the fake model get the hidden `--retry-wait-ms` option of `fair-witness run`. So fair-witness reviews a failed set again after 100 milliseconds, and the runs stay fast.

A scenario passes when every set passes and nothing else went wrong. Examples are a failing script, a failing fake tool call, a change set that the scenario does not expect, or fair-witness stopping with an error.

With a real model, the verdicts and tool calls are the model's own. A wrong verdict or a failed review is what the run measures, so it fails nothing. The runner lists the runs that went wrong in other ways and exits with 1 if there were any.

### Model check

Before the runs, the runner asks the API once whether it accepts each model and effort. It makes the check that [`fair-witness run` makes when it starts](../docs/how-reviews-work.md#when-run-starts).

- The runner does not run a model and effort that the API refuses. It lists them under "Refused by the API" with the API's message, keeps them in `refused` in `results.json` and exits with 1.
- When a check cannot tell, such as when the API answers `429 Too Many Requests`, the runner says so on stderr and runs the model anyway.
- Every run gets the hidden `--skip-model-check` option of `fair-witness run`. So the runner checks each model and effort once, not in every run, and the fake model needs no check.

### API key

- The runner sends the key to the API for its checks. It hands the key to fair-witness in the environment, never on a command line or to the script.
- It replaces the key with `[API key]` in the answers to its checks. It does the same in everything it keeps from fair-witness, such as an error that the API sends back. It finds the key however JSON escapes it. When nested escapes leave the position of the key unclear, it replaces the whole message.
- It accepts only a key of printable ASCII characters without a backslash. It can find such a key behind every escape that JSON has for those characters.

### Rate limits and retries

An API limits how many requests each model gets a minute, and a review usually takes 2 or 3 requests.

- fair-witness retries a request that failed for a reason that may go away, as [When a request fails](../docs/how-reviews-work.md#when-a-request-fails) describes. The seconds that the review took include those waits.
- The events of the review hold a `rate_limited` trace for each wait after `429 Too Many Requests`, and a `retrying` trace that says what happened for each other retry.
- When a review still fails, fair-witness reviews its set again, as [When a review fails](../docs/how-reviews-work.md#when-a-review-fails) describes. The runner waits for the last outcome of the set.

### Results

Before the first run, the runner creates a new folder in `target/scenarios/` with a `results.json`. While the runs go on, the runner says on stderr which folder it writes to and how each run ended. As each run ends, the runner writes the events of the run to a file and adds the run to `results.json`. So the runs that ended are on disk at any time.

| File | Holds |
|---|---|
| `fake/<scenario>-<run>.jsonl` | The events of a run with the fake model, one per line as `fair-witness run --headless` printed them. |
| `<model>-<effort>/<scenario>-<run>.jsonl` | The events of a run with a real model. |
| `results.json` | The settings, the `status` of the runner, the `runs` that ended with the events file of each, and for real models the `accuracy` and the `refused` models and efforts. |

The `status` in `results.json` is one of these:

| `status` | Meaning |
|---|---|
| `finished` | Every run has ended. |
| `interrupted` | Ctrl+C, SIGTERM or SIGHUP stopped the runner. The runner stopped the scripts that were running and exited with 128 plus the signal's number, such as 130 for Ctrl+C. `runs` holds the runs that ended before the signal. A run that ended in the same instant as the signal counts as cut short. |
| `running` | The runner still runs, or it could not write a run's results, crashed or was killed with SIGKILL. `runs` holds the runs that it saved before. |

A set's last outcome is what counts, so a set that failed and then got a verdict counts as a verdict. In `results.json`, each set has its `attempts`. `earlier_attempts` lists the attempts that failed before the last one, with their errors, tokens and milliseconds.

`shadow` holds what each pre-filter in shadow mode made of the set in its first attempt, which is at the whole set and where a deciding pre-filter would have ended the review, by the pre-filter's name, as the `outcome` of a [`step` event](../docs/scripting.md#steps). `too_large` is `true` when the pre-filter passed the set on because a request to Jev did not fit:

```json
"shadow": {
  "file-types": { "undecided": { "finding": "raw/site-01.csv is not analysis code, notes, a figure or a folder" } },
  "jev-set": { "undecided": { "finding": "the request would hold at least 40210 bytes with only the start of each file, more than the 32000 that Jev reads in its default mode" }, "too_large": true }
}
```

### Pre-filters in shadow mode

Every run gets the hidden `--shadow=file-types` option of `fair-witness run`. So fair-witness also runs the pre-filter by file type on each set, and logs what it would decide without changing the review. With `--jev-url`, every run also gets `--shadow=jev-set`, which asks Jev about each set, and `--shadow=jev-files`, which asks Jev about each changed file. After the other tables, with the fake model and with real ones, the runner prints a table with one row for each model, effort and pre-filter:

| Column | Meaning |
|---|---|
| `sets` | The change sets that the pre-filter ran on. |
| `cleared` | Sets that the pre-filter would decide do not contradict the DMP, so the model would not review them. |
| `misses` | Cleared sets that the scenario expects to contradict the DMP. |
| `too large` | Sets that the pre-filter passed on because a request to Jev would not fit into 32,000 bytes. |

### Accuracy tables

After runs with a real model, the runner prints these tables:

- One row for each model and effort, with the columns below.
- How often each change set got the expected verdict from each model and effort. A set that was settled in every run shows as `-`.
- The mean tokens in, tokens out and seconds of each change set.
- Why reviews failed, such as a wrong key or too many requests.
- Why attempts failed before a set got a later outcome.

A verdict is right when its answer to whether the changes contradict the DMP matches `contradicts`. For a contradiction, one of its updates must also be to a field that `dmp_field` accepts.

| Column | Meaning |
|---|---|
| `sets` | The change sets of all runs with this model and effort. |
| `right` | Sets with a right verdict. `correct` in `results.json`. |
| `wrong` | Sets whose verdict gives the opposite answer. |
| `wrong field` | Sets whose verdict finds the expected contradiction but updates no field that `dmp_field` accepts, such as an update whose field names two fields in one. |
| `failed` | Sets without a verdict, because the review failed or never ended. Settled sets do not count here. |
| `settled` | Failed sets whose paths the verdict on a newer set covers. They get no verdict of their own and count neither way. |
| `accuracy` | `right` divided by the sets that are not settled. |
| `attempts` | Reviews that ended, with a verdict or a failure. More than `sets` when fair-witness reviewed some sets again. |
| `tokens in`, `tokens out` | The mean tokens of the last attempt of each set. |
| `seconds` | The mean length of the last attempt of each set, including waits for rate limits. Failed attempts before the last one are left out of these three columns, so a set costs more than they show. |
