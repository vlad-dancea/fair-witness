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

Check that it works with `fair-witness --version`.

## Quick start

You need a login for a DAMAP that holds a DMP for your project, and an AI model behind an OpenAI-compatible API. The defaults are TU Wien's DAMAP and TU Wien's Aqueduct model gateway. [What you need](docs/getting-started.md#what-you-need) gives their addresses and lists the alternatives.

1. In the folder you want to watch, run `fair-witness setup`. It logs you in to DAMAP and asks which DMP describes the folder and which model to use.
2. Run `fair-witness run` and leave it open while you work.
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
