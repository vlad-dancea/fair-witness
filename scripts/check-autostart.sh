#!/usr/bin/env bash
# Runs the steps of "Start recording at login" in docs/recording.md on Linux or macOS: installs
# fair-witness where the installer puts it, saves the entry from the docs and loads it, checks
# that the recording runs and records a file, stops it with `record stop` and removes the entry.
# It changes the user's login items, so it runs only in CI.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

if [ "${CI:-}" != true ]; then
  echo "error: this script makes fair-witness start at login, so it runs only in CI, where CI=true" >&2
  exit 1
fi

docs=docs/recording.md
fair_witness="$HOME/.local/bin/fair-witness"
phd="$HOME/phd"
events="$phd/.fair-witness/recording/events.jsonl"

# Prints the code block of the docs in language $1, of which there is one.
block() {
  awk -v open="\`\`\`$1" '$0 == open { on = 1; next } on && $0 == "```" { exit } on' "$docs"
}

# Runs the command in "$@" once a second until it succeeds, for at most a minute.
wait_for() {
  for _ in $(seq 60); do
    if "$@"; then return 0; fi
    sleep 1
  done
  echo "error: no success in a minute: $*" >&2
  return 1
}

# Reads the whole output first, since `grep -q` would close the pipe while fair-witness prints.
running() {
  local status
  status=$(cd "$phd" && "$fair_witness" record status)
  [ "${status%%$'\n'*}" = "A recording of $phd is running." ]
}

# The recorder holds its lock before its watch is in place, so a file written right after
# `record status` says it runs can come too early. Each try writes the file again.
records_a_write() {
  echo "1,2" >"$phd/autostart.csv"
  grep -q '"path":"autostart.csv"' "$events" 2>/dev/null
}

# What the docs say to check once the service manager has started `record`.
check_the_recording() {
  wait_for running
  wait_for records_a_write
  stopped=$(cd "$phd" && "$fair_witness" record stop)
  echo "$stopped"
  [ "$stopped" = "Stopped the recording of $phd." ]
  # set -e does not stop at a failed `! command`.
  if running; then
    echo "error: record status still says the recording runs after record stop" >&2
    return 1
  fi
}

if [ -n "${FAIR_WITNESS_BIN:-}" ]; then
  if [ ! -x "$FAIR_WITNESS_BIN" ]; then
    echo "error: FAIR_WITNESS_BIN does not point to an executable binary: $FAIR_WITNESS_BIN" >&2
    exit 1
  fi
  built="$FAIR_WITNESS_BIN"
else
  # Build the workspace binaries so Cargo shares the same feature graph as `cargo test`.
  cargo build --locked --workspace --bins
  built="${CARGO_TARGET_DIR:-target}/debug/fair-witness"
fi
mkdir -p "$(dirname "$fair_witness")" "$phd"
cp "$built" "$fair_witness"

case "$(uname -s)" in
  Linux)
    # A runner has no login session, so it has no systemd user manager until lingering starts
    # one.
    sudo loginctl enable-linger "$USER"
    export XDG_RUNTIME_DIR="/run/user/$(id -u)"
    wait_for test -S "$XDG_RUNTIME_DIR/bus"
    mkdir -p "$HOME/.config/systemd/user"
    block ini >"$HOME/.config/systemd/user/fair-witness-record.service"
    systemctl --user enable --now fair-witness-record
    check_the_recording
    journalctl --user -u fair-witness-record --no-pager | grep "Recording every file event"
    systemctl --user disable --now fair-witness-record
    [ "$(systemctl --user is-enabled fair-witness-record)" = disabled ]
    ;;
  Darwin)
    plist="$HOME/Library/LaunchAgents/org.fair-witness.record.plist"
    mkdir -p "$(dirname "$plist")"
    block xml | sed "s|/Users/ada|$HOME|g" >"$plist"
    launchctl load "$plist"
    check_the_recording
    launchctl unload "$plist"
    rm "$plist"
    if launchctl list org.fair-witness.record; then
      echo "error: launchd still has org.fair-witness.record after launchctl unload" >&2
      exit 1
    fi
    ;;
  *)
    echo "error: scripts/check-autostart.sh runs on Linux and macOS, and check-autostart.ps1 on Windows" >&2
    exit 1
    ;;
esac
echo "The login autostart steps of $docs work."
