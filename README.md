# fair-witness

fair-witness watches a research project folder and has an AI model check each change against the project's data management plan (DMP) in [DAMAP](https://github.com/tuwien-csd/damap-backend). It is for researchers who keep their DMP in DAMAP and want to know as soon as their files stop matching it. For example, it flags a survey export with names in a project whose DMP says the project holds no personal data.

![fair-witness watching a project: new sensor readings are in line with the DMP, and a survey export with names and e-mail addresses contradicts it](docs/demo/demo.gif)

## Install

macOS and Linux:

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/vlad-dancea/fair-witness/releases/latest/download/fair-witness-installer.sh | sh
```

Windows (PowerShell):

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/vlad-dancea/fair-witness/releases/latest/download/fair-witness-installer.ps1 | iex"
```

The installer adds its folder to your PATH for terminals you open afterwards. Open a new terminal and check that it works with `fair-witness --version`.

### Uninstall

fair-witness keeps its settings and recordings in the `.fair-witness/` folder of each project, so remove those folders yourself. If you start `fair-witness record` at login, remove that first, as [Start recording at login](docs/recording.md#start-recording-at-login) shows.

On macOS and Linux, delete `~/.local/bin/fair-witness`, the folder `~/.config/fair-witness/` and the file `~/.config/fish/conf.d/fair-witness.env.fish`. Then remove the line `. "$HOME/.config/fair-witness/env.sh"` from `~/.profile`, `~/.bashrc`, `~/.bash_profile` and `~/.zshrc`, wherever the installer added it.

On Windows, run this in PowerShell. The last two lines take `.local\bin` out of your PATH, so leave them out if other programs are installed there.

```powershell
Remove-Item "$env:USERPROFILE\.local\bin\fair-witness.exe"
Remove-Item -Recurse "$env:LOCALAPPDATA\fair-witness"
$path = [Environment]::GetEnvironmentVariable('Path', 'User')
[Environment]::SetEnvironmentVariable('Path', (($path -split ';') | Where-Object { $_ -and $_ -ne "$env:USERPROFILE\.local\bin" }) -join ';', 'User')
```

## Quick start

You need a login for a DAMAP that holds a DMP for your project, and an AI model behind an OpenAI-compatible API. The defaults are TU Wien's DAMAP and TU Wien's Aqueduct model gateway. By default, TypeSafe's Jev clears harmless changes before the model sees them, which needs an OpenRouter API key. [What you need](docs/getting-started.md#what-you-need) gives their addresses and lists the alternatives.

1. In the folder you want to watch, run `fair-witness setup`. It logs you in to DAMAP and asks which DMP describes the folder and which model to use.
2. Export your OpenRouter key as `FAIR_WITNESS_JEV_API_KEY`, then run `fair-witness run` and leave it open while you work. Without a key, run `fair-witness run --pre-filters=none`, and the model checks every change.
3. Change files in the folder as you usually do. A few seconds later the changes show up, followed by the model's verdict. A contradiction names the DMP field it clashes with and also shows a desktop notification.

## Documentation

- [Getting started](docs/getting-started.md): setting up a folder, making a change and reading the verdict
- [Commands](docs/commands.md): the commands, their options, the exit codes and the keys
- [How reviews work](docs/how-reviews-work.md): change sets, what the model reads, failed reviews and changes while `run` is off
- [Configuration](docs/configuration.md): setup without prompts, API keys, the files in `.fair-witness/`, what is ignored and a local DAMAP
- [Running from a script](docs/scripting.md): `fair-witness run --headless`, its events and its exit codes, and `fair-witness replay` for a git history
- [Recording file activity](docs/recording.md): `fair-witness record`, which writes every file event in a folder down for a study, and its record format
- [Troubleshooting](docs/troubleshooting.md): what the error messages mean and what to do
- [Development](docs/development.md): the crates and their rules, tests, pull requests and releases
- [Architecture](docs/architecture.md): how the crates divide the work and how a change becomes a verdict, for contributors

## License

fair-witness is released under the [MIT License](LICENSE).
