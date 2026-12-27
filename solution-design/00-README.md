# AI Workbench — 完整需求与技术方案设计专集（v3.13 实施基线）

本文件夹汇总 AI Workbench 的产品需求、前端交互、云边 API、系统架构、数据库与部署、跨天长测与飞书集成。**准备实现先读[首期实施与验收](./13-p0-implementation-and-acceptance.md)**，从依赖已满足的 P0 工作项开始；全量页面和功能专册不等于首期承诺。v3.12 用户级权限仍为授权基线，v3.10 离线原型不验证生产权限。

快速体验：[打开离线交互原型](./07-ui-interactive-prototype.html) → 选择「进入演示工作台」，或注册并验证邮箱后在「个人设置」接受演示邀请 → 左下角「个人设置 → 个人飞书机器人」→ 模拟绑定与任务阻塞。也可在「我的待办」处理同一任务。原型只在页面内存中保存演示数据，不连接邮箱、设备、模型或飞书。

本地开发：服务未全部实现时也在本机按模块联调；对象存储使用 Docker MinIO，数据写入命名卷。配置与验收见[数据库与部署专册 §3.2](./05-database-ddl-storage-and-deployment.md)。

---

## 一、全套方案文档目录索引

| 编号 | 文档名称 | 核心覆盖内容 | 目标读者 |
| :--- | :--- | :--- | :--- |
| **01** | [01-product-requirements-prd.md](./01-product-requirements-prd.md) | **产品需求文档**：云端 Agent 与瘦边缘执行器边界、角色权限、飞书需求与测试用例闭环、跨天长测、Agent / SKILL / MCP / 记忆管理、设备注册与纳管、交付里程碑 | 产品经理、架构师、研发/测试负责人 |
| **02** | [02-frontend-ui-and-layout-design.md](./02-frontend-ui-and-layout-design.md) | **前端专册**：5 组 15 入口、图标折叠栏、命令搜索与待办；含独立模型管理、设备注册与边缘节点页面 | 前端工程师、桌面端工程师、UI/UX 设计师 |
| **03** | [03-backend-services-and-api-spec.md](./03-backend-services-and-api-spec.md) | **后端与接口专册**：云端服务职责、桌面与边缘 IPC、设备发现与注册 API、AI 能力管理、飞书同步、跨天任务控制、REST/SSE/WSS/WebRTC/gRPC/MCP 协议 | 云端 Rust 后端工程师、Tauri/边缘端工程师、前后端联调 |
| **04** | [04-system-architecture-and-core-engines.md](./04-system-architecture-and-core-engines.md) | **系统总体技术架构与核心引擎实施方案**：云边端全景分层架构图、Monorepo 工程结构、KV Cache 阶梯上下文压缩、混合记忆检索、三模式自愈测试引擎、边缘本地切帧与免重编码 MP4、Git Worktree / gVisor 沙箱、SQL AST 只读守卫与 PII 脱敏网关 | 系统架构师、AI 引擎工程师、安全工程师 |
| **05** | [05-database-ddl-storage-and-deployment.md](./05-database-ddl-storage-and-deployment.md) | **数据库与部署专册**：多租户 PostgreSQL DDL、设备注册状态与存量迁移、RLS、时间分区、Redis 与 S3、K8s 部署 | DBA、SRE / DevOps 工程师、后端工程师 |
| **06** | [06-long-running-agent-feishu-and-enterprise-ops.md](./06-long-running-agent-feishu-and-enterprise-ops.md) | **云端长时任务、飞书与企业治理**：云端 Agent、持久化游标和分段上下文、飞书双向同步、机柜发布、证据分级和平台可观测；最高 7 天是 P1 验收目标，不是首期 SLA | 架构师、测试负责人、飞书集成负责人 |
| **07** | [07-ui-interactive-prototype.html](./07-ui-interactive-prototype.html) | **离线交互原型 v3.10**：注册登录、个人设置、飞书绑定与任务阻塞交互，保留原业务入口 | 全员直观预览 |
| **08** | [08-edge-device-enrollment-and-inventory.md](./08-edge-device-enrollment-and-inventory.md) | **设备接入专册**：平台发现、授权、注册复核、库存快照/增量、重连对账与跨节点迁移 | 边缘端、后端、测试工程师 |
| **09** | [09-cloud-model-management.md](./09-cloud-model-management.md) | **云端模型管理专册**：供应商连接、模型目录、路由、权限、凭证和跨天任务语义 | 产品、前端、模型平台工程师 |
| **10** | [10-user-accounts-and-personal-feishu-bot.md](./10-user-accounts-and-personal-feishu-bot.md) | **用户账号与个人飞书机器人**：注册登录与企业邀请、双边绑定、任务通知和有权限的交互命令 | 产品、前端、后端、飞书集成负责人 |
| **11** | [11-delivery-quality-and-reliability.md](./11-delivery-quality-and-reliability.md) | **交付质量与可靠性**：需求与用例基线、发布候选、CI 门禁与部署复核、飞书对账、跨天恢复、试点验收。v3.11 新增流程尚未加入 v3.10 离线原型 | 产品、研发、QA、发布负责人、SRE |
| **12** | [12-user-level-authorization.md](./12-user-level-authorization.md) | **用户级权限与数据可见性**：项目成员、逐用户动作权限、资源隐私、服务端过滤、跨端撤权与验收 | 产品、前端、后端、安全工程师 |
| **13** | [13-p0-implementation-and-acceptance.md](./13-p0-implementation-and-acceptance.md) | **P0 开工入口**：Web Playwright + 飞书 Base + GitLab 单项目，六个依赖有序的工作项、AC-01～09 验收和本地样例 | 人类工程师、开发 Agent |
| **14** | [14-task-lifecycle-and-recovery.md](./14-task-lifecycle-and-recovery.md) | **持久化任务生命周期**：排队与总截止、暂停/取消、资源释放、未知动作对账、实时投影与存量迁移 | 云端、前端、测试工程师 |
| **15** | [15-adk-integration-status.md](./15-adk-integration-status.md) | **ADK 3.1 接入进度**：业务入口、配置、评测契约、实现和验收边界 | 云端、边缘端、测试工程师 |

首期实施制品：[测试 OpenAPI](./contracts/p0-test-runs.openapi.yaml) · [生命周期增量 SQL](./contracts/p0-workflow-lifecycle.sql) · [本地合成验收数据](./contracts/p0-local-scenario.json)。

---

## 二、核心架构四句话总览

1. **100% 云端 Agent 大脑 + 纯确定性瘦边缘执行器**：全部 AI 推理、编排、视觉自愈、记忆检索与独立裁判均运行于云端；桌面客户端与实验室无头机柜守护进程零 AI 逻辑、零模型密钥，仅做原生硬件操控与 S3 证据直传。
2. **跨天长测可恢复**：工作流游标、执行代和动作回执由 PostgreSQL 管理，Redis 加速调度；结果未知则核对，连续浸泡记录真实中断。恢复耗时、任务成本与灾备能力须演练量测。
3. **从飞书需求到发布证据的闭环**：从飞书需求生成用例，评审后冻结版本、绑定 CI 提交与制品，只有同一候选的合格证据才可用于复核；执行结论和缺陷经对账回写飞书。CI/CD 继续掌握发布与回滚。
4. **一套同构 UI 覆盖 Web 与 Tauri v2 桌面端**：同办公网投屏优先走 **WebRTC ICE 局域网 P2P 60fps 直连（<35ms，云端零带宽）**，共享真机配备包名白名单越界 32px 高斯模糊隐私围栏与锁释放强制洗消。
