# Commands

| Command | Does |
|---|---|
| `fair-witness setup` | Set up the current folder, or change its DAMAP login, DMP or model |
| `fair-witness run` | Watch the folder and check each change set against the DMP |
| `fair-witness replay` | Replay a git repository's history, one commit per change set, as JSON lines |
| `fair-witness record` | Record every file event in the folder as JSON lines, for a study of file activity |
| `fair-witness logout` | End the DAMAP session and forget the saved login for this folder |

`fair-witness <command> --help` lists every option of a command.

## `setup` options

| Flag | Environment variable | |
|---|---|---|
| `--url` | | DAMAP URL |
| `--ai-url` | `FAIR_WITNESS_AI_URL` | Base URL of the OpenAI-compatible API |
| `--api-key` | `FAIR_WITNESS_API_KEY` | API key for the API at `--ai-url`, or empty to remove the saved one. Needs `--ai-url` |
| `--model` | `FAIR_WITNESS_MODEL` | Model to use |

## `run` options

| Flag | Environment variable | |
|---|---|---|
| `--dmp <id>` | | Check against the DMP with this id this time only, without changing the saved choice |
| `--dmp-file <path>` | | Check against the [RDA DMP JSON](how-reviews-work.md#what-the-model-reads) in this file instead of downloading the DMP from DAMAP. `run` reads the file again before each review |
| `--project <dir>` | | Run in this folder instead of the current one. The project is the nearest folder at or above it that is set up, or this folder if none is |
| `--headless` | | Print each event as one line of JSON on stdout instead of drawing the screen, as [Running from a script](scripting.md) describes |
| `--ai-url` | `FAIR_WITNESS_AI_URL` | Base URL of the OpenAI-compatible API, instead of the one chosen in `setup` |
| `--api-key` | `FAIR_WITNESS_API_KEY` | API key for the API at `--ai-url`. Needs `--ai-url` |
| `--model` | `FAIR_WITNESS_MODEL` | Model to use, instead of the one chosen in `setup` |
| `--effort` | `FAIR_WITNESS_EFFORT` | How much the model reasons, instead of the effort chosen with `m`. Any other name goes to the API as given, such as `low` or `xhigh`. [The model panel](#the-model-panel) explains `default` and `none` |
| `--pre-filters <steps>` | `FAIR_WITNESS_PRE_FILTERS` | The [pre-filters](how-reviews-work.md#pre-filters) that may clear a change set before the model sees it, separated by commas in the order they run: `file-types`, `jev-set` or `jev-files` (default `jev-files`). `none` sends every change set to the model |
| `--jev-url <url>` | `FAIR_WITNESS_JEV_URL` | Base URL of OpenRouter's API, which answers for Jev, or of a proxy in front of it (default `https://openrouter.ai/api/v1`) |
| `--jev-api-key <key>` | `FAIR_WITNESS_JEV_API_KEY` | OpenRouter API key for Jev at `--jev-url`. fair-witness never saves it. [Jev's API key](configuration.md#jevs-api-key) says when it is needed |
| `--debounce-ms <ms>` | `FAIR_WITNESS_DEBOUNCE_MS` | How long the folder has to be quiet before its changes count as one set, in milliseconds (default 2000). A set ends at the latest 30 times this long after its first change |

## `replay` options

`replay <repo>` takes the history of a git repository instead of a folder, as [Replaying a git history](scripting.md#replaying-a-git-history) describes. It needs git 2.32 or later but no project, and it writes nothing into the current folder or into the repository.

| Flag | Environment variable | |
|---|---|---|
| `<repo>` | | The repository, as a path or as a URL that `git clone` takes. Required |
| `--from <rev>` | | Replay the commits after this one. Without it, the replay starts at the first commit |
| `--to <rev>` | | Replay up to and including this commit. Without it, the replay ends at `HEAD` |
| `--dmp-file <path>` | | Check against the [RDA DMP JSON](how-reviews-work.md#what-the-model-reads) in this file. It needs a model too |
| `--hide <pattern>` | | Leave the paths that this pattern matches out of the sets, the reviews and Jev's requests, as [Hiding paths](scripting.md#hiding-paths) describes. Repeat it for more patterns |
| `--hide-file <path>` | | Hide the paths that the patterns in this file match, one per line as in a `.gitignore`, besides those of `--hide` |
| `--ai-url` | `FAIR_WITNESS_AI_URL` | Base URL of the OpenAI-compatible API |
| `--api-key` | `FAIR_WITNESS_API_KEY` | API key for the API at `--ai-url`. Needs `--ai-url` |
| `--model` | `FAIR_WITNESS_MODEL` | Model to use. It needs `--ai-url` and `--dmp-file` |
| `--effort` | `FAIR_WITNESS_EFFORT` | How much the model reasons, as for `run` |
| `--pre-filters <steps>` | `FAIR_WITNESS_PRE_FILTERS` | The pre-filters before the model, as for `run` |
| `--jev-url <url>` | `FAIR_WITNESS_JEV_URL` | Base URL of OpenRouter's API for Jev, as for `run` |
| `--jev-api-key <key>` | `FAIR_WITNESS_JEV_API_KEY` | OpenRouter API key for Jev, as for `run` |

With `--dmp-file`, `--ai-url` and `--model`, `replay` checks each set. With none of them, it prints the sets only. With some of them, it cannot start and says which flag is missing.

## `record` options

`record` writes every file event in the project folder to `.fair-witness/recording/events.jsonl`, as [Recording file activity](recording.md) describes. It needs no setup, no DAMAP and no model, and it sends nothing over the network.

| Flag | Environment variable | |
|---|---|---|
| `--project <dir>` | | Record this folder instead of the current one. The project is the nearest folder at or above it that holds `.fair-witness/`, or this folder if none does |
| `--max-size <MB>` | | Stop when the recording reaches this size, in megabytes (default 2048) |

`record status` says whether a recorder runs for the folder, and prints the recording's path, its size and its last line. `record stop` stops the recorder that runs for the folder and waits until it has exited. Both take `--project`.

## Exit codes

| Code | When |
|---|---|
| `0` | `setup` or `logout` finished, `run` or `record` was stopped, or `replay` replayed every commit or was stopped |
| `1` | `run`, `record` or `replay` failed while it went on, such as when nothing reads its events, when the recording reaches its size limit or when `replay` cannot read a commit or stops early, or `setup` or `logout` failed |
| `2` | `run`, `record` or `replay` could not start, such as in a folder that is not set up, while another `record` runs for the folder, with a model or effort the API refuses, or for a repository that cannot be cloned. Any command exits with 2 on an option it does not accept or when it cannot read the current folder |

[Stopping and exit codes](scripting.md#stopping-and-exit-codes) describes when `run --headless` stops, and [Replaying a git history](scripting.md#replaying-a-git-history) when `replay` does.

## `logout`

`logout` ends the DAMAP session and then forgets the saved login. It asks the login server of the DAMAP that the session was saved for to end the session. It does so even when `config.toml` has named another DAMAP since. A copy of `credentials.toml` with the same login then stops working too. A copy from before a later login holds another session, which `logout` cannot end.

When DAMAP or its login server cannot be reached or refuses, `logout` still forgets the login. It then says that the session stays valid until it expires.

## Keys

| Key | Does |
|---|---|
| `↑` `↓` / `k` `j` | Scroll one line |
| `PgUp` `PgDn` | Scroll ten lines |
| `End` / `G` | Jump to the latest |
| `d` | Show or hide the debug pane |
| `Tab` | Switch pane (debug pane open) |
| `c` | Collapse or expand long blocks (debug pane open) |
| `m` | Change model and effort |
| `q` / `Esc` / `Ctrl+C` | Quit |

## The model panel

- Type to filter the model list, and use `↑↓` to choose.
- `Tab` switches to the **effort** column for models that support reasoning effort. It offers `default`, `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. `default` sends no effort, so the model uses its own. `none` asks for no reasoning, which some models ignore. Each model accepts only some of these names, and its API refuses, ignores or rounds the others. The column also holds an effort given with `--effort` that the panel does not offer.
- `Enter` first asks the API once whether it accepts the model and effort, as [`run` does when it starts](how-reviews-work.md#when-run-starts). If the API refuses them, the panel stays open with the API's message, which often names the efforts the model accepts. Otherwise the next review uses the choice, and fair-witness reviews the sets that wait after a failed review again with it. fair-witness also saves the choice to `config.toml`, unless `--ai-url` named another API than the one chosen in `setup`. When the check cannot tell, such as when the API answers `429 Too Many Requests`, the Changes pane says so.
- `Esc` cancels, even while the panel checks.

To use a different API or key, quit and run `fair-witness setup`.
