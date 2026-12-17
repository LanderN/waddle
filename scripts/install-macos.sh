#!/usr/bin/env bash
# Builds ~/Applications/Waddle.app around a copy of the waddle binary.
# Usage: scripts/install-macos.sh [path-to-waddle-binary]
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
bin=${1:-$root/target/debug/waddle}
app=$HOME/Applications/Waddle.app
command -v rsvg-convert >/dev/null || { echo "needs rsvg-convert (brew install librsvg)" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/Waddle.app/Contents/MacOS" "$tmp/Waddle.app/Contents/Resources" "$tmp/waddle.iconset"

# The binary runs from inside the bundle so macOS shows it under the app's name and icon.
install -m 755 "$bin" "$tmp/Waddle.app/Contents/MacOS/waddle"

# Finder starts apps with a bare PATH, so Waddle would not find hc, claude, glab or gh. Start it
# with the PATH of the shell running this script.
cat >"$tmp/Waddle.app/Contents/MacOS/launch" <<EOF
#!/bin/sh
export PATH=$(printf '%q' "$PATH")
exec "\$(dirname "\$0")/waddle" "\$@"
EOF
chmod 755 "$tmp/Waddle.app/Contents/MacOS/launch"

for size in 16 32 128 256 512; do
	rsvg-convert -w $size -h $size "$root/assets/waddle.svg" -o "$tmp/waddle.iconset/icon_${size}x${size}.png"
	rsvg-convert -w $((size * 2)) -h $((size * 2)) "$root/assets/waddle.svg" -o "$tmp/waddle.iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$tmp/waddle.iconset" -o "$tmp/Waddle.app/Contents/Resources/waddle.icns"

cat >"$tmp/Waddle.app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleName</key><string>Waddle</string>
	<key>CFBundleIdentifier</key><string>dev.waddle.Waddle</string>
	<key>CFBundleExecutable</key><string>launch</string>
	<key>CFBundleIconFile</key><string>waddle</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleVersion</key><string>1</string>
	<key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

mkdir -p "$HOME/Applications"
rm -rf "$app"
mv "$tmp/Waddle.app" "$app"
# Make Launchpad and the Dock pick up a changed icon.
touch "$app"
echo "installed $app"
