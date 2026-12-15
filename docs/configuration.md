# Configuration

`fair-witness setup` asks for its settings, as [Set up a folder](getting-started.md#set-up-a-folder) shows, and saves them in the project's `.fair-witness/` folder.

## Setting up without prompts

You can pass the DAMAP URL and the model settings as flags or environment variables instead, as [`setup` options](commands.md#setup-options) lists. Scripts can use them, and they keep an API key out of your shell history:

```sh
read -rs key   # paste the key, kept out of the history
FAIR_WITNESS_API_KEY=$key fair-witness setup --url https://damap.example.org \
  --ai-url https://api.openai.com/v1 --model gpt-5-mini
```

You still log in and pick the DMP at the prompts. `setup` and `run` accept a key from `--api-key` or `FAIR_WITNESS_API_KEY` only together with `--ai-url` or `FAIR_WITNESS_AI_URL`. That way a key exported for one API never goes to another API.

## Running setup again

`setup` remembers your previous answers and offers to keep you logged in. It saves the login as soon as you log in, and the other answers only once you have given them all. A `setup` that you stop with `Ctrl+C` therefore leaves `config.toml` as it was. After a switch to another DAMAP instance, `setup` offers no DMP from before, since each instance numbers its DMPs on its own.

The saved API key goes only to the API it was saved for. For that API, an empty answer keeps the key, and so does `--ai-url` with the same URL and no `--api-key`. Another API gets only a key that you give for it. `setup` then replaces the saved key, or removes it when you give none. To remove the saved key and keep the API, run `fair-witness setup --ai-url <its URL> --api-key ''`. `setup` removes the key before it contacts the API, so the key is gone even when an API that needs one then refuses to answer.

The effort chosen with `m` stays only when you keep the same API and model. An effort that one model accepts can fail every review on another. When `setup` drops the effort, the line that names the model says so. The model then uses its default effort until you choose one with `m` in `run`.

Last, `setup` asks the API once whether it accepts the model and the effort it keeps, as [`run` does when it starts](how-reviews-work.md#when-run-starts). If the API refuses the effort, `setup` shows the API's message, drops the effort and checks the model at its default effort. If the API refuses the model, `setup` shows the message and asks for another model. When `--model` named the model, `setup` stops instead.

## Plain HTTP

fair-witness talks to DAMAP over plain `http://` only on this machine: `localhost`, `127.0.0.0/8` and `[::1]`. An example is a DAMAP [running locally](#running-damap-locally) at `http://localhost:8085`. Anywhere else the login would cross the network unencrypted. Anyone along the way could read it and act as you in DAMAP. With the username and password login, that includes your password.

`setup` and `run` refuse such a DAMAP URL before they send anything to it. They refuse a plain `http://` login server on another machine the same way. DAMAP tells them the login server's address. They reach a DAMAP or login server on this machine directly, even when `HTTP_PROXY` or `ALL_PROXY` names a proxy.

An API key goes over plain `http://` only to this machine, by the same rule. Anywhere else, anyone along the way could read the key and use it. fair-witness reaches an API on this machine directly, even when `HTTP_PROXY` or `ALL_PROXY` names a proxy. The proxy would get the key the same way.

For an API on another machine, use `https://`. Or reach the API at `http://localhost` through an SSH tunnel, such as `ssh -L 11434:localhost:11434 lab-machine` for Ollama on a lab machine. For a plain `http://` address on another machine, `setup` neither asks for a key nor sends the saved one. An API that needs no key still works there. `setup` refuses a key given with `--api-key` for such an address.

## Jev's API key

The default pre-filter `jev-files` asks TypeSafe's Jev through OpenRouter, as [Pre-filters](how-reviews-work.md#pre-filters) describes. OpenRouter needs an API key, which you create in OpenRouter's web interface. fair-witness never saves this key, so give it to `run` and `replay` in the environment each time:

```sh
read -rs FAIR_WITNESS_JEV_API_KEY   # paste the key, kept out of the history
export FAIR_WITNESS_JEV_API_KEY
fair-witness run
```

`--jev-api-key` takes the key too, but your shell history then keeps it. The key goes only to `--jev-url`.

When a pre-filter asks Jev on another machine and no key is given, `run` and `replay` stop at the start and say so. A Jev URL on this machine needs no key, such as a proxy at `http://localhost:8412/api/v1` that adds the key itself. To check without Jev, pass `--pre-filters=none` or set `FAIR_WITNESS_PRE_FILTERS=none`, and the model checks every change set. A `run` without a DMP or a model checks nothing and needs no key.

Each request to Jev holds parts of your files, so fair-witness refuses a plain `http://` Jev URL on another machine, also without a key. [What Jev gets](how-reviews-work.md#what-jev-gets) lists what the requests hold.

## What setup saves

Everything goes into a `.fair-witness/` folder at the root of the project:

- `config.toml`: DAMAP URL, DMP id, AI URL, model and effort. Safe to commit. `setup` writes it, and `run` writes it only when you choose a model with `m`.
- `credentials.toml`: your DAMAP session and the API key, each with the servers it was saved for. On macOS and Linux, only you can read it. `run` renews the session before each review and saves it here.
  - fair-witness sends each secret only to its servers. When a URL in `config.toml` changes, such as through a collaborator's commit, that URL gets neither secret. `run` then warns that it sends no API key, and asks you to log in again. With `--headless`, `run` stops instead of asking and says to log in with `setup`.
  - A file saved by an earlier version holds no servers. The first command that reads such a file takes the servers from `config.toml` and saves them in the file. A secret whose server `config.toml` does not name, such as an API key without an AI URL, is dropped, and `setup` asks for it again.
- `madmp.json`: the DMP chosen in `setup` as `run` last downloaded it from DAMAP's RDA export, with the DAMAP it came from. `setup` does not write this file. `run` writes it each time it downloads that DMP, which it does when it starts and before each review. When DAMAP cannot be reached as `run` starts, `run` checks against this copy, as [When `run` starts](how-reviews-work.md#when-run-starts) describes. The copy names the DMP's contributors with their e-mail addresses, so on macOS and Linux only you can read it.
- `state.json`: what the folder looked like when `run` last decided its changes, as each path with its size and modification time. [While `run` is off](how-reviews-work.md#while-run-is-off) describes how `run` uses it. File names can be personal data, so on macOS and Linux only you can read it. If you delete it, the next `run` starts over and reports nothing.
- `ignore`: a commented template for paths to leave out of checks. `setup` creates it if it is missing and leaves an existing file unchanged.
- `<file>.<random>.part`: what was left when fair-witness stopped while saving `<file>`. fair-witness first writes `config.toml`, `credentials.toml`, `madmp.json`, `state.json` and the `.gitignore` under such a name. It then renames the new file over the old one, so a failed save keeps the old file whole. You can delete these files.
- `log/`: what each `run` did, written by `run`.
  - `<start time>-events.jsonl` has one line of JSON for every change set, every step of its review and the verdict. The lines hold the time, the model and effort, the token counts and how long each reply took. To keep the file short, `run` writes the system prompt, the DMP and the model only before the first review and when they change. Each review names the version of the DMP it used, as [Following the DMP](scripting.md#following-the-dmp) describes. [Events](scripting.md#events) lists the lines.
  - `<start time>-diagnostics.log` has what happened outside the reviews, such as requests to DAMAP, folders that could not be read and notifications that failed. The `FAIR_WITNESS_LOG` environment variable sets how much it holds: `info` by default, `debug` for every request, `trace` for everything and `warn` for problems only. It accepts the syntax of `RUST_LOG`, such as `warn,fair_witness_core=debug`. At every level, the file leaves out the folder watcher's events below `warn`, one for each file event. It also leaves out everything that the API client logs. The client quotes the API's responses, and those can repeat the API key. The events log has what the model answered.

- `recording/`: what `fair-witness record` writes, as [Recording file activity](recording.md) describes. `events.jsonl` holds the recording, `lock` shows that a recorder runs, and `stop` asks it to stop. The recording names files and folders, so on macOS and Linux only you can read it.

The log holds everything the model read with its tools, which can be personal data from your research. Like `credentials.toml`, the log files are readable only by you on macOS and Linux. Delete the logs you no longer need.

A `.gitignore` inside `.fair-witness/` keeps `credentials.toml`, `madmp.json`, `state.json`, the `.part` files, `log/` and `recording/` out of git. You can run `fair-witness` from any subfolder. It finds `.fair-witness/` by looking upwards.

## What is ignored

Some files in a project are not research data, and checking them would only cost time and tokens. `run` does not report changes to them, and the model cannot read them:

- `.fair-witness/`, even in a subfolder, such as one that `setup` made there or that came with a colleague's folder
- `.git`, even in a subfolder, so a commit does not count as a change and the model cannot read a token in its `config`
- folders that tools fill on their own: `.venv/`, `venv/`, `__pycache__/`, `node_modules/`, `.ipynb_checkpoints/` and `core-dumps/`
- folders a tool tagged as a cache with a [`CACHEDIR.TAG`](https://bford.info/cachedir/) file. Cargo tags `target/`, and pytest, mypy and ruff tag `.pytest_cache/`, `.mypy_cache/` and `.ruff_cache/`.
- Python virtual environments, whatever their folder is called. A folder that holds a `pyvenv.cfg` file is one, as [PEP 405](https://peps.python.org/pep-0405/) describes. `python -m venv`, virtualenv and uv write that file. A link named `pyvenv.cfg` does not count.
- the folders of other version control systems: `.hg`, `.svn`, `.bzr`, `.jj/`, `CVS` and `_darcs`
- editor swap and backup files (`*.swp`, `*.swo`, `*.swx`, `.*.sw?`, `.*.kate-swp`, `*~`, `.#*`, `#*#`)
- what `patch` and merge tools leave behind (`*.orig`, `*.rej`)
- compiled programs and libraries (`*.o`, `*.a`, `*.so`, `*.la`, `*.lo`, `*.loT`, `*.class`, `*.elc`, `*.gmo`, `*.pyc`, `*.pyo`), the files autoconf and libtool write while they build (`autom4te`, `confdefs.h`, `config.status`, `confstat`, `conftest`, `libtool`) and VMware's `*.nvram`
- what macOS and Windows write beside your files (`.DS_Store*`, `._*`, `Thumbs.db`, `desktop.ini`)
- the locks and temporary files LibreOffice and Microsoft Office keep next to an open document (`.~lock.*#`, `~$*`, `.~*`, `~*.tmp`)
- Syncthing's files in a synced folder (`~syncthing~*`, and `.stfolder`, `.stignore` and `.stversions` at the project root)
- downloads that are not finished yet, from browsers (`*.part`, `*.crdownload`) and from the ownCloud and Nextcloud clients (`.*.~*`). A download shows up only under its final name.
- the journal and logs of the ownCloud and Nextcloud clients (`.sync_*.db*`, `._sync_*.db*`, `.csync_journal.db*`, `.owncloudsync.log*`, `.nextcloudsync.log*`, `.nextcloudpermissions.log*`)
- what a symbolic link leads to, such as a share linked into the project to reach large data without copying it. Only the link itself counts as a file.

Most patterns for compiled files match files only, so a folder called `model.o/` still counts. A pattern matches the whole name, so `results.orig.csv` still counts too. These patterns are the ones that the default exclude lists of at least two families of other tools agree on, without those that could hide research data.

To ignore more, edit `.fair-witness/ignore`, which `setup` creates with a commented template. It uses the syntax of a `.gitignore`. Paths are relative to the project root. A line starting with `!` undoes a rule, including a built-in one, a folder's cache tag or its `pyvenv.cfg`. No rule can undo the first two items, so `.fair-witness/` and `.git` are always skipped, wherever they are:

```gitignore
# scratch output of the analysis scripts
scratch/
*.log
# this project keeps data in a folder called venv
!venv/
```

`run` reads the file when it starts, so restart `run` after you change the file. A new rule does not make the files it skips look deleted. A rule you take back makes those files count as created at the next start. fair-witness does not use the project's own `.gitignore`, because data kept out of git is often the data the DMP is about.

## Keep your login out of a synced folder

A folder synced with ownCloud or Nextcloud works like any other. The sync client uploads `.fair-witness/` with everything else, though. Anyone the folder is shared with would then get your DAMAP session and API key from `credentials.toml`.

Before you set up a synced folder:

1. Add `credentials.toml` to the sync client's ignored files.
2. Run `fair-witness setup`.

If the client has already uploaded `credentials.toml`, ignoring the file now leaves the uploaded copy on the server. To make the uploaded copy useless:

1. Add `credentials.toml` to the sync client's ignored files.
2. Delete the uploaded copy from the server.
3. Replace the API key with a new one.
4. Run `fair-witness logout`. It ends the DAMAP session in the uploaded copy, unless you have logged in again since the client last uploaded the file.
5. Run `fair-witness setup` to log in again.

## Running DAMAP locally

With Docker installed, start DAMAP's development setup from a clone of [damap-backend](https://github.com/tuwien-csd/damap-backend):

```sh
git clone https://github.com/tuwien-csd/damap-backend
cd damap-backend
docker compose up -d --wait   # DAMAP at http://localhost:8085
docker compose down           # to stop it
```

Then run `fair-witness setup --url http://localhost:8085` and log in as `user` with password `user`.
