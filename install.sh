#!/usr/bin/env bash
# Installs Screen Recorder for the current user (no sudo needed).
set -e
cd "$(dirname "$0")"
BIN="$HOME/.local/bin/cosmic-screen-recorder"
APPS="$HOME/.local/share/applications"
ICONS="$HOME/.local/share/icons/hicolor/scalable/apps"
mkdir -p "$(dirname "$BIN")" "$APPS" "$ICONS"
install -m 755 target/release/cosmic-screen-recorder "$BIN"
sed "s|^Exec=[^ ]*|Exec=$BIN|" res/io.github.urdadx.CosmicScreenRecorder.desktop \
  > "$APPS/io.github.urdadx.CosmicScreenRecorder.desktop"
install -m 644 res/io.github.urdadx.CosmicScreenRecorder.svg "$ICONS/"
gtk-update-icon-cache -q -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
update-desktop-database -q "$APPS" 2>/dev/null || true
echo "Installed. Open \"Screen Recorder\" from the launcher."
