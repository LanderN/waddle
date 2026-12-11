#!/usr/bin/env bash
# Installs the desktop entry and icon for the current user.
# Usage: scripts/install-desktop.sh [path-to-paddock-binary]
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
bin=$(realpath -m "${1:-$root/target/debug/paddock}")
data=${XDG_DATA_HOME:-$HOME/.local/share}

mkdir -p "$data/icons/hicolor/scalable/apps" "$data/applications"
install -m 644 "$root/assets/paddock.svg" "$data/icons/hicolor/scalable/apps/paddock.svg"

# Quote the path for the Exec key; escape what sed treats specially in the replacement.
exec_line=\"$bin\"
exec_line=${exec_line//\\/\\\\}
exec_line=${exec_line//&/\\&}
exec_line=${exec_line//|/\\|}
sed "s|@EXEC@|$exec_line|" "$root/assets/paddock.desktop" >"$data/applications/paddock.desktop"

update-desktop-database "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -f -t "$data/icons/hicolor" 2>/dev/null || true
kbuildsycoca6 2>/dev/null || true
