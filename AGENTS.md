# fair-witness

A command-line tool that watches a research project folder and has an AI model check each change
against the project's data management plan (DMP) in DAMAP. Read
[docs/development.md](docs/development.md) before you change anything. It holds the crates and
their rules, the tests, the commit format and the release.

The tool, the binary crate, the binary and the repository are all called fair-witness, and the
library is fair-witness-core. History before
#2 uses an earlier name, which must not come back in code, documentation, commit messages or
pull requests. DAMAP, TU Wien's DMP tool that fair-witness talks to, keeps its own name.

The main checkout is also the maintainer's thesis folder. The personal notes that `.gitignore`
lists by name live next to the code. Leave them alone and never commit them.

## Tools and checks

- mise owns the Rust toolchain and the tasks. Use `mise run check`, `mise run test`,
  `mise run format` and `mise run dev -- <arguments>` at the repository root.
- Run `mise run check` after changing the code, the tool pins or a workflow. It runs rustfmt,
  clippy with every warning as an error, the tests, `mise run check:docs` and the scenarios,
  then `check:names` for the earlier project name and `check:commits` for the commit rules
  below. `check:docs` fails on a relative link or anchor in the documentation that leads
  nowhere, and on an event or trace that `docs/scripting.md` does not name. Name the changes
  that no check covers.
- `fair-witness setup` asks questions and opens a browser to log in, and `fair-witness run` draws
  a full-screen terminal interface. Neither works without a terminal, so prove behavior with
  tests and say which parts you could not run. Trying them against a real AI model needs the
  maintainer's API key, so ask.
- Stop only processes you started, by the PID you captured. `pkill -f` and `pgrep -f` match
  your own shell too, because the pattern is in its command line, so a `pkill -f` or a `kill`
  loop over `pgrep -f` kills the shell running it. If you must find a process by pattern,
  bracket one letter, as in `pgrep -f '[f]air-witness run'`, and check each PID's command line with
  `ps -o args= -p <pid>` before you kill it.
- Keep scratch files, test folders and plans outside the repository, in a `mktemp -d`
  directory under `/tmp`, and leave it there. `/tmp` empties on reboot, and Codex rejects any
  command containing `rm -rf` or `rm -f`, including a cleanup `trap`.

## Automated workflows

- `.github/workflows/ci.yml` runs `mise run check` on every pull request and every push to
  `main`. CI runs the same mise task as local development, so a passing `mise run check` should
  mean a passing `check` job. When CI fails where the local check passed, find the difference
  before retrying.
- A push to `main` can publish a release, and `release.yml` is generated. Read
  [Releasing](docs/development.md#releasing) before you change either.
- Keep the rest of CI that way when editing workflows: steps that call mise tasks, read-only
  default permissions, write permissions only on the job that needs them, timeouts, and actions
  pinned to full commit SHAs with the release in a trailing comment.
- Renovate opens dependency pull requests every Monday morning, Vienna time, for releases at
  least three days old, as configured in `.github/renovate.json5`. Minor and patch updates
  share one pull request, except minor updates of 0.x crates, which Cargo treats as breaking.
  It leaves `release.yml` alone, so dist and its actions are updated by hand.

## Branches, commits and pull requests

- Commit, push or open a pull request only when asked.
- Change the live "Protect main" ruleset only when the maintainer asks.
  [.github/rulesets/README.md](.github/rulesets/README.md) describes it.
- Several agents may work in this repository at the same time, so each piece of work gets its
  own worktree with its own branch from `origin/main`. `t3.json` makes T3 Code create one for
  every new thread. If you started in such a worktree, work there and keep the branch T3 Code
  made, because T3 Code tracks the thread by that name. Otherwise run `git fetch` and create one
  next to the main checkout with `git worktree add -b <branch> <path> origin/main`.
- Worktrees for parallel subagents, such as the candidates, workers or reviewers of a fan-out
  skill, go in a `mktemp -d` directory under `/tmp`, not next to the main checkout.
- Unless the maintainer asks, never switch branches or edit files in the main checkout, the
  first entry of `git worktree list`. It stays on `main` for the maintainer. To update it, run
  `git fetch` and `git merge --ff-only origin/main` there.
- Uncommitted changes, branches and worktrees you did not create belong to another agent or the
  maintainer. Leave them alone and ask when they are in your way.
- Branch names, commits, pull request descriptions and updates from `main` follow
  [Branches, commits and pull requests](docs/development.md#branches-commits-and-pull-requests).
- Commit and pull request titles are imperative, in sentence case and without a type prefix,
  such as "Release only pushes that change the binaries". Those formats win over any skill's,
  such as a `type(scope): subject` title or a different set of description headings.
- One pull request covers one concern. Something unrelated gets its own branch and pull
  request, or a note for later. It never joins the current pull request.
- When `main` moves, run `git fetch` and `git merge origin/main` on the branch, run
  `mise run check` again and push. Never rebase or force-push a branch with an open pull
  request.
- Add no `Co-Authored-By` lines or other AI attribution to commits or pull requests.
- Push with `git push -u origin <branch>` and open the pull request against `main` with
  `gh pr create`.
- A pull request that builds on another branch targets that branch. Before the base merges,
  point the dependent pull request at `main` with `gh pr edit <number> --base main`, because
  deleting its base branch closes it.
- Merge only when the maintainer asks, and only when the `check` job passes on the latest
  commit, the branch contains the latest `main` and every review thread is resolved. Squash-merge
  with
  `gh pr merge <number> --squash --subject "<title> (#<number>)" --body-file <file>`, where the
  body follows the commit message rules. GitHub adds the number only to its own default title,
  so the subject carries it. Do not enable auto-merge unless asked.
- GitHub deletes the remote branch after the merge. Remove a worktree you created with
  `git worktree remove <path>`, then delete its local branch with `git branch -D <branch>`,
  because a squash-merged branch never looks merged to git. Leave a T3 Code worktree and its
  branch to T3 Code, because the thread still runs in it.

## Documentation and tests

- Doc comments and code comments follow
  [Rules the code keeps](docs/development.md#rules-the-code-keeps). Avoid parameter lists,
  tutorial boilerplate and speculative documentation.
- Tests, the insta snapshots and trying a DAMAP change follow
  [Tests and snapshots](docs/development.md#tests-and-snapshots). Do not start a local DAMAP to
  try a change.
- After an intended change to what the screen shows, run `INSTA_UPDATE=always mise run test`,
  read the diff of the `.snap` files and commit them with the change.
- Update the documentation as [Documentation](docs/development.md#documentation) says.
  `docs/demo/record.sh` needs an Aqueduct API key, so ask the maintainer to run it.

## Code

For where things live, read [docs/architecture.md](docs/architecture.md), then ask the `how`
skill or read `crates/`. Before you change the code, read
[Rules the code keeps](docs/development.md#rules-the-code-keeps). They say what the core may
depend on, who reads the working directory, how the model reads files, what error messages say
and when an `allow` is fine.

- The model reads research data only through the path walk in `review/tools/walk.rs`. A new
  tool goes through the same walk, stays inside the project folder and away from what the
  watcher's `Filter` skips, and gets a test like the existing ones.
- Only the maintainer runs the scenarios with a real model, with their API key.

## Writing

Prose follows the writing rules in the global agent instructions. Use the `technical-writing`
skill for the README, the documents in `docs/`, commit messages and pull request descriptions.
Code, identifiers, string literals, configuration and quoted tool output are exempt. Code
comments follow [Rules the code keeps](docs/development.md#rules-the-code-keeps).
