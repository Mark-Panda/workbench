#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

echo "[1/4] Building desktop frontend (tsc + vite)..."
pnpm --filter @ai-workbench/desktop build

echo "[2/4] Building Tauri release binary WITH --features custom-protocol..."
cargo build --release -p ai-workbench-desktop --features custom-protocol

BIN_SRC="$ROOT_DIR/target/release/ai-workbench-desktop"
APP_BUNDLE="$ROOT_DIR/dist/AI Workbench.app"
BIN_DST="$APP_BUNDLE/Contents/MacOS/ai-workbench-desktop"

if ! strings "$BIN_SRC" | grep -c "/assets/index-" | grep -qv '^0$'; then
  echo "ERROR: Frontend assets were NOT embedded into $BIN_SRC! Check custom-protocol feature." >&2
  exit 1
fi

echo "[3/4] Updating $APP_BUNDLE, bundling playwright-core runtime, and ad-hoc signing..."
mkdir -p "$APP_BUNDLE/Contents/MacOS"
cp "$BIN_SRC" "$BIN_DST"
if [ -d "$ROOT_DIR/mcp-servers/playwright-web-mcp/node_modules/playwright-core" ]; then
  PW_DST="$APP_BUNDLE/Contents/Resources/mcp-servers/playwright-web-mcp/node_modules/playwright-core"
  rm -rf "$APP_BUNDLE/Contents/Resources/mcp-servers/playwright-web-mcp/node_modules"
  mkdir -p "$PW_DST"
  rsync -aL --delete --exclude '.bin' "$ROOT_DIR/mcp-servers/playwright-web-mcp/node_modules/playwright-core/" "$PW_DST/"
fi
codesign --force --deep --sign - "$APP_BUNDLE"
codesign --verify --deep --strict "$APP_BUNDLE"

echo "[4/4] Package ready: $APP_BUNDLE (custom-protocol assets verified)"
