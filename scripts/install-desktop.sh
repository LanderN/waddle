#!/usr/bin/env bash
# Installs the desktop entry and icon for the current user.
# Usage: scripts/install-desktop.sh [path-to-paddock-binary]
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
bin=$(realpath -m "${1:-$root/target/debug/paddock}")
data=${XDG_DATA_HOME:-$HOME/.local/share}

mkdir -p "$data/icons/hicolor/scalable/apps" "$data/applications"
install -m 644 "$root/assets/paddock.svg" "$data/icons/hicolor/scalable/apps/paddock.svg"

# Plasma starts apps with the session's systemd PATH, which lacks the user's bin dirs (~/.local/bin),
# so Paddock would not find hc, claude, glab or gh. Start it with the PATH of the shell running this script.
# Quote an Exec argument per the desktop-entry spec: backslash-escape \ " ` $ inside double quotes,
# double every backslash again for the key's string escaping, and write % as %%.
quote_arg() {
	local a=$1
	a=${a//\\/\\\\}
	a=${a//\"/\\\"}
	a=${a//\`/\\\`}
	a=${a//\$/\\\$}
	a=${a//\\/\\\\}
	a=${a//%/%%}
	printf '"%s"' "$a"
}
exec_line="env $(quote_arg "PATH=$PATH") $(quote_arg "$bin")"
# Escape what sed treats specially in the replacement.
exec_line=${exec_line//\\/\\\\}
exec_line=${exec_line//&/\\&}
exec_line=${exec_line//|/\\|}
# A running Plasma caches an icon-name miss from before the icon existed, so Icon= gets the absolute path.
# Icon is a plain string value: only backslashes need doubling.
icon_line=${data}/icons/hicolor/scalable/apps/paddock.svg
icon_line=${icon_line//\\/\\\\}
icon_line=${icon_line//\\/\\\\}
icon_line=${icon_line//&/\\&}
icon_line=${icon_line//|/\\|}
sed -e "s|@EXEC@|$exec_line|" -e "s|@ICON@|$icon_line|" "$root/assets/paddock.desktop" >"$data/applications/paddock.desktop"

update-desktop-database "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -f -t "$data/icons/hicolor" 2>/dev/null || true
kbuildsycoca6 2>/dev/null || true
