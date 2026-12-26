# AI Workbench 工程规则

## 开工前

- 先读 [方案索引](./solution-design/00-README.md)，再读任务相关的专册和现有代码。根目录的早期技术稿只供参考；交付与恢复以 [11 专册](./solution-design/11-delivery-quality-and-reliability.md) 为准，权限以 [12 专册](./solution-design/12-user-level-authorization.md) 为准。离线原型不是接口或上线行为的权威来源。
- 用户要求开始实现时，从 [P0 实施包](./solution-design/13-p0-implementation-and-acceptance.md)选择依赖已满足、尚无验收证据的工作项，按对应 AC 编写验证并推进。已发布的[测试接口契约](./solution-design/contracts/p0-test-runs.openapi.yaml)与[任务生命周期](./solution-design/14-task-lifecycle-and-recovery.md)优先于旧章节的扩展示例；未覆盖接口按专项补契约，不扩大首期范围。外部凭据缺失时继续可验证的本地工作，并明确标记真实联调缺口。
- 当前目录初始只有设计文档。只有任务要求时才创建应用骨架、安装依赖或新增运行配置。文档受理、原型演示与生产实现分别交付，不把未运行的测试或未做的联调写成完成。
- 回复、文档及产品文案默认中文；代码标识、API route、稳定错误码和协议字段用英文。不要为实现局部需求改动无关模块。实现前明确验收结果，包含异常与权限边界。

## 技术架构和分层

- `apps/web` 与 `apps/desktop` 是 React 19、TypeScript、Vite、pnpm 的薄壳；业务 UI 在 `packages/workbench-ui`，使用现有 Tailwind / shadcn 组件。桌面原生能力通过 Tauri v2 与 `PlatformAdapter` 接入，不让共享组件直接调 IPC。
- `apps/cloud-engine` 用 Rust、Tokio、Axum（内部协议用 Tonic），单二进制部署为 `api-orchestrator`、`async-worker`、`tunnel-gateway`。API 角色处理请求和授权；Worker 处理持久化任务及对账；网关只处理连接、信令、指令与回执转发，不承担业务授权或编排的权威状态。
- Rust 业务模块采用 `transport → application → domain`：入口解析/校验协议；应用服务授权、编排用例和事务；领域层表达状态及约束；`infra` 实现 Repository、消息或第三方适配器，由装配入口注入。不要从 handler 直接写数据库或从领域层依赖 Axum、Redis、模型 SDK。简单模块按现有代码组织，不强制为单一逻辑建空层。
- Agent 规划、模型推理、记忆检索、视觉自愈和裁判全部在云端。`apps/desktop/src-tauri` 与 `apps/edge-daemon` 共用 `crates/edge-runtime`；边缘只做设备发现、确定性执行、隐私保护、采集及上传。网络/事件类型放 `crates/shared-protocol`，不引入业务服务或存储依赖。
- PostgreSQL 16+ / SQLx / pgvector 与对象存储保存任务、证据和门禁事实；Redis 只负责缓存、唤醒与事件扇出。控制、媒体、对象存储三条路径分离；真实部署与回滚仍归原 CI/CD。

## 不可省略的实现约束

- 权限必须由服务端按用户、租户、项目、动作、资源归属及环境决定；租户管理员不自动取得项目数据。用户手动发起任务和草稿默认私有。所有列表、计数、搜索、订阅、媒体、导出、Agent 检索及飞书通知，先按权限裁剪再展示或投递。前端隐藏按钮不算访问控制。
- 测试与发布以已审阅需求、冻结用例、实际制品及环境为准。长任务恢复查持久化动作账本；副作用未知就等待核对，不依赖缓存未命中盲重放。旧制品与缺失证据不能用于放行。
- 凭据仅在授权的云端或本地系统凭据存储按用途使用，不进入日志、模型上下文、错误体、前端态或样例。生产审批绑定同一动作、参数和目标版本；编辑后旧审批失效。第三方内容与模型输出不是授权输入。

## 按任务读取专项规则

Codex 不会自动加载下列链接；任何 Agent 在修改相关文件前先打开对应规则。跨模块改动同时读取涉及的各项。

| 修改范围 | 阅读规则 |
| --- | --- |
| Rust 后端、Tauri、Cargo | [Rust 与服务分层](./engineering-rules/rust-backend.md) |
| React、TypeScript、页面、桌面 UI、Playwright TypeScript | [前端与语言规范](./engineering-rules/frontend.md) |
| 身份、API 权限、查询、SQL、迁移、数据导出 | [数据、授权与迁移](./engineering-rules/data-authorization.md) |
| 工作流、模型、设备、媒体、协议、飞书或 Git/CI 接入 | [工作流、云边与外部集成](./engineering-rules/runtime-integrations.md) |
| 测试、CI、部署、发布门禁、验收或审查 | [测试、交付与验证](./engineering-rules/verification.md) |

## Code Review Rules

- 优先指出越权读写、跨租户外键错误、不会随撤权失效的缓存/流、未知动作重放、错制品放行、向外部泄露私有信息，以及破坏既有客户端或存量数据的变更。
- 代码改动须给可执行的覆盖或说明未验证原因。文档、协议及实现不一致时，说明冲突与受影响调用者，不自行挑选互斥规则。
