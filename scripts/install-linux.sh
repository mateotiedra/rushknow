#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
BIN_DIR="$HOME/.local/bin"

cargo install --path "$REPO_ROOT/crates/rushknow-linux" --force

mkdir -p "$BIN_DIR" "$APP_DIR"
ln -sf "$HOME/.cargo/bin/rushknow" "$BIN_DIR/rushknow"

cat > "$APP_DIR/rushknow.desktop" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=Rushknow
GenericName=Compagnon de révision orale
Comment=Surveille ta parole continue pendant tes révisions et te relance en cas de silence
Exec=$BIN_DIR/rushknow
Icon=audio-input-microphone
Terminal=false
Categories=Education;Utility;Audio;
Keywords=revision;slides;voice;micro;focus;study;rushknow;
StartupNotify=false
StartupWMClass=org.rushknow.Rushknow
EOF

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" 2>/dev/null || true
fi

echo "Rushknow installé : $BIN_DIR/rushknow et $APP_DIR/rushknow.desktop"
