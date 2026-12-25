#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APPDIR="$ROOT_DIR/target/AppDir"
ARCH="$(uname -m)"
OUT_APPIMAGE="$ROOT_DIR/target/Gmail_Notifier-${ARCH}.AppImage"

if [[ "${SKIP_CARGO_BUILD:-0}" != "1" ]]; then
  echo "Building release binary..."
  RUSTFLAGS="--remap-path-prefix=${HOME}=/build --remap-path-prefix=${ROOT_DIR}=/src ${RUSTFLAGS:-}" \
    cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"
fi

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin"
mkdir -p "$APPDIR/usr/share/applications"
mkdir -p "$APPDIR/usr/share/icons/hicolor/256x256/apps"
mkdir -p "$APPDIR/usr/share/icons/hicolor/scalable/apps"

install -m 755 "$ROOT_DIR/target/release/gmail-notifier" "$APPDIR/usr/bin/gmail-notifier"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.desktop" "$APPDIR/gmail-notifier.desktop"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.desktop" "$APPDIR/usr/share/applications/gmail-notifier.desktop"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.png" "$APPDIR/gmail-notifier.png"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.png" "$APPDIR/.DirIcon"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/gmail-notifier.png"
install -m 644 "$ROOT_DIR/assets/gmail-notifier.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/gmail-notifier.svg"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/gmail-notifier" "$@"
EOF
chmod +x "$APPDIR/AppRun"

if ! command -v appimagetool >/dev/null 2>&1; then
  echo "AppDir is ready at: $APPDIR"
  echo "To build the .AppImage, install 'appimagetool' (from https://github.com/AppImage/appimagetool/releases) and run:"
  echo "  ARCH=$ARCH appimagetool \"$APPDIR\" \"$OUT_APPIMAGE\""
  exit 0
fi

ARCH="$ARCH" appimagetool "$APPDIR" "$OUT_APPIMAGE"
echo "AppImage created successfully: $OUT_APPIMAGE"
