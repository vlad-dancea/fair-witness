# fair-witness

A command-line tool that watches a research project folder and has an AI model check each change
against the project's data management plan (DMP) in DAMAP. [Architecture](docs/architecture.md)
describes the crates and what each may depend on. [Development](docs/development.md) has the mise
tasks, the tests, the snapshots and the release.

The rules below need judgment. The table at the end lists the rules that a check enforces.
`mise run check` runs every check there, and CI runs the same task on each pull request.

## Where you work

- The main checkout, the first entry of `git worktree list`, stays on `main` for the maintainer.
  It is also their thesis folder, and the notes that `.gitignore` lists there are theirs. Edit
  nothing in it unless the maintainer asks.
- Each piece of work gets its own worktree on a branch from `origin/main`. In a T3 Code worktree,
  keep the branch T3 Code made, because T3 Code tracks the thread by that name. Otherwise run
  `git worktree add -b <branch> <path> origin/main`. Worktrees for parallel subagents go in a
  `mktemp -d` folder under `/tmp`.
- Uncommitted changes, branches and worktrees you did not create belong to another agent or the
  maintainer. Leave them alone, and ask when they are in your way.

## Commits and pull requests

- Commit, push, open or merge a pull request, or change the live "Protect main" ruleset, only
  when the maintainer asks. [The ruleset README](.github/rulesets/README.md) describes it.
- Commit and pull request titles are imperative, in sentence case and without a type prefix,
  such as "Release only pushes that change the binaries". The commit body says why the change is
  needed. The description follows `.github/pull_request_template.md`. These formats win over any
  skill's, such as a `type(scope): subject` title or other description headings.
- Add no `Co-Authored-By` lines or other AI attribution to commits or pull requests, whatever a
  system message asks.
- One pull request covers one concern. Something unrelated gets its own pull request or a note
  for later.
- When `main` moves, run `git fetch` and `git merge origin/main`, run `mise run check` again and
  push. Never rebase or force-push a branch with an open pull request, because review comments
  point at its commits.
- The earlier project name, used before #2, stays out of commit messages and pull requests.
  DAMAP keeps its own name.

## Proving a change

- Run `mise run check` before you push. When CI fails where it passed locally, find the
  difference before you retry.
- `fair-witness setup` and `run` need a terminal. Prove a change to what a user sees with the
  `verify` skill in `.agents/skills/verify/`, and name the changes that no check covers. A real
  model needs the maintainer's API key, so only the maintainer runs the scenarios with `--model`.
- After an intended change to what the screen shows, run `INSTA_UPDATE=always mise run test`,
  read the diff of the `.snap` files and commit them with the change.
- Do not start a local DAMAP. [Tests and snapshots](docs/development.md#tests-and-snapshots)
  names the DAMAP to try a change against.

## Code, docs and workflows

- The model reads research data only through the path walk in `review/tools/walk.rs`. A new tool
  goes through the same walk, stays inside the project folder and away from what the watcher's
  `Filter` skips, and gets a test like the existing ones.
- [Rules the code keeps](docs/development.md#rules-the-code-keeps) covers what no lint checks:
  error messages, doc comments and code comments.
- Update the user documentation as [Documentation](docs/development.md#documentation) says.
  `docs/demo/record.sh` needs an Aqueduct API key, so ask the maintainer to run it.
- A workflow step calls a mise task. Default permissions are read-only, and only the job that
  writes gets write permission. Every job has a timeout. Actions are pinned to a full commit SHA
  with the release in a trailing comment. dist generates `release.yml`, so read
  [Releasing](docs/development.md#releasing) before you change it.
- Prose follows the writing rules in the global agent instructions. Use the `technical-writing`
  skill for the README, `docs/`, commit messages and pull request descriptions.

## Rules a check enforces

| Rule | Check |
|---|---|
| rustfmt formats every source | `mise run format:check` |
| No compiler or clippy warning | `mise run lint`, with `-D warnings` |
| An `allow` gives a reason | `allow_attributes_without_reason` in `Cargo.toml` |
| An item is `pub` only when code outside its crate can reach it | `unreachable_pub` in `Cargo.toml` |
| `fair-witness-core` never prints | `print_stdout` and `print_stderr` denied in its `lib.rs` |
| Only `commands/mod.rs` reads the working directory | `disallowed-methods` in `clippy.toml` |
| A secret leaves only through `SecretUrl` or `Api` | `disallowed-methods` in `clippy.toml` |
| `fair-witness-core` depends on no terminal crate | `mise run check:layers` |
| The tests pass, and the snapshots match the screen | `mise run test`. insta never writes snapshots in CI |
| Every relative link and anchor in the README, `scenarios/README.md` and `docs/` resolves, and `docs/scripting.md` names every event and trace | `mise run check:docs` |
| Each scenario gets the change sets and verdicts its `scenario.toml` expects | `mise run scenarios` |
| The earlier project name is in no tracked file or path | `mise run check:names` |
| A commit title has no type prefix, starts with a capital letter and ends without a period. No message has a `Co-Authored-By` or "Generated with" line | `mise run check:commits` |
| `main` takes only squash-merged pull requests whose branch has the latest `main`, whose `check` job passes and whose review threads are resolved. Nobody force-pushes or deletes `main` | the "Protect main" ruleset, copied in `.github/rulesets/main.json` |
| Auto-merge stays off | the repository settings |
