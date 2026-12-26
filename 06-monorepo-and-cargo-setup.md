# 06. Monorepo 目录结构与 Cargo 依赖配置（同构 UI + 云边协同版 v3）

采用 **Cargo Workspace + pnpm Workspace** 混合 Monorepo：
- 前端通过 `packages/workbench-ui` 实现远端 Web 与 Tauri 完整桌面端 100% UI 代码复用；
- Rust 侧通过 `crates/shared-protocol` 与 `crates/mcp-dev` 实现云端与本地 Edge 协议与工具代码复用。

---

## 一、目录结构

```text
ai-workbench/
├── Cargo.toml                         # Rust Workspace 根配置
├── pnpm-workspace.yaml                # packages/*, apps/web, apps/desktop, mcp-servers/*
├── docker-compose.yml                 # 本地联调一键拉起 PG(pgvector) + Redis + MinIO
├── .env.example
│
├── packages/
│   └── workbench-ui/                  # 【核心】完整工作台 React 19 UI（Web 与 Desktop 100% 共享）
│       └── src/
│           ├── platform/              # PlatformAdapter 接口（Web 默认实现 vs Tauri 原生注入）
│           ├── features/
│           │   ├── auth-tenant/       # 多租户切换、Edge Token 管理、配额看板
│           │   ├── edge-panel/        # 【仅 Desktop 激活】本机设备开关、目录授权、环境自检
│           │   ├── test-platform/     # 跨端设备池、用例库、Canvas 投屏、多维报告
│           │   ├── ops-assistant/     # 线上排障对话、高危审批卡片、xterm 日志
│           │   ├── dev-assistant/     # 工作区(本地/云端沙箱)管理、Monaco Diff 审阅
│           │   ├── prd-studio/        # PRD 解析、Mermaid 架构图、用例一键入库
│           │   └── memory-center/     # 长期记忆检索、人工纠错与作用域管理
│           └── lib/api/               # 带 JWT 的 REST / SSE / WSS 客户端封装
│
├── apps/
│   ├── web/                           # 远端 Web 壳（极薄封装：路由 + WebPlatformAdapter）
│   │
│   ├── desktop/                       # 完整 Tauri v2 桌面客户端
│   │   ├── src/                       # 极薄封装：引入 workbench-ui + 注入 TauriPlatformAdapter
│   │   └── src-tauri/                 # 本地 Rust 后端：托盘、原生目录选择、出站 WSS 隧道、
│   │                                  # USB/VM/Playwright 发现、本地 MCP 托管、S3 直传、视频流去重
│   │
│   └── cloud-engine/                  # 云端控制面核心服务 (Axum + ADK-Rust + Redis)
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs                # 启动 Axum + Redis 消费协程 + 记忆提炼 Worker
│           ├── middleware/            # JWT 鉴权、TenantContext 注入、PG RLS 事务封装
│           ├── tunnel/                # TunnelHub：Edge WSS 长连接与反向 MCP 代理
│           ├── sandbox/               # 云端代码沙箱管理（拉取 GitLab 仓库、挂载 mcp-dev）
│           ├── api/                   # REST / SSE / WebSocket 路由
│           ├── agent/                 # ADK-Rust 编排（adk-graph / Skill / DeclarativePolicy）
│           ├── memory/                # 单次上下文压缩中间件 (L1-L4) + 短期/长期记忆服务
│           ├── realtime/              # 类 Skydive 实时流环形缓冲与异步切帧
│           ├── scheduler/             # 多租户 Redis Streams 消费、设备锁与 Watchdog 续期
│           ├── storage/               # sqlx RLS Repository + S3 Presigned URL 签发
│           └── report/                # 多维测试报告渲染器（minijinja）
│
├── crates/
│   ├── shared-protocol/               # 跨云边共享：TunnelMessage、EvidenceEnvelope、WS 事件体
│   ├── mcp-mobile/                    # Android (ADB/u2/scrcpy) & iOS (WDA/devicectl) MCP
│   └── mcp-dev/                       # 开发助手 MCP（ripgrep/tree-sitter/git2，本地与云端沙箱共用）
├── mcp-servers/
│   └── playwright-web-mcp/            # 运行于本地 Edge 端的 PC Web 自动化与 CDP 抓包 MCP
├── skills/                            # 内置标准化 SKILL.md 技能库
└── migrations/                        # sqlx PostgreSQL (pgvector + RLS) 迁移脚本
```

---

## 二、Workspace 根 `Cargo.toml`

```toml
[workspace]
resolver = "2"
members = [
    "apps/cloud-engine",
    "apps/desktop/src-tauri",
    "crates/shared-protocol",
    "crates/mcp-mobile",
    "crates/mcp-dev",
]

[workspace.package]
edition = "2024"
version = "0.3.0"
license = "MIT"

[workspace.dependencies]
tokio = { version = "1.44", features = ["full"] }
tokio-util = { version = "0.7", features = ["rt"] }
futures-util = "0.3"
async-trait = "0.1"
bytes = "1.10"

# Web 与隧道
axum = { version = "0.8", features = ["ws", "macros", "multipart"] }
tower = "0.5"
tower-http = { version = "0.6", features = ["cors", "trace", "limit"] }
tokio-tungstenite = { version = "0.26", features = ["rustls-tls-webpki-roots"] }
reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls", "stream"] }

# AI 与 MCP
adk-rust = { version = "3.1.0", features = ["enterprise", "openai", "anthropic"] }
rmcp = { version = "0.1", features = ["client", "server", "transport-child-process", "transport-sse"] }

# 多租户数据持久化与向量库
sqlx = { version = "0.8", features = [
    "runtime-tokio", "tls-rustls", "postgres", "chrono", "json", "migrate",
] }
pgvector = { version = "0.4", features = ["sqlx"] }
redis = { version = "0.29", features = ["tokio-comp", "streams", "aio"] }
deadpool-redis = { version = "0.20", features = ["rt_tokio_1"] }

# 对象存储 (MinIO / S3 Presigned URL)
aws-sdk-s3 = "1.78"
aws-config = "1.6"

# 鉴权与加密
jsonwebtoken = "9.3"
sha2 = "0.10"

# 通用工具
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
chrono = { version = "0.4", features = ["serde"] }
ulid = { version = "1.2", features = ["serde"] }
thiserror = "2.0"
anyhow = "1.0"
dotenvy = "0.15"
tracing = "0.1"
tracing-subscriber = { version = "0.3", features = ["env-filter", "json"] }

shared-protocol = { path = "crates/shared-protocol" }
```
