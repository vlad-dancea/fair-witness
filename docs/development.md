# Development

[mise](https://mise.jdx.dev) pins the Rust toolchain and defines the tasks, and CI runs the same ones. Run them at the repository root:

```sh
mise install            # the pinned Rust toolchain, with clippy and rustfmt
mise run dev -- setup   # run fair-witness from source
mise run format         # format the sources
mise run test           # run the tests
mise run scenarios      # run the scripted researcher sessions in scenarios/edge-cases/ and scenarios/realistic/
mise run check          # everything CI checks: formatting, clippy, the core's dependencies, tests, scenarios, release.yml matches dist
```

## The crates

`crates/` holds three crates:

- `fair-witness-core` is a library that watches the folder, talks to DAMAP and reviews changes.
- `fair-witness` is the binary with the commands, the setup questions and the full-screen interface.
- `fair-witness-scenarios` runs the scenarios in `scenarios/` against the binary, with a fake model or a real one. It is a development tool, and dist does not release it.

## Rules the code keeps

These rules hold across the crates:

- `fair-witness-core` has no terminal code. It never depends on ratatui, crossterm, dialoguer or notify-rust, and `cargo tree -p fair-witness-core` shows none of them. It never prompts or prints, so the review logic runs without the interface. The login asks the user for what it needs through the `Prompts` trait in the `damap` module, which the binary implements.
- Only `commands/` in the binary reads the working directory. It reads it once at startup and passes the `Project` it finds to the rest of the code.
- The model reads research data only through `review/tools.rs`. Every path stays inside the project folder and away from what the watcher's `Filter` skips, such as `.fair-witness/`, where the login and the API key are stored. The walk in `review/tools/walk.rs` follows a path one name at a time and opens only folders and regular files, so the checks hold for the file it opens. A new tool goes through the same walk, keeps both limits and gets a test like the existing ones.
- Errors use anyhow with context. A message the user sees says what went wrong. When a command fixes it, the message names that command.
- Clippy warnings fail the check. Fix the cause instead of adding an `allow`. When an `allow` is needed, a comment beside it says why.
- A new public type gets a one-sentence `///` comment. A function gets one only when its signature hides something.
- A comment explains why a choice is needed, not what the next line does.

## Tests and snapshots

Write few tests, each for behavior a user can see, and skip tests of plain constructors and accessors. Put them in a `#[cfg(test)] mod tests` beside the code they cover. Assert whole values or messages where you can, and check that a test fails when the behavior breaks. Tests of the commands as a user runs them live in `crates/fair-witness/tests/`.

Tests never talk to a real model. `testing.rs` in `fair-witness-core` is a fake model that answers like an OpenAI-compatible API. The other crates get it through the `testing` feature of `fair-witness-core`.

The screen, the debug pane and the model panel have snapshot tests with [insta](https://insta.rs). The snapshots hold the text and the styles, in `crates/fair-witness/src/tui/snapshots/`. After an intended change to what they show, update the snapshots and read the diff of the `.snap` files:

```sh
INSTA_UPDATE=always mise run test
```

Commit the `.snap` files with the change. CI never writes snapshots, so a stale snapshot fails the check.

The scenarios run scripted researcher sessions against `fair-witness run --headless`. [scenarios/README.md](../scenarios/README.md) explains how to run and write them. When you change the scenario format, update that README too.

To try a change to `damap/`, use TU Wien's DAMAP at `https://damap.it.tuwien.ac.at`, the default URL. Log in as `user` with password `user`.

## Documentation

When a command, an option, an environment variable or a file in `.fair-witness/` changes, update the user documentation in `docs/`. When the quick start changes, update the README.

After a change to the screen, record the picture in the README again with [`demo/record.sh`](demo/record.sh). Its header says what it needs, including an Aqueduct API key.

## Branches, commits and pull requests

`main` changes only through pull requests. The "Protect main" ruleset merges a pull request by squash, once the `check` job passes, the branch contains the latest `main` and every review thread is resolved. [.github/rulesets/README.md](../.github/rulesets/README.md) describes the ruleset.

- Name a branch `<kind>/<topic>` in lowercase kebab case, such as `docs/agents-guidelines` or `ci/release-only-binary-changes`. The kind is `feature`, `fix`, `ci`, `docs` or `chore`.
- One pull request covers one concern. Something unrelated that you find along the way gets its own branch and pull request, or a note for later. It never joins the current pull request.
- Keep commits small, and make each one pass `mise run check`. Write the title in the imperative, in sentence case and without a type prefix, such as "Release only pushes that change the binaries". The body explains why the change is needed.
- Write the description by the template in `.github/pull_request_template.md`. The pull request title becomes the title of the squash commit, so write it like a commit title.
- When `main` moves, merge it into the branch with `git fetch` and `git merge origin/main`, run `mise run check` again and push. Never rebase or force-push a branch with an open pull request. Review comments point at its commits, and the squash merge removes the merge commit anyway.

## Releasing

A push to `main` publishes a release once `mise run check` passes on it, if `main` differs from the latest release in `crates/` outside `crates/fair-witness-scenarios/`, `Cargo.toml`, `Cargo.lock`, `dist-workspace.toml` or `.github/workflows/release.yml`. The `changes` job in `.github/workflows/ci.yml` decides. Changes to anything else, such as `.github/workflows/ci.yml`, the README, `docs/`, `mise.toml` or the scenario runner, would build the same binaries and are not released. An unreleased change goes out with the next push that releases. The runner shares `Cargo.lock` with the binary, so a change to its dependencies that touches `Cargo.lock` still releases.

The `publish` job in `.github/workflows/ci.yml` tags the next version (the `version` in `crates/fair-witness/Cargo.toml`, or the next patch if that is already released) and starts `release.yml`, which builds the binaries and installers for Linux, macOS and Windows and attaches them to a GitHub release. To start a new minor or major line, bump `version` in `crates/fair-witness/Cargo.toml`.

[dist](https://github.com/axodotdev/cargo-dist) generates the release workflow, which also plans a release on every pull request. Do not edit `release.yml` by hand. After changing `dist-workspace.toml`, run `dist generate`.
