#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_ID="io.github.gmail_notifier.App"
ARCH="$(uname -m)"
RUNTIME="${FLATPAK_RUNTIME:-org.freedesktop.Platform}"
RUNTIME_VERSION="${FLATPAK_RUNTIME_VERSION:-25.08}"
BUILD_DIR="$ROOT_DIR/target/flatpak-build"
REPO_DIR="$ROOT_DIR/target/flatpak-repo"
OUT_BUNDLE="$ROOT_DIR/target/Gmail_Notifier-${ARCH}.flatpak"

if ! command -v flatpak >/dev/null 2>&1; then
  echo "Error: 'flatpak' is not installed." >&2
  exit 1
fi

if [[ "${SKIP_CARGO_BUILD:-0}" != "1" ]]; then
  echo "Building release binary..."
  RUSTFLAGS="--remap-path-prefix=${HOME}=/build --remap-path-prefix=${ROOT_DIR}=/src ${RUSTFLAGS:-}" \
    cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"
fi

rm -rf "$BUILD_DIR" "$REPO_DIR" "$OUT_BUNDLE"

echo "Initializing Flatpak build directory ($RUNTIME//$RUNTIME_VERSION)..."
flatpak build-init \
  --arch="$ARCH" \
  "$BUILD_DIR" \
  "$APP_ID" \
  "$RUNTIME" \
  "$RUNTIME" \
  "$RUNTIME_VERSION"

install -Dm755 "$ROOT_DIR/target/release/gmail-notifier" \
  "$BUILD_DIR/files/bin/gmail-notifier"
install -Dm644 "$ROOT_DIR/assets/gmail-notifier.svg" \
  "$BUILD_DIR/files/share/icons/hicolor/scalable/apps/${APP_ID}.svg"
install -Dm644 "$ROOT_DIR/assets/gmail-notifier.png" \
  "$BUILD_DIR/files/share/icons/hicolor/256x256/apps/${APP_ID}.png"
install -Dm644 "$ROOT_DIR/assets/${APP_ID}.metainfo.xml" \
  "$BUILD_DIR/files/share/metainfo/${APP_ID}.metainfo.xml"

mkdir -p "$BUILD_DIR/files/share/applications"
sed \
  -e "s|^Icon=gmail-notifier|Icon=${APP_ID}|g" \
  -e "s|^StartupWMClass=gmail-notifier|StartupWMClass=${APP_ID}|g" \
  "$ROOT_DIR/assets/gmail-notifier.desktop" \
  > "$BUILD_DIR/files/share/applications/${APP_ID}.desktop"

echo "Finishing Flatpak metadata & permissions..."
flatpak build-finish "$BUILD_DIR" \
  --command=gmail-notifier \
  --share=ipc \
  --share=network \
  --socket=wayland \
  --socket=fallback-x11 \
  --device=dri \
  --talk-name=org.kde.StatusNotifierWatcher \
  --talk-name=org.freedesktop.Notifications \
  --talk-name=com.canonical.Unity \
  --talk-name=org.freedesktop.portal.Desktop \
  --talk-name=org.freedesktop.secrets \
  --own-name="${APP_ID}"

echo "Exporting OSTree repository and building single-file bundle..."
flatpak build-export --arch="$ARCH" "$REPO_DIR" "$BUILD_DIR"
flatpak build-bundle --arch="$ARCH" "$REPO_DIR" "$OUT_BUNDLE" "$APP_ID"

echo "Flatpak bundle created successfully: $OUT_BUNDLE"
echo "Install with:"
echo "  flatpak install --user \"$OUT_BUNDLE\""
