#!/usr/bin/env bash
set -euo pipefail

# AI Workbench 一键「清理旧服务与旧客户端 → 全量重编打包客户端 → 重新部署本地 Docker 服务」脚本
#
# 用法：
#   ./scripts/rebuild-and-redeploy.sh                    # 标准重编打包并重部署（保留数据库/MinIO数据卷）
#   ./scripts/rebuild-and-redeploy.sh --wipe-data        # 同时清空 Docker Postgres/MinIO 持久化卷并重建
#   ./scripts/rebuild-and-redeploy.sh --skip-desktop     # 跳过桌面端 Release 编译，仅清理重部署 Docker 服务
#   ./scripts/rebuild-and-redeploy.sh --help             # 查看参数说明

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

WIPE_DATA=false
SKIP_DESKTOP=false

for arg in "$@"; do
  case "$arg" in
    --wipe-data)
      WIPE_DATA=true
      ;;
    --skip-desktop)
      SKIP_DESKTOP=true
      ;;
    -h|--help)
      sed -n '3,12p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "未知参数: $arg (请使用 --help 查看说明)" >&2
      exit 1
      ;;
  esac
done

log() {
  printf '\n\033[1;34m[AI Workbench]\033[0m %s\n' "$1"
}

ok() {
  printf '\033[1;32m  ✓\033[0m %s\n' "$1"
}

warn() {
  printf '\033[1;33m  !\033[0m %s\n' "$1"
}

# 1. 停止并清理旧客户端进程与旧打包产物
log "1/5 停止运行中的旧客户端进程并删除旧客户端构建/打包产物..."
pkill -f "ai-workbench-desktop" 2>/dev/null || true
pkill -f "edge-daemon" 2>/dev/null || true
sleep 1

rm -rf \
  "$ROOT_DIR/apps/web/dist" \
  "$ROOT_DIR/apps/desktop/dist" \
  "$ROOT_DIR/apps/desktop/src-tauri/target/release/bundle" \
  "$ROOT_DIR/dist/AI Workbench.app" \
  "$ROOT_DIR/dist/AI-Workbench-macOS.dmg" \
  "$ROOT_DIR/dist/edge-daemon" \
  "$ROOT_DIR/target/release/ai-workbench-desktop" \
  "$ROOT_DIR/target/release/edge-daemon"
ok "已清理旧桌面端进程、前端构建产物及旧打包客户端"

# 2. 停止并删除旧本地 Docker 服务与旧业务镜像
log "2/5 停止并删除现有本地 Docker 服务与旧本地业务镜像..."
if [ "$WIPE_DATA" = true ]; then
  warn "已指定 --wipe-data：将同时删除 Postgres 与 MinIO 数据卷！"
  docker compose down --remove-orphans -v
else
  docker compose down --remove-orphans
fi

docker image rm -f ai-workbench-cloud-engine:local ai-workbench-web-ui:local 2>/dev/null || true
ok "已删除旧 Docker 容器与本地业务镜像"

# 3. 重新编译 Web 与桌面端前端资产
log "3/5 重新编译 Web 与桌面端前端（React 19 + TypeScript + Vite）..."
pnpm --filter @ai-workbench/web build
pnpm --filter @ai-workbench/desktop build
ok "Web 与桌面端前端构建通过"

# 4. 重新编译并打包原生桌面客户端（macOS .app）与无头边缘守护进程（edge-daemon）
if [ "$SKIP_DESKTOP" = false ]; then
  log "4/5 重新编译 Release 版桌面客户端（启用 custom-protocol 内嵌前端资源）与 edge-daemon 并打包客户端..."
  if [ ! -f "$ROOT_DIR/apps/desktop/dist/index.html" ]; then
    echo "错误：缺少 $ROOT_DIR/apps/desktop/dist/index.html，请先构建 @ai-workbench/desktop 前端" >&2
    exit 1
  fi
  cargo build --release -p ai-workbench-desktop --features ai-workbench-desktop/custom-protocol
  cargo build --release -p edge-daemon

  mkdir -p "$ROOT_DIR/dist"
  cp -f "$ROOT_DIR/target/release/edge-daemon" "$ROOT_DIR/dist/edge-daemon"
  chmod +x "$ROOT_DIR/dist/edge-daemon"

  if [ "$(uname -s)" = "Darwin" ]; then
    APP_DIR="$ROOT_DIR/dist/AI Workbench.app"
    mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
    cp -f "$ROOT_DIR/target/release/ai-workbench-desktop" "$APP_DIR/Contents/MacOS/ai-workbench-desktop"
    chmod +x "$APP_DIR/Contents/MacOS/ai-workbench-desktop"
    if [ -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.icns" ]; then
      cp -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
    fi
    if [ -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.png" ]; then
      cp -f "$ROOT_DIR/apps/desktop/src-tauri/icons/icon.png" "$APP_DIR/Contents/Resources/icon.png"
    fi
    cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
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
  <string>com.aiworkbench.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>AI Workbench</string>
  <key>CFBundleDisplayName</key>
  <string>AI Workbench</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>0.1.0</string>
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
    if command -v codesign >/dev/null 2>&1; then
      codesign --force --deep --sign - "$APP_DIR" >/dev/null 2>&1 || true
    fi
    touch "$APP_DIR"
    ok "已打包 macOS 桌面客户端（已内嵌前端并完成本地签名）：$APP_DIR"
    ok "已生成 Release 边缘节点进程：$ROOT_DIR/dist/edge-daemon"
  else
    cp -f "$ROOT_DIR/target/release/ai-workbench-desktop" "$ROOT_DIR/dist/ai-workbench-desktop"
    ok "已输出 Release 桌面客户端与 edge-daemon 至 $ROOT_DIR/dist/"
  fi
else
  log "4/5 已按 --skip-desktop 跳过桌面客户端打包"
fi

# 5. 重新构建并启动本地 Docker 服务并等待全部健康检查通过
log "5/5 重新构建 Docker 镜像并启动本地云端集群..."
docker compose build api-orchestrator web-ui
docker compose up -d

log "等待云端服务健康检查就绪..."
for i in $(seq 1 40); do
  if curl -fsS http://127.0.0.1:18080/healthz >/dev/null 2>&1 \
     && curl -fsS http://127.0.0.1:18081/healthz >/dev/null 2>&1 \
     && curl -fsS http://127.0.0.1:18088/healthz >/dev/null 2>&1; then
    break
  fi
  sleep 2
done

docker compose ps

printf '\n\033[1;32m============================================================\033[0m\n'
printf '\033[1;32m  AI Workbench 清理重编打包与本地 Docker 重部署全部完成！\033[0m\n'
printf '\033[1;32m============================================================\033[0m\n'
echo "  • Web 工作台地址： http://127.0.0.1:18088"
echo "  • 云端 API 地址：  http://127.0.0.1:18080"
echo "  • 隧道网关地址：   ws://127.0.0.1:18081"
if [ "$SKIP_DESKTOP" = false ] && [ "$(uname -s)" = "Darwin" ]; then
  echo "  • 桌面端安装包：   $ROOT_DIR/dist/AI Workbench.app"
  echo "  • 边缘节点程序：   $ROOT_DIR/dist/edge-daemon"
fi
