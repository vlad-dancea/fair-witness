# Set up a folder

`fair-witness setup` asks for the DAMAP URL, logs in, lets the researcher pick a DMP and a model,
checks the model and saves the answers in `.fair-witness/`. `fair-witness logout` ends the DAMAP
session and forgets the login.

## Sub-features

- `setup-prompts`: the four questions in order, with the defaults in brackets.
- `setup-login`: the username and password login, since TU Wien's DAMAP has no browser login.
- `setup-dmp`: the DMP list, filtered by typing.
- `setup-model`: `--ai-url` and `--model` skip their questions, and the model is checked once.
- `setup-saved`: `config.toml`, `credentials.toml`, `ignore` and `.gitignore` in `.fair-witness/`.
- `setup-refusals`: plain HTTP to another machine and a key without `--ai-url` stop before
  anything is sent.
- `logout`: ends the session on the server and empties the saved login.

## How to get to it (user POV)

- Run `fair-witness setup` in the project folder, with or without the flags of
  `docs/configuration.md#setting-up-without-prompts`.
- Run `fair-witness logout` in a folder that is set up.

## Driving it with drive.sh

Preconditions: `doctor` says TU Wien's DAMAP is reachable and nothing is `STALE`.

- **Refusal.** In the new run's empty project,
  `$D tui "$RUN" plain fair-witness setup --url http://damap.example.org`, then `look`. It ends
  with `Use DAMAP's https:// address, or a DAMAP on this machine, ...` and `[exited 1]`, and
  `ls -A "$RUN/project"` prints nothing.
- **Start.** `URL=$($D fake "$RUN" models check)`, then
  `$D tui "$RUN" setup fair-witness setup --ai-url "$URL" --model fake` and `$D look "$RUN" setup`.
  The screen asks `DAMAP URL (as opened in the browser) [https://damap.it.tuwien.ac.at]:`.
- **DAMAP.** `$D keys "$RUN" setup Enter`, wait 4 seconds, `look`. It says
  `Connected to DAMAP Tool at https://damap.it.tuwien.ac.at` and asks `Username:`.
- **Login.** `$D keys "$RUN" setup -l user`, `$D keys "$RUN" setup Enter`, then the same for the
  password. After about 6 seconds `look` shows `DMP for this folder (type to filter)` and a list.
- **DMP.** `$D keys "$RUN" setup -l "Urban Heat"`, `$D keys "$RUN" setup Enter`. `look` ends with
  `Changes will be checked with fake.`, `Run \`fair-witness run\` to start watching this folder.`,
  `Edit <project>/.fair-witness/ignore to choose which paths to ignore.` and `[exited 0]`.
- **Side effects.** `cat "$RUN/project/.fair-witness/config.toml"` names the DMP id, the fake
  model's URL and `model = "fake"`. `$RUN/evidence/fake-0-requests.txt` holds
  `GET /v1/models` and then `POST /v1/chat/completions`.
- **Logout.** `$D cleanup "$RUN"` prints `Logged out, and the DAMAP session has ended.` To prove
  logout alone, run `$D tui "$RUN" out fair-witness logout` before cleanup.

## Gotchas

- The fake model answers in the order of its arguments, whatever the path, and exits after the
  last. A request after that finds the port closed.
- The fake model's port changes on every start, so the `[ai]` URL saved by `setup` is dead once
  its fake model has answered. A later `run` needs `--ai-url` and `--model fake` again.
- `setup` saves no `madmp.json`. The first `run` downloads it.
