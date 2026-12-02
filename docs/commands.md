# Commands

| Command | Does |
|---|---|
| `fair-witness setup` | Set up the current folder, or change its DAMAP login, DMP or model |
| `fair-witness run` | Watch the folder and check changes against the DMP |
| `fair-witness run --dmp <id>` | Check against another DMP this time only, without changing the saved choice |
| `fair-witness run --headless` | Print what happens as lines of JSON instead of drawing the screen, see [Running from a script](scripting.md) |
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
| `--dmp-file <path>` | | Check against the maDMP JSON in this file instead of downloading the DMP from DAMAP. It is read again before each review |
| `--project <dir>` | | Run in this folder instead of the current one. As there, the project is the nearest folder upwards that is set up, or this folder itself if none is |
| `--headless` | | Print each event as one line of JSON on stdout instead of drawing the screen |
| `--ai-url` | `FAIR_WITNESS_AI_URL` | Base URL of the OpenAI-compatible API, instead of the one chosen in `setup` |
| `--api-key` | `FAIR_WITNESS_API_KEY` | API key for the API at `--ai-url`. Needs `--ai-url` |
| `--model` | `FAIR_WITNESS_MODEL` | Model to use, instead of the one chosen in `setup` |
| `--effort` | `FAIR_WITNESS_EFFORT` | How much the model reasons, instead of the effort chosen with `m`: a name the model takes, such as `low` or `xhigh`, which goes to the API as given. `default` sends no effort, so the model uses its own, and `none` asks for no reasoning, which some models ignore |
| `--debounce-ms <ms>` | `FAIR_WITNESS_DEBOUNCE_MS` | How long the folder has to be quiet before its changes count as one set, in milliseconds (default 2000). A set ends 30 times as long after its first change at the latest |

## Exit codes

| Code | When |
|---|---|
| `0` | `setup` or `logout` finished, or `run` was stopped. With `--headless`, `run` stops when stdin closes or it gets `Ctrl+C` or SIGTERM |
| `1` | `run` failed while watching, such as when nothing reads its events, or `setup` or `logout` failed |
| `2` | `run` could not start, such as in a folder that is not set up or with a model or effort the API refuses. Any command exits with 2 on an option it does not take or when it cannot read the current folder |

[Stopping and exit codes](scripting.md#stopping-and-exit-codes) describes when `--headless` stops.

## `logout`

`logout` asks the login server of the DAMAP the session was saved for to end it before it forgets the login, also when `config.toml` names another DAMAP since, so a copy of `credentials.toml` with the same login stops working too. A copy from before a later login holds another session, which `logout` cannot end. When DAMAP or its login server cannot be reached, or refuses, `logout` forgets the login anyway and says that the session stays valid until it expires.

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
- `Tab` switches to the **effort** column for models that support reasoning effort: `default`, `none`, `minimal`, `low`, `medium`, `high`, `xhigh` and `max`. `default` sends no effort, so the model uses its own, and `none` asks for no reasoning, which some models ignore. Each model takes only some of these names, and its API refuses, ignores or rounds the others. The list also holds an effort given with `--effort` that it does not offer.
- `Enter` first asks the API once whether it takes the model and effort, as `run` does when it starts. If the API refuses them, the panel stays open with its message, which often names the efforts the model takes. Otherwise the choice is used from the next review on, sets that wait after a failed review go again with it, and it is saved to `config.toml`, unless `--ai-url` named another API than the one chosen in `setup`. When the check cannot tell, such as when the API answers `429 Too Many Requests`, the Changes pane says so. `Esc` cancels, also while the panel checks.

To use a different API or key, quit and run `fair-witness setup`.
