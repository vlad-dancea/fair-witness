# Development

[mise](https://mise.jdx.dev) pins the Rust toolchain and defines the tasks, and CI runs the same ones. Run them at the repository root:

```sh
mise install            # the pinned Rust toolchain, with clippy and rustfmt
mise run dev -- setup   # run fair-witness from source
mise run format         # format the sources
mise run test           # run the tests
mise run test:record    # run the tests of `record`, which CI also runs on macOS and Windows
mise run scenarios      # run the scripted researcher sessions in scenarios/edge-cases/ and scenarios/realistic/
mise run check          # everything CI checks: formatting, clippy, the core's dependencies, tests, documentation links, scenarios, and the release plan
```

## The crates

[Architecture](architecture.md) describes the three crates in `crates/`, what each may depend on and how a change travels from the watcher to a verdict.

## Rules the code keeps

These rules hold across the crates:

- `fair-witness-core` has no terminal code. It never depends on ratatui, crossterm, dialoguer or notify-rust, and `cargo tree -p fair-witness-core` shows none of them. It never prompts or prints, so the review logic runs without the interface. The login asks the user for what it needs through the `Prompts` trait in the `damap` module, which the binary implements.
- Only `commands/` in the binary reads the working directory. It reads it once at startup and passes the `Project` it finds to the rest of the code.
- The model reads research data only through `review/tools.rs`. Every path stays inside the project folder and away from what the watcher's `Filter` skips. That is the `ReadBoundary` in `boundary.rs`, which holds `.fair-witness/`, where the login and the API key are stored, and `.git/`, and whatever the `NoiseRules` in `watcher/noise.rs` mark as noise. No noise rule can open the `ReadBoundary`. The walk in `review/tools/walk.rs` follows a path one name at a time and opens only folders and regular files, so the checks hold for the file it opens. A new tool goes through the same walk, keeps both limits and gets a test like the existing ones.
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

- One pull request covers one concern. Something unrelated that you find along the way gets its own branch and pull request, or a note for later. It never joins the current pull request.
- Keep commits small, and make each one pass `mise run check`. Write the title in the imperative, in sentence case and without a type prefix, such as "Release only pushes that change the binaries". The body explains why the change is needed.
- Write the description by the template in `.github/pull_request_template.md`. The pull request title becomes the title of the squash commit, so write it like a commit title.
- When `main` moves, merge it into the branch with `git fetch` and `git merge origin/main`, run `mise run check` again and push. Never rebase or force-push a branch with an open pull request. Review comments point at its commits, and the squash merge removes the merge commit anyway.

## Releasing

A push to `main` publishes a release once the `check` gate passes on it, if `main` differs from the latest release in `crates/` outside `crates/fair-witness-scenarios/`, `Cargo.toml`, `Cargo.lock`, `dist-workspace.toml`, `.github/workflows/release.yml`, or `scripts/release-{validate,build,publish}.sh`. When a pull request's `check` gate already passed on the exact same tree and base and no cache-key file changed, CI skips the duplicate build and test runs on `main`. Trigger `ci.yml` with `workflow_dispatch` on `main` to force a full recheck or refresh caches.

Changes to anything else, such as `.github/workflows/ci.yml`, the README, `docs/`, `mise.toml`, or the scenario runner, would build the same binaries and are not released. An unreleased change goes out with the next push that releases. The runner shares `Cargo.lock` with the binary, so a change to its dependencies that touches `Cargo.lock` still releases.

The `publish` job in `.github/workflows/ci.yml` tags the next version (the `version` in `crates/fair-witness/Cargo.toml`, or the next patch if that is already released) and dispatches `release.yml` on `main` with that tag. Running `release.yml` on `main` while checking out the validated tag lets each release reuse the dependency caches saved on `main`. `release.yml` uses [dist](https://github.com/axodotdev/cargo-dist) to build the binaries, checksums, and installers for Linux, macOS, and Windows and attaches them to a GitHub release. To start a new minor or major line, bump `version` in `crates/fair-witness/Cargo.toml`.

`dist-workspace.toml` sets `allow-dirty = ["ci"]` so `.github/workflows/release.yml` is maintained directly instead of generated by `dist generate`. `mise run check:dist` verifies that `dist plan` succeeds. Trigger `release.yml` with `publish` set to `false` to run a full multi-platform build without publishing a GitHub release.
