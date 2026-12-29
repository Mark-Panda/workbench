# AI Workbench（纯本地桌面客户端）

AI Workbench 是一个纯本地运行的 Tauri v2 + Rust + React 19 桌面客户端，**无云端服务依赖、无需登录注册、无需 Docker / PostgreSQL / Redis / MinIO**，所有数据通过内嵌 SQLite 与本地文件系统加密持久化。

## 核心功能

- **全局 Agent 对话框**：提供独立「Agent 对话」入口以及任意页面随时唤起/收起的全局右侧对话抽屉（`⌘J` / `Ctrl+J`）。可直接切换不同功能的 Agent，聊天记录按 Agent 独立隔离；支持直接驱动当前 Agent 的专业能力，并与绑定飞书机器人的对话实时同步。
- **飞书机器人管理**：支持配置多个飞书企业自建应用机器人，基于飞书官方 WebSocket 长连接（`pbbp2` 协议）由本地客户端直连收发消息（无需公网域名或 Webhook）。强制执行 **1 对 1 唯一绑定约束**：每个 Agent 最多绑定一个飞书机器人，每个飞书机器人只能被一个 Agent 绑定。
- **设备发现管理**：自动发现本机 Android（ADB）、HarmonyOS（HDC）、iOS、宿主机桌面与本地浏览器设备；支持实时画面采集、交互操控、隐私洗消、防休眠锁、本机环境诊断、代码工作区授权与 Coding CLI 扫描。
- **Agent / SKILL / MCP / 模型管理**：支持配置多供应商大模型（OpenAI 兼容 / DeepSeek / Anthropic / Gemini / 本地 Ollama）、Markdown SKILL SOP、Streamable HTTP MCP 服务（基于官方 `rmcp` 自动发现并真实调用工具）以及自定义功能型 Agent。
- **需求拆分为测试用例**：支持粘贴需求正文 / Markdown 或通过已配置飞书机器人导入飞书 Docx / Wiki 文档，自动拆解为结构化思维导图（支持 FreeMind `.mm` 导出）和可执行测试用例。
- **测试用例自动化测试**：支持本机 Chromium + Playwright 执行 Web 单条/批量自动化测试，以及本机真实设备自动化测试，全步骤截图证据保存在本地数据目录。

## 受控文件存储边界（`~/ai-workbench`）

客户端所有产生的文件、数据库、截屏缓存、导出物与脚本严格限制在 `~/ai-workbench` 下（测试环境可通过 `WORKBENCH_HOME` 覆盖）：

```text
~/ai-workbench/
├── data/               # SQLite 数据库（workbench.db，禁止 Agent/脚本访问）
├── artifacts/          # 自动化测试截图与证据
├── scripts/
│   ├── builtin/        # 内置执行脚本（如 Playwright run-case.mjs，自动同步）
│   └── custom/         # 用户或 Agent 生成的自定义脚本
├── exports/            # 导出的思维导图 (.mm) 与报告
├── tmp/                # 设备截屏/控件树临时缓存（自动清理）
└── workspace/          # 唯一允许授权本地代码目录与 Agent 文件读写的沙箱区
```

加密主密钥优先存入系统钥匙串（Keychain），兜底密钥文件与 `~/ai-workbench` 物理隔离，存放在系统私有应用数据目录中。

## 本地开发与验证

```bash
# 运行全部 Rust 单元与集成验收测试（含 SQLite、1-to-1 绑定、全局对话/飞书路由及真实 Playwright 截图实测）
cargo test --workspace

# 桌面端前端类型检查与构建
pnpm desktop:typecheck
pnpm desktop:build

# 启动本地桌面端前端开发服务器
pnpm desktop:dev
```
