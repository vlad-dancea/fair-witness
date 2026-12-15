# Getting started

This tutorial sets up a project folder, makes a change that contradicts its DMP and reads the verdict.

## What you need

- **A DAMAP instance** of version 5.0.1 or later that you can log in to, with at least one DMP. The default is TU Wien's, [damap.it.tuwien.ac.at](https://damap.it.tuwien.ac.at). To run one on your own machine, see [Running DAMAP locally](configuration.md#running-damap-locally).
- **An AI model behind an OpenAI-compatible API.** The default is TU Wien's [Aqueduct](https://aqueduct.ai.datalab.tuwien.ac.at) gateway (`https://aqueduct.ai.datalab.tuwien.ac.at/v1`). Create an API token in its web interface. Any other API works if it serves `/v1/models` and `/v1/chat/completions` with tool calling, such as a local [Ollama](https://ollama.com) (`http://localhost:11434/v1`) or OpenAI.
- **An [OpenRouter](https://openrouter.ai) API key**, for TypeSafe's Jev. Jev clears harmless change sets before the model sees them, as [Pre-filters](how-reviews-work.md#pre-filters) describes. Without a key, turn Jev off with `--pre-filters=none`, and the model checks every change set.

The [README](../README.md#install) shows how to install fair-witness.

## Set up a folder

Go to the folder you want to watch and run `setup`:

```sh
cd ~/research/my-project
fair-witness setup
```

It asks four things, in order:

1. **DAMAP URL.** The address you open DAMAP at in the browser (default `https://damap.it.tuwien.ac.at`).
2. **Login.** A browser window opens on DAMAP's login page. Confirm the code shown in the terminal. If DAMAP's login server does not allow browser login, as at TU Wien, `setup` asks for your username and password instead.
3. **DMP.** Pick the DMP that describes this folder. Type to filter the list.
4. **AI model.** Enter the API's URL (default Aqueduct). Enter an API key if the API needs one, as Aqueduct does. Then pick a model from the ones the API offers.

```
$ fair-witness setup
DAMAP URL (as opened in the browser) [https://damap.it.tuwien.ac.at]:
Connected to DAMAP Tool at https://damap.it.tuwien.ac.at
Not logged in.
Browser login is not enabled for Keycloak client "damap"; using username and password instead.
Username: you
Password: [hidden]
DMP for this folder (type to filter): #3 Soil samples 2026, changed 2026-09-30
AI API URL (OpenAI-compatible) [https://aqueduct.ai.datalab.tuwien.ac.at/v1]:
API key (empty for none): [hidden]
Model (type to filter): your-model
Changes will be checked with your-model.
Run `fair-witness run` to start watching this folder.
Edit /home/you/research/my-project/.fair-witness/ignore to choose which paths to ignore.
```

With browser login, the login lines are instead:

```
To log in, open https://damap.example.org/auth/realms/damap/device?user_code=ABCD-EFGH
and confirm the code ABCD-EFGH
```

Run `setup` again any time to switch DMP, model or DAMAP instance. [Running setup again](configuration.md#running-setup-again) explains what it keeps. [Setting up without prompts](configuration.md#setting-up-without-prompts) shows how to pass the answers as flags.

`setup` saves its answers in a `.fair-witness/` folder at the root of the project. [What setup saves](configuration.md#what-setup-saves) lists its files, and [What is ignored](configuration.md#what-is-ignored) lists the files that `run` leaves out of checks.

## Watching a folder

### 1. Start watching

Give `run` your OpenRouter key for Jev, which fair-witness never saves, and start it:

```sh
read -rs FAIR_WITNESS_JEV_API_KEY   # paste the key, kept out of the history
export FAIR_WITNESS_JEV_API_KEY
fair-witness run
```

Without an OpenRouter key, run `fair-witness run --pre-filters=none` instead. The model then checks every change set, and the header leaves out the line about Jev.

`run` downloads the DMP and opens the screen:

```
╭ fair-witness ─────────────────────────────────────────────────────╮
│Watching /home/you/research/my-project                             │
│Comparing changes with project #3 - Soil samples 2026.             │
│Jev clears harmless change sets first (jev-files).                 │
│Using your-model from https://aqueduct.ai.datalab.tuwien.ac.at/v1. │
╰───────────────────────────────────────────────────────────────────╯
╭ Changes ──────────────────────────────────────────────────────────╮
│No changes yet.                                                    │
╰───────────────────────────────────────────────────────────────────╯
 q quit  ↑↓ PgUp PgDn scroll  End latest  d debug  m model
```

- The **header** shows the folder, the DMP, the pre-filters that may clear a change set first and the model.
- The **Changes** pane lists the changes in the folder and the model's verdict on each set.
- The **bottom line** lists the keys you can press.

Leave it running while you work. Use your file manager, scripts or any other tool as usual.

### 2. Make a change

In another terminal, or in your file manager, add a file to the project:

```sh
mkdir -p data
printf 'name,birthdate,diagnosis\nAnna Muster,1980-04-02,asthma\n' > data/patients.csv
```

About five seconds later, the changes show up as one numbered **change set**:

```
created: data                                                    #1
created: data/patients.csv                                       #1
  ⠋ checking against the DMP… 4s
```

`created`, `changed`, `renamed` and `deleted` are colored so you can tell them apart. [How changes become sets](how-reviews-work.md#how-changes-become-sets) explains when a set ends.

### 3. Read the verdict

When the model has checked the set, its verdict appears under the set:

```
created: data                                                    #1
created: data/patients.csv                                       #1
 ↳ contradicts the DMP (dataset[0].personal_data → "yes"): The file
   holds names and diagnoses of patients, but the DMP says the
   project collects no personal data.
```

- **`in line with the DMP`** (green): nothing to do.
- **`contradicts the DMP`** (red): for each DMP statement the change clashes with, the model names the field and the value that would make the DMP describe the folder again, and it explains why. You also get a **desktop notification**, so you see the verdict even when the terminal is in the background.
- **`review failed`**: the model could not be reached or gave no verdict. The line shows the reason and what comes next, as [When a review fails](how-reviews-work.md#when-a-review-fails) describes.

You decide what to do about a contradiction. Undo the change, or update the DMP in DAMAP if the plan has changed. The next review uses the new version of the DMP.

### 4. See what the model did

Press `d` to open the **debug pane** next to the Changes pane. It shows each review step by step:

- the prompt with the DMP, and each request to the model
- the tools the model called, with their results
- the model's reasoning, if the model shares it
- the token counts and how long each reply took
- each wait before fair-witness sent a failed request again

Press `Tab` to switch which pane the arrow keys scroll, and `c` to collapse or expand long blocks such as the DMP JSON. Press `d` again to hide the pane.

Look here when a verdict seems wrong. The events log in `.fair-witness/log/` holds the same steps, so you can still read a review after `run` quits.

### 5. Switch the model

Press `m` to change the model without restarting `run`. [The model panel](commands.md#the-model-panel) lists its keys.

### 6. Stop

Press `q`, `Esc` or `Ctrl+C`. fair-witness keeps your login, so the next `run` starts without asking you to log in.

## Next steps

- [Commands](commands.md) lists every command, option, key and exit code.
- [How reviews work](how-reviews-work.md) explains how changes become sets, what the model reads and what happens when a review fails or `run` is off.
- [Configuration](configuration.md) describes the files in `.fair-witness/` and what is ignored.
