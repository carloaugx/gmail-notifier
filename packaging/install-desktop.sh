#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_SRC="$ROOT_DIR/target/release/gmail-notifier"

if [[ ! -x "$BIN_SRC" ]]; then
  echo "Building release binary..."
  cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"
fi

mkdir -p "$HOME/.local/bin"
mkdir -p "$HOME/.local/share/applications"
mkdir -p "$HOME/.local/share/icons/hicolor/256x256/apps"
mkdir -p "$HOME/.local/share/icons/hicolor/scalable/apps"

install -m 755 "$BIN_SRC" "$HOME/.local/bin/gmail-notifier"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.png" \
  "$HOME/.local/share/icons/hicolor/256x256/apps/gmail-notifier.png"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.svg" \
  "$HOME/.local/share/icons/hicolor/scalable/apps/gmail-notifier.svg"

sed "s|^Exec=gmail-notifier|Exec=$HOME/.local/bin/gmail-notifier|g" \
  "$ROOT_DIR/assets/gmail-notifier.desktop" \
  > "$HOME/.local/share/applications/gmail-notifier.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" || true
fi

echo "Installation complete!"
echo "You can now find 'Gmail Notifier' in your application launcher and pin it to your Dock."
echo "To autostart on login, enable it in Settings or copy the .desktop file to ~/.config/autostart/."
