# Getting started

This tutorial sets up a project folder, makes a change that contradicts its DMP and reads the verdict.

## What you need

- **A DAMAP instance** you can log in to, with at least one DMP. The default is TU Wien's, [damap.it.tuwien.ac.at](https://damap.it.tuwien.ac.at). To run one locally, see [Running DAMAP locally](configuration.md#running-damap-locally).
- **An AI model behind an OpenAI-compatible API.** The default is TU Wien's [Aqueduct](https://aqueduct.ai.datalab.tuwien.ac.at) gateway (`https://aqueduct.ai.datalab.tuwien.ac.at/v1`). Create an API token in its web interface. A local [Ollama](https://ollama.com) (`http://localhost:11434/v1`), OpenAI, or anything else that serves `/v1/models` and `/v1/chat/completions` with tool calling works too.

The [README](../README.md#install) shows how to install fair-witness.

## Set up a folder

Go to the folder you want to watch and run `setup`:

```sh
cd ~/research/my-project
fair-witness setup
```

It asks four things, in order:

1. **DAMAP URL.** The address you open DAMAP at in the browser (default `https://damap.it.tuwien.ac.at`).
2. **Login.** A browser window opens on DAMAP's login page. Confirm the code shown in the terminal. If DAMAP's login server does not allow browser login, as at TU Wien, you're asked for your username and password instead.
3. **DMP.** Pick the DMP that describes this folder. Type to filter the list.
4. **AI model.** Enter the API's URL (default Aqueduct) and, if it needs one, an API key. Aqueduct does. Then pick a model from the ones the API offers.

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

Run `setup` again any time to switch DMP, model or DAMAP instance. It remembers your previous answers and offers to keep you logged in. [Running setup again](configuration.md#running-setup-again) explains what it keeps, and [Setting up without prompts](configuration.md#setting-up-without-prompts) how to pass the answers as flags.

`setup` saves its answers in a `.fair-witness/` folder at the root of the project, as described in [What setup saves](configuration.md#what-setup-saves). Some files are left out of checks, as described in [What is ignored](configuration.md#what-is-ignored).

## Watching a folder

### 1. Start watching

```sh
fair-witness run
```

The DMP is downloaded and the screen opens:

```
╭ fair-witness ─────────────────────────────────────────────────────╮
│Watching /home/you/research/my-project                             │
│Comparing changes with project #3 - Soil samples 2026.             │
│Using your-model from https://aqueduct.ai.datalab.tuwien.ac.at/v1. │
╰───────────────────────────────────────────────────────────────────╯
╭ Changes ──────────────────────────────────────────────────────────╮
│No changes yet.                                                    │
╰───────────────────────────────────────────────────────────────────╯
 q quit  ↑↓ PgUp PgDn scroll  End latest  d debug  m model
```

- The **header** shows the folder, the DMP and the model.
- The **Changes** pane lists what happens in the folder and what the AI makes of it.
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

When the AI is done, its verdict appears under the set it belongs to:

```
created: data                                                    #1
created: data/patients.csv                                       #1
 ↳ contradicts the DMP (dataset[0].personal_data): The file holds
   names and diagnoses of patients, but the DMP says the project
   collects no personal data.
```

- **`in line with the DMP`** (green): nothing to do.
- **`contradicts the DMP`** (red): the AI names the DMP field it clashes with and explains why. You also get a **desktop notification**, so you see it even when the terminal is in the background.
- **`review failed`**: the model could not be reached, or gave no verdict. The reason is shown next to it, and so is what comes next, as [When a review fails](how-reviews-work.md#when-a-review-fails) describes.

What you do about a contradiction is up to you. Either undo the change, or, if the plan has changed, update the DMP in DAMAP. The next review goes by the new version.

### 4. See what the AI did

Press `d` to open the **debug pane** next to the change list. It shows each review step by step: the prompt with the DMP, every request to the model, the tools it called with their results, its reasoning (if the model shares it), the token counts, how long each reply took, and how long a request waited before it went again when the API had too many or failed in a way that may go away.

- `Tab` switches which pane the arrow keys scroll.
- `c` collapses or expands long blocks, such as the DMP JSON.
- `d` hides the pane again.

This is the place to look when a verdict seems wrong. The log in `.fair-witness/log/` holds the same steps, so a review can still be read after `run` quits.

### 5. Switch the model

Press `m` to change the model without restarting. [The model panel](commands.md#the-model-panel) lists its keys.

To use a different API or key, quit and run `fair-witness setup`.

### 6. Stop

Press `q`, `Esc` or `Ctrl+C`. Your login is kept, so the next `run` starts right away.

## Next steps

- [Commands](commands.md) lists every command, option, key and exit code.
- [How reviews work](how-reviews-work.md) explains how changes become sets, what the AI reads and what happens when a review fails or `run` is off.
- [Configuration](configuration.md) describes the files in `.fair-witness/` and what is ignored.
