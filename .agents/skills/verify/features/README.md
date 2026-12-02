# fair-witness verification map

One file per command a researcher uses. Each lists what to prove, how a researcher gets there,
the exact steps with `drive.sh` and the traps. Start every journey from a new run folder:
`RUN=$(.agents/skills/verify/drive.sh new)`, then `drive.sh doctor "$RUN"`.

- Commands run from the repository root, with `D=.agents/skills/verify/drive.sh`.
- A journey that needs DAMAP uses TU Wien's at `https://damap.it.tuwien.ac.at` as `user` with
  password `user`. It is shared and its DMPs change, so pick a DMP by typing part of its title.
  Never start a local DAMAP.
- Report a journey you could not run with the command you tried and what was missing. A
  headless proof does not stand in for the screen, nor the screen for `setup`.

## Features

- [Set up a folder](setup.md): `fair-witness setup` and `fair-witness logout`.
- [Watch on the screen](screen.md): `fair-witness run` with the full-screen interface.
- [Watch headless](headless.md): `fair-witness run --headless`, its events and exit codes, and
  scripted change sequences through the scenario runner.
