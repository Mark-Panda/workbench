# 01. 技术栈与业务模块选型清单（云边同构多租户版 v3）

整体采用 **“同构 UI（远端 Web + 完整 Tauri v2 桌面端）+ 云端 Axum/ADK-Rust 控制面集群 + 本地全能 Edge 运行时 + 多租户混合存储”** 架构。

---

## 一、同构前端与桌面端层 (Isomorphic Client UI)

| 模块 | 推荐选型 | 选型说明 |
| :--- | :--- | :--- |
| **共享业务 UI 包** | **React 19 + TypeScript + Vite (`packages/workbench-ui`)** | 承载全部五大业务模块，被远端 Web 和 Tauri 桌面端 100% 复用，通过适配器注入平台能力（Web 鉴权 vs Tauri Native Bridge） |
| **远端 Web 壳** | **`apps/web`** | 薄封装引入 `workbench-ui`，部署至 Nginx/CDN，支持团队跨设备随时访问 |
| **完整桌面客户端** | **Tauri v2 (`apps/desktop`)** | 复用 `workbench-ui` 提供完整工作台体验，额外激活「本机边缘面板」、系统托盘、本地目录选择器，并在后台静默运行 Edge Agent 引擎 |
| **UI 与样式** | **Tailwind CSS + shadcn/ui** | 轻量无运行时负担，适合高信息密度研发测试工作台 |
| **专项交互组件** | **Monaco Editor** (代码/Diff 审阅)<br>**xterm.js** (实时日志/终端流)<br>**React Flow / Mermaid** (PRD 架构图 & Agent 链路)<br>**Canvas / WebRTC** (低延迟真机/Web 实时投屏) | 分别对应开发助手、排障日志、PRD 拆解和测试平台的核心交互界面 |

---

## 二、云端核心引擎与 AI 编排层 (Cloud Control Plane)

| 模块 | 推荐选型 | 选型说明 |
| :--- | :--- | :--- |
| **HTTP / 隧道 / 实时通信** | **Axum + Tokio + Tower** | 提供多租户 REST API、SSE（AI 流式输出）、WebSocket（前端投屏推送 & Edge Agent 反向长连接隧道） |
| **AI Agent 框架** | **zavora-ai/adk-rust** | 启用 `enterprise` 特性：<br>• `McpToolset`：接入云端远端 MCP 与虚拟化的反向隧道 MCP<br>• `adk-skill`：按租户加载与执行 `SKILL.md` 规范<br>• `adk-graph`：编排多阶段任务（PRD 拆解流水线、测试执行流）<br>• `DeclarativePolicy` & Checkpoint：高危操作人工审批、长任务断点续跑与审计日志 |
| **MCP 协议栈** | **rmcp** (ADK-Rust 内置集成) | 云端支持 `Streamable HTTP`（线上排障/文档平台）及自定义的 **Reverse WSS Tunnel Transport**（对接本地桌面端托管的 `stdio` MCP） |
| **模型与向量接入** | **多模态 LLM + Realtime 模型 + Embedding 模型** | 通过 ADK-Rust 统一模型网关接入；视觉多模态用于截图断言，Realtime 流式模型用于类 Skydive 模式，Embedding 用于长期记忆检索 |

---

## 三、多租户数据持久化与状态层 (Storage & State)

| 模块 | 推荐选型 | 选型说明 |
| :--- | :--- | :--- |
| **关系型与向量数据库** | **PostgreSQL 16+ (`sqlx` + `pgvector`)** | 强制启用 **RLS (Row Level Security)** 实现租户行级强隔离；统一存储租户、边缘节点、设备、用例、报告、Checkpoint 与长期记忆向量（HNSW 索引） |
| **缓存、短期记忆与调度** | **Redis Cluster (`redis-rs` + `deadpool-redis`)** | 所有 Key 强制加 `t:{tenant_id}:` 前缀，承担：<br>1. Edge 节点路由表与设备在线心跳/独占锁<br>2. 短期工作记忆滑动窗口缓存<br>3. Redis Streams 异步测试任务队列<br>4. Pub/Sub 跨网关 Pod 事件广播<br>5. 租户 Token 配额计数、MCP 频控与审批防重 |
| **证据与大载荷存储** | **MinIO / S3 / 阿里云 OSS** | 按 `tenants/{tenant_id}/artifacts/...` 隔离；签发短期 Presigned PUT/GET URL，支持边缘节点直传截图/录屏/日志与单次上下文大载荷外置 |

---

## 四、四大业务模块专项选型

### 1. 测试平台（真机 / 本地 PC Web / 虚拟机 + 双模式 + 多维报告）
* **Android 真机（本地 Edge 侧）**：`ADB` + `scrcpy`（投屏流）+ `uiautomator2`（UI 树与操作），封装为 `mcp-mobile`。
* **iOS 真机（本地 Edge 侧）**：`libimobiledevice` / `go-ios` / `tidevice` + `WebDriverAgent (WDA)`（macOS 结合 `xcrun devicectl`），封装为 `mcp-mobile`。
* **PC 网页端（本地 Edge 侧默认执行）**：**Playwright MCP** 随桌面客户端运行在本地宿主机，天然穿透内网/VPN；支持 Accessibility Tree、CDP 网络/Console 拦截及 `Page.startScreencast` 帧流。
* **宿主机虚拟机（本地 Edge 侧）**：`libvirt` (QEMU/KVM) / `VirtualBox CLI` / `Docker` + VNC/SPICE + SSH/WinRM MCP。
* **双测试模式**：同时兼容 `turn_based`（截图+UI 树回合制）与 `realtime_stream`（类 Skydive 实时视频流 + 人工接管），最终由独立裁判 LLM（Judge）基于多维证据生成交互式 HTML/PDF 报告。

### 2. 线上问题排障助手
* **可观测性 MCP 矩阵（云端按租户配置）**：日志系统 MCP（TLS/SLS/ELK/Loki）、指标 MCP（Prometheus/Grafana）、链路追踪 MCP（Jaeger/SkyWalking）、K8s 只读 MCP、数据库只读 MCP。
* **排障 Skill 与长期记忆**：常见故障 SOP 沉淀为 `SKILL.md`；排障结论异步提炼写入租户长期记忆库，后续同类故障自动召回历史根因。

### 3. 开发助手（本地目录 + 云端沙箱双模式兼容）
* **共享工具内核 (`mcp-dev`)**：`ripgrep` + `tree-sitter` + `git2-rs` 编译为同一二进制。
* **双运行模式**：
  - `edge_local`：运行在本地桌面端，直接读写本机授权代码目录并执行本机单测/Lint；
  - `cloud_sandbox`：运行在云端临时容器沙箱，拉取 GitLab 仓库修改并通过审批后提 MR。

### 4. PRD 拆解（技术方案 + 测试用例）
* **文档解析与流水线**：支持 Markdown/PDF/DOCX 及飞书/Notion MCP，结合租户长期记忆中的架构与表结构规范，经 `adk-graph` 输出技术方案（含 Mermaid 图）与可直接入库执行的结构化测试用例。
