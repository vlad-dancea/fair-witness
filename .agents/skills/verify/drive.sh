#!/usr/bin/env bash
set -euo pipefail

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
bin=$root/target/debug

usage() {
  cat >&2 <<'EOF'
usage: drive.sh build
       drive.sh new
       drive.sh doctor  RUN
       drive.sh fake    RUN REPLY...          (REPLY: models, check or a verdict as JSON)
       drive.sh tui     RUN NAME COMMAND...   (in RUN/project, with fair-witness on PATH)
       drive.sh keys    RUN NAME KEY...       (tmux send-keys; -l TEXT types literal text)
       drive.sh look    RUN NAME [LABEL]      (prints the screen and saves it in RUN/evidence)
       drive.sh cleanup RUN
EOF
  exit 2
}

tmux_run() {
  tmux -S "$run/tmux.sock" "$@"
}

[[ $# -ge 1 ]] || usage
command=$1
shift
if [[ $command != build && $command != new ]]; then
  [[ $# -ge 1 && -d ${1:-} ]] || usage
  run=$(cd "$1" && pwd)
  shift
fi

case $command in
  build)
    cd "$root"
    cargo build --locked -p fair-witness
    cargo build --locked -p fair-witness-scenarios --bins --example fake-model
    ;;
  new)
    run=$(mktemp -d /tmp/fw-verify.XXXXXX)
    mkdir "$run/project" "$run/evidence"
    echo "$run"
    ;;
  doctor)
    "$bin/fair-witness" --version
    echo "checkout: $(git -C "$root" rev-parse --short HEAD), $(git -C "$root" status --porcelain | wc -l) files changed"
    stale=$(find "$root/crates/fair-witness" "$root/crates/fair-witness-core" -name '*.rs' \
      -newer "$bin/fair-witness" | head -1)
    [[ -z $stale ]] || echo "STALE: $stale changed after the build. Run drive.sh build."
    [[ -x $bin/examples/fake-model ]] || echo "MISSING: the fake model. Run drive.sh build."
    if [[ -S $run/tmux.sock ]] && tmux_run has-session 2>/dev/null; then
      tmux_run list-sessions -F 'screen #{session_name}: #{?pane_dead,exited #{pane_dead_status},running}'
    fi
    while read -r pid; do
      if args=$(ps -o args= -p "$pid"); then echo "fake model $pid: $args"; fi
    done < <(cat "$run/pids" 2>/dev/null)
    curl -fsS -o /dev/null --max-time 10 https://damap.it.tuwien.ac.at/api/config \
      && echo "TU Wien DAMAP: reachable" || echo "TU Wien DAMAP: NOT reachable, so setup and the screen cannot download a DMP"
    ;;
  fake)
    [[ $# -ge 1 ]] || usage
    shopt -s nullglob
    started=("$run"/fake-*.url)
    n=${#started[@]}
    "$bin/examples/fake-model" "$@" >"$run/fake-$n.url" 2>"$run/evidence/fake-$n-requests.txt" &
    echo $! >>"$run/pids"
    for _ in $(seq 50); do
      [[ -s $run/fake-$n.url ]] && break
      sleep 0.1
    done
    head -1 "$run/fake-$n.url"
    ;;
  tui)
    [[ $# -ge 2 ]] || usage
    name=$1
    shift
    # A bus that does not exist, so that a notification lands in the diagnostics log instead of
    # on the desktop of whoever runs this.
    tmux_run new-session -d -s "$name" -x 100 -y 30 -c "$run/project" \
      env PATH="$bin:$PATH" DBUS_SESSION_BUS_ADDRESS="unix:path=$run/no-bus" "$@"
    tmux_run set-option -t "$name" remain-on-exit on
    ;;
  keys)
    [[ $# -ge 2 ]] || usage
    name=$1
    shift
    tmux_run send-keys -t "$name" "$@"
    ;;
  look)
    [[ $# -ge 1 ]] || usage
    n=$(ls "$run/evidence" | wc -l)
    file=$run/evidence/$(printf '%02d' "$n")-$1${2:+-$2}.txt
    tmux_run capture-pane -p -t "$1" | tee "$file"
    tmux_run display-message -p -t "$1" '#{?pane_dead,[exited #{pane_dead_status}],[running]}' | tee -a "$file"
    ;;
  cleanup)
    if [[ -f $run/project/.fair-witness/credentials.toml ]]; then
      (cd "$run/project" && "$bin/fair-witness" logout) || true
    fi
    if [[ -S $run/tmux.sock ]]; then
      tmux_run kill-server 2>/dev/null || true
    fi
    while read -r pid; do
      if [[ $(ps -o args= -p "$pid" 2>/dev/null) == "$bin/examples/fake-model"* ]]; then
        kill "$pid"
      fi
    done < <(cat "$run/pids" 2>/dev/null)
    echo "Stopped what this run started. The evidence stays in $run/evidence"
    ;;
  *) usage ;;
esac
