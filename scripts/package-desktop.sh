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
TAURI_CONF="$ROOT_DIR/apps/desktop/src-tauri/tauri.conf.json"

if ! strings "$BIN_SRC" | grep -c "/assets/index-" | grep -qv '^0$'; then
  echo "ERROR: Frontend assets were NOT embedded into $BIN_SRC! Check custom-protocol feature." >&2
  exit 1
fi

APP_VERSION="$(node -e 'const c = require(process.argv[1]); console.log(c.version || "0.1.0");' "$TAURI_CONF" 2>/dev/null || echo "0.1.0")"
APP_IDENTIFIER="$(node -e 'const c = require(process.argv[1]); console.log(c.identifier || "com.aiworkbench.desktop");' "$TAURI_CONF" 2>/dev/null || echo "com.aiworkbench.desktop")"
APP_PRODUCT_NAME="$(node -e 'const c = require(process.argv[1]); console.log(c.productName || "AI Workbench");' "$TAURI_CONF" 2>/dev/null || echo "AI Workbench")"

echo "[3/4] Assembling $APP_BUNDLE (Info.plist, icons, playwright-core) and ad-hoc signing..."
rm -rf "$APP_BUNDLE"
mkdir -p "$APP_BUNDLE/Contents/MacOS" "$APP_BUNDLE/Contents/Resources"
cp -f "$BIN_SRC" "$BIN_DST"
chmod +x "$BIN_DST"

if [ -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.icns" ]; then
  cp -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.icns" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
fi
if [ -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.png" ]; then
  cp -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.png" "$APP_BUNDLE/Contents/Resources/icon.png"
fi

printf 'APPL????' > "$APP_BUNDLE/Contents/PkgInfo"

cat > "$APP_BUNDLE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleExecutable</key>
  <string>ai-workbench-desktop</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>${APP_IDENTIFIER}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>${APP_PRODUCT_NAME}</string>
  <key>CFBundleDisplayName</key>
  <string>${APP_PRODUCT_NAME}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsArbitraryLoads</key>
    <true/>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

plutil -lint "$APP_BUNDLE/Contents/Info.plist" >/dev/null

if [ -d "$ROOT_DIR/mcp-servers/playwright-web-mcp/node_modules/playwright-core" ]; then
  PW_DST="$APP_BUNDLE/Contents/Resources/mcp-servers/playwright-web-mcp/node_modules/playwright-core"
  mkdir -p "$PW_DST"
  rsync -aL --delete --exclude '.bin' "$ROOT_DIR/mcp-servers/playwright-web-mcp/node_modules/playwright-core/" "$PW_DST/"
fi

xattr -cr "$APP_BUNDLE" 2>/dev/null || true
codesign --force --deep --sign - "$APP_BUNDLE"
codesign --verify --deep --strict "$APP_BUNDLE"
touch "$APP_BUNDLE"

LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister"
if [ -x "$LSREGISTER" ]; then
  "$LSREGISTER" -f "$APP_BUNDLE" >/dev/null 2>&1 || true
fi

echo "[4/4] Package ready: $APP_BUNDLE (custom-protocol assets & bundle signature verified)"
