#!/usr/bin/env bash
# Live reload: rebuilds Paddock when its source changes and, when the build succeeds, replaces the
# running window with the new build. Bridges (`paddock bridge …`) and other subcommands keep running.
# Usage: scripts/dev.sh
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
bin=$root/target/debug/paddock

# Windows of this checkout's build: the binary, or its replaced file, run with no arguments.
windows() {
  local dir exe
  for dir in /proc/[0-9]*; do
    exe=$(readlink "$dir/exe" 2>/dev/null) || continue
    [[ $exe == "$bin" || $exe == "$bin (deleted)" ]] || continue
    [[ $(tr '\0' '\n' < "$dir/cmdline" 2>/dev/null | wc -l) == 1 ]] && echo "${dir#/proc/}"
  done
  return 0
}

reload() {
  local before after pids pid
  before=$(stat -c %Y "$bin" 2>/dev/null || echo 0)
  if ! (cd "$root" && heavy-build cargo build -j 8); then
    echo "dev: build failed; the running window stays" >&2
    return 0
  fi
  after=$(stat -c %Y "$bin")
  pids=$(windows)
  [[ -n $pids && $before == "$after" ]] && return 0
  # SIGTERM: Paddock saves layout and window place as they change, so nothing is lost on exit.
  for pid in $pids; do kill -TERM "$pid" 2>/dev/null || true; done
  for pid in $pids; do
    for _ in {1..50}; do kill -0 "$pid" 2>/dev/null || continue 2; sleep 0.1; done
    echo "dev: window $pid still runs 5 s after SIGTERM; killing it" >&2
    kill -KILL "$pid" 2>/dev/null || true
  done
  # Its own session, so stopping the watcher (ctrl+c) leaves the window open.
  # hc passes on its own environment, which may carry another run's XDG_STATE_HOME: the window must read the real state dir.
  (cd "$root" && env -u XDG_STATE_HOME setsid -f "$bin")
  echo "dev: window restarted" >&2
}

if [[ ${1:-} == --reload ]]; then reload; exit; fi

watchexec=(watchexec)
command -v watchexec >/dev/null || watchexec=(nix run nixpkgs#watchexec --)
cd "$root"
exec "${watchexec[@]}" --shell=none -o queue -d 1s \
  -w crates -w Cargo.toml -w Cargo.lock -w themes -w templates -- "$root/scripts/dev.sh" --reload
