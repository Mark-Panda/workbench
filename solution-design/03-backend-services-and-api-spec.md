# 03. 云端与客户端后端功能及 API / 协议规范（v3.12）

> **工程归属**：云端 `apps/cloud-engine` + 共享内核 `crates/*` + 桌面端 `apps/desktop/src-tauri` + 无头机柜端 `apps/edge-daemon`  
> **涵盖范围**：云端/边缘服务与 IPC、REST API 字典及关键请求/响应示例、SSE/WSS/WebRTC/gRPC/MCP。首期测试路径的机器契约见 [P0 OpenAPI](./contracts/p0-test-runs.openapi.yaml)，以其字段、状态、动作权限及错误为准；未覆盖接口仍以本文和专项为设计说明。

---

## 一、云端后端三角色服务模块详细功能设计 (`apps/cloud-engine`)

云端采用**同一 Rust 二进制镜像按 `--role` 启动三类独立微服务角色**，彻底解耦长连接状态与高频 AI 业务发版：

### 1.1 角色一：`tunnel-gateway`（有状态边缘长连接与信令网关层）
| 内部子模块 | 核心后端功能与处理逻辑 |
| :--- | :--- |
| **`EdgeSessionRegistry`** | 校验 `X-Edge-Token`（SHA-256 查表绑定 `tenant_id`），维护本 Pod 内存 `DashMap<AgentId, EdgeConnectionHandle>`，每 10s 刷新 Redis 路由表 `t:{tid}:edge:online:{agent_id} -> grpc_endpoint`（TTL 30s）。 |
| **`SeqReplayBuffer`** | 为每条活跃隧道维护双向单调递增 `seq_id` 与 15 秒窗口（256 帧）`UnackedRing`；客户端 Wi-Fi/VPN 闪断重连上报 `resume_from_cloud_seq` 时自动补发在途帧，保障长耗时步骤不中断。 |
| **`WebRtcSignalingBridge`** | 转发前端浏览器与同办公网 `edge-runtime` 之间的 SDP Offer/Answer 及 ICE Candidate，优先促成局域网 UDP P2P 60fps H.264 直连；跨网穿透失败时签发短期 HMAC `coturn` 凭证。 |
| **`InternalGrpcRelayServer`** | 暴露对内 Tonic gRPC 服务 `TunnelRelayService`，供任意 `api-orchestrator` 或 `async-worker` Pod 低延迟下发反向 MCP 指令、切帧指令或订阅低频 AI 推理视频帧（**严禁二进制帧走 Redis Pub/Sub**）。 |

### 1.2 角色二：`api-orchestrator`（无状态业务 API 与实时 AI 编排层）
| 内部子模块 | 核心后端功能与处理逻辑 |
| :--- | :--- |
| **`AuthAndRlsMiddleware`** | 统一解析 User JWT、Edge Token、CI `API Key` 三轨凭证注入 `AuthPrincipal`；提供闭包式短事务 `run_in_tenant_tx` 自动设置 `app.current_tenant_id`，杜绝跨网络 `.await` 占用数据库连接。 |
| **`WorkflowGraphs` (`adk-graph`)** | 承载四大业务状态图：`PrdDecomposeGraph`（融合增量 `Repo-Map`）、`HybridTestExecutionGraph`（探索 / 确定性缓存极速回放 / VLM 局部自愈 / Realtime 流驱动）、`OpsInvestigationGraph`、`DevEditLintTestGraph`。 |
| **`EpochContextCompressor`** | 工具返回 $>4\text{KB}$ 文本即时执行 **L1 S3 外置**；平时严格 Append-Only 保护大模型前缀 KV Cache，每推进 6~8 步或达 65% 水位触发一次 **Epoch 批量 L2 视觉衰减 + L3 折叠 + L4 锚点摘要** 并打 `cache_control` 断点。 |
| **`PolicyAndIdempotencyGuard`** | `RunBudgetGuard` 限制步数/时长/成本；`DeclarativePolicy` 控制高危审批；运行时用稳定 `call_uid` 和持久化意图、回执来判定可否重放，结果未知进入待核对。 |
| **`LlmAndPrivacyGateway`** | 仅从云端连接租户 BYOK 或企业云 VPC 的私有模型服务；按任务快照与当前安全策略路由、熔断降级、出站脱敏及 Token 预算结算。 |
| **`CloudSandboxManager`** | 调度 K8s `gVisor (runsc)` 预热沙箱池（1.5s 内分配并浅克隆仓库）、管理出网域名白名单代理、提供带租户鉴权的沙箱前端端口动态反向代理 `/sandbox-preview/{id}/`，并在审批后自动创建 GitLab/GitHub MR。 |
| **`UiEventStreamBroadcaster`** | 将运行期事件追加写入 Redis Stream `t:{tid}:stream:ui:{run_id}`（保留 2h），处理前端 SSE 连接的 `Last-Event-ID` 历史补发与实时尾随。 |

### 1.3 角色三：`async-worker`（后台异步任务与重计算消费层）
| 内部子模块 | 核心后端功能与处理逻辑 |
| :--- | :--- |
| **`FairStreamScheduler`** | 消费多租户异步测试队列与后台任务流，按租户并发配额公平轮询调度；管理 Redis 设备独占锁（20s Watchdog 自动续期，释放前下发 `ReleaseAndHygiene` 洗消指令）与并发互斥测试账号池借还。 |
| **`AlertAutoTriageWorker`** | 接收线上监控告警，按指纹 10 分钟窗口去重聚合防风暴；自动匹配排障 `SKILL.md` 并硬件锁定 `StrictlyReadOnly` 权限，60 秒内拉取指标/日志/慢 SQL/变更产出初版根因简报并推送飞书/企微。 |
| **`IncrementalRepoMapIndexer`** | 响应 Git Push Webhook，通过 `tree-sitter` 增量提取仓库 HTTP/gRPC 路由、导出结构体及 `migrations/*.sql` 最新表结构，生成 `<80KB` `Repo-Map` 存入 S3 与 Redis 热缓存。 |
| **`HybridMemoryExtractor`** | 任务完结后异步提炼原子经验，调用租户配置的 Embedding 模型生成 `halfvec` 向量，按余弦相似度 `>0.88` 执行冲突版本演进（`superseded_by`）。 |
| **`JudgeAndReportEngine`** | 独立裁判 `JudgeAgent` 交叉核验前后截图、UI 树、HTTP 5xx HAR 与崩溃日志给出裁决与置信度；`minijinja` 渲染单文件可离线交互 HTML 与 PDF 测试报告上传 S3，并回写 GitLab MR 门禁评论。 |

---

## 二、客户端与本地 Edge 后端功能及 Tauri IPC 接口规范

### 2.1 共享边缘内核 (`crates/edge-runtime`) 六大后端服务模块
（同时编译进桌面客户端 `apps/desktop/src-tauri` 与实验室机柜无头守护进程 `apps/edge-daemon`）

1. **`OutboundTunnelSupervisor`**：TLS 1.3 出站 WSS 连接（支持企业 HTTP/SOCKS5 代理）、指数退避重连（1s~30s）、10s 心跳 RTT 探测、15s 未确认帧重放缓冲。
2. **`HardwareDiscoveryAndWatchdog`**：
   - *Android*：长连接监听 `127.0.0.1:5037` (`host:track-devices-l`)，自动推送守护 `scrcpy-server` 与 `uiautomator2`（崩溃 1s 自拉起），测试前静默安装 APK 并采集 `dumpsys` CPU/内存；
   - *iOS*：在受支持的 macOS 节点监听 `usbmuxd`，区分已接入、信任与自动化就绪；托管 `xcrun devicectl` 和 WDA；
   - *HarmonyOS*：对通过兼容性验证、支持 HDC 的目标启用本地枚举与能力检查；
   - *PC Web*：托管 `playwright-web-mcp` Sidecar，隔离 `BrowserContext`、注入加密 `StorageState`、强制拦截校验**内网域名白名单**、切片 CDP Console/HAR；
   - *Host VM*：探测 `libvirt` / VirtualBox / Docker 实例，桥接 VNC 帧流与受控命令通道。
3. **`EdgeMediaAndSlicerPipeline`**：
   - 本地执行 **8x8 dHash 感知哈希去重**（静止帧不推云端）；
   - 建立 `webrtc-rs` PeerConnection 直连同办公网前端浏览器推送 H.264 60fps 流；
   - 本地内存维护 15s 高清 `FrameRingBuffer`，收到云端 `SliceEvidenceCommand` 后本地切出 `before/after.webp`，并将 `scrcpy` 原始 H.264 码流**免重编码直接 Mux 封装为 `video.mp4`**。
4. **`PrivacyFenceAndHygieneEngine`**：
   - 实时监测真机前台包名，一旦越出 `allowed_bundle_ids` 白名单，200ms 内在本地推流编码前施加 **32px 高斯模糊遮罩**并拦截远端触控；
   - 收到 `ReleaseAndHygiene` 指令后，自动清剪贴板、`force-stop` 被测应用、销毁临时 `BrowserContext` 并回受控空白首页。
5. **`LocalCodeSandbox` (`mcp-dev`)**：`canonicalize()` 真实路径防软链越权、`.aiignore` + 硬黑名单密钥文件拦截、自动创建/回滚/合并 `~/.ai-workbench/worktrees/` 影子分支。
6. **`LocalArtifactSpooler` & `LocalIdempotencyStore`**：嵌入式 SQLite 支撑断网 S3 上传队列（恢复后自动调 `/presign-refresh` 续签补传）与 30 分钟本地 `call_uid` 幂等结果缓存。

### 2.2 桌面端专属原生后端服务与 Tauri v2 IPC 接口清单 (`apps/desktop/src-tauri`)

桌面端前端 (`TauriPlatformAdapter`) 与本地 Rust 内核通过强类型 Tauri IPC 通信：

| Tauri Command 名称 | 入参 Payload (JSON) | 返回值 (JSON) | 核心后端处理逻辑 |
| :--- | :--- | :--- | :--- |
| `edge_get_runtime_status` | `{}` | `{ state, rtt_ms, gateway_pod, pending_spool, prevent_sleep }` | 读取本地隧道状态机、SQLite 待传队列计数与防休眠锁状态 |
| `edge_save_credentials` | `{ access_token?, edge_agent_token? }` | `{ ok: true }` | 调用 `keyring-rs` 写入 macOS Keychain / Windows Credential Manager，零明文落盘 |
| `edge_list_local_devices` | `{}` | `LocalDeviceSummary[]` | 返回当前 USB/本机识别的全部真机、Playwright、VM 及当前占用者与连接方式 (`webrtc_p2p`/`turn_relay`) |
| `edge_update_device_policy` | `{ device_uid, allow_schedule, visibility_scope, privacy_policy }` | `{ ok: true }` | 本地可立即收紧共享与隐私；扩大权限需走云端 `PATCH /edge/devices/{device_id}` 并接收已生效策略，库存上报不改云端共享权限 |
| `edge_owner_force_revoke` | `{ device_uid, reason }` | `{ revoked_run_id }` | **机主最高主权**：立即物理切断该设备 WebRTC/触控通道、执行洗消并上报云端 `OwnerForceRevoke` 挂起对应任务 |
| `edge_authorize_code_dir` | `{ isolation_mode: "git_worktree"\|"snapshot"\|"read_only" }` | `{ workspace_path, git_branch, aiignore_count }` | 弹出 OS 原生文件夹选择器（防前端任意路径试探），校验 Git 仓库并注册至本地白名单 |
| `edge_run_env_doctor` | `{}` | `DependencyHealthItem[]` | 并发探测 `adb`/`scrcpy`/`WDA`/`Chromium`/`git`/`rg` 版本及 macOS 录屏/辅助功能权限 |
| `edge_bootstrap_component` | `{ component_id }` | `(Tauri Channel 流式推送下载百分比)` | 从可信镜像流式下载缺失驱动组件，强制校验编译期固化的 `SHA-256` 后解压至应用数据目录 |
| `edge_set_sleep_inhibitor` | `{ enabled: bool }` | `{ active: bool }` | 调用 macOS `IOPMAssertion` / Win32 `SetThreadExecutionState` / Linux D-Bus 启停防休眠锁 |
| `edge_check_ota_update` | `{ apply_when_idle: bool }` | `{ available, version, waiting_active_locks }` | 校验 `Ed25519` 签名更新清单；若有运行中测试锁则挂载空闲钩子，待锁归零后平滑重启 |

---

## 三、云端 RESTful API 全局约定、错误码与八大模块完整接口字典

### 3.1 全局 HTTP 约定与统一响应信封
- **Base URL**：`https://api.workbench.example.com/api/v1`
- **认证请求头**（三选一）：
  - 用户交互：`Authorization: Bearer <jwt_access_token>`；项目接口使用 `X-Project-Id`，不依赖项目的租户级个人绑定接口使用 `X-Tenant-Id`；两者只选择范围，服务端独立校验成员身份。
  - 边缘节点：`X-Edge-Token: eak_<32_bytes_base62>`
  - CI / Webhook：`X-API-Key: wbk_<32_bytes_base62>`
- **用户级授权**：所有业务表格中的 `Viewer+`、`Dev+` 等是默认动作模板速记，不是实际 API 放行条件。对每次请求解析会话主体，再按其在当前租户及项目的有效成员身份、逐用户动作权限、资源归属、环境策略执行授权。同租户不同项目不互通；租户管理员不得隐式访问项目或个人数据。
- **响应与投影**：先授权再聚合、分页、搜索、订阅或导出；关联对象也重新裁剪。`allowed_actions` 仅用于 UI，不替代写接口验权。资源不存在或对调用者不可发现统一 `404 RESOURCE_NOT_FOUND`；可见但操作未授权才返回 `403 RBAC_PERMISSION_DENIED`。缓存、下载、订阅游标遵守相同授权版本。
- **统一 JSON 响应信封**：
  ```json
  {
    "code": "OK",
    "message": "success",
    "request_id": "req_01JQX8Z9P4K7M2",
    "data": { ... }
  }
  ```
- **标准业务错误码字典**：
  | HTTP 状态码 | 业务 `code` | 含义与前端处理建议 |
  | :--- | :--- | :--- |
  | `401` | `AUTH_TOKEN_EXPIRED` | JWT 过期，自动调用 `/auth/refresh` 刷新重试 |
  | `403` | `RBAC_PERMISSION_DENIED` | 当前项目角色无权执行该操作（如 Developer 尝试签批生产四眼高危工具） |
  | `403` | `SQL_GUARD_REJECTED` | 排障 SQL 未通过 `sqlparser-rs` AST 只读语法校验，返回具体违规子句 |
  | `409` | `DEVICE_LOCK_CONFLICT` | 目标真机占用中；普通用户只收到可用性和允许公开的预计释放时间，拥有诊断权限且有权查看占用任务时才返回其摘要 |
  | `409` | `APPROVAL_ALREADY_PROCESSED` | 高危审批已被其他授权人处理或幂等锁冲突 |
  | `429` | `TENANT_QUOTA_EXCEEDED` | 租户月度 Token 配额或单次运行预算已耗尽 |
  | `502` | `EDGE_TUNNEL_OFFLINE` | 目标边缘客户端离线且超过 15s 闪断重连窗口 |

---

### 3.2 模块一 & 二：认证、租户项目 RBAC、模型网关与 FinOps 接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/auth/register` | Public | `{ email, display_name, password }`，统一返回 `202`；仅触发邮箱验证、不会授予租户权限 |
| `POST` | `/auth/verify-email` | 一次性验证 | `{ challenge_id, proof }`，验证后可登录；不返回项目凭证 |
| `POST` | `/auth/login` | Public | `{ email, password }`；成功返回 `{ access_token, expires_in, user, tenants }`；需要因子时返回 `mfa_required` 与限时 `challenge_id`，未完成前不签发业务会话 |
| `POST` | `/auth/mfa/verify` | 有效登录挑战 | `{ challenge_id, otp }`，单次消费；仍需通过租户入口的 MFA 策略 |
| `GET` | `/auth/oidc/{provider}/authorize`、`/auth/oidc/{provider}/callback` | Public / 授权回调 | 按已登记的企业提供方启动登录；使用官方 SDK 或成熟库验证授权响应、签发方及会话绑定，按签发方与主体映射账号 |
| `POST` | `/auth/password/reset-request`、`/auth/password/reset-confirm` | Public / 一次性验证 | 申请通常返回 `202`，确认后更新密码并撤销现有账号会话 |
| `POST` | `/auth/refresh` | Cookie | 基于 HttpOnly Refresh Cookie 轮换新 JWT |
| `POST` | `/auth/logout` | 当前会话 | 撤销当前会话族；登出不取消任务或解绑飞书 |
| `GET` | `/account/me` | 本人 | 当前用户与已验证状态、有权租户；无授权租户时 `tenants: []` |
| `GET` / `DELETE` | `/account/sessions` / `/account/sessions/{id}` | 本人 | 查看会话及注销指定会话族，不返回凭据 |
| `POST` | `/account/step-up` | 当前会话 | 发起或完成近期身份验证，方式随账号与租户策略选择；验证结果限定当前会话、租户和用途，个人机器人绑定与换绑使用 `personal_feishu_bind` 用途 |
| `GET` / `POST` | `/tenants/current/invitations` | 租户 Admin/Owner | 查看或创建邀请，提交 `{ email, tenant_role }`；只允许授予操作者有权分配的角色，邮件异步发送，列表不返回邀请码 |
| `POST` | `/account/invitations/accept` | 邮箱已验证 | 按邀请目标校验邮箱/身份，事务内建立成员与消费邀请码 |
| `GET` | `/tenants/current/projects` | Viewer+ | 获取当前租户下用户可见的项目空间列表及活跃设备/任务统计 |
| `POST` | `/projects` | Admin/Owner | 创建新项目空间 `{ key_code, name, description }`；事务中显式登记初始项目负责人，不给所有租户管理员自动加入 |
| `GET` / `DELETE` | `/projects/{pid}/members` / `/projects/{pid}/members/{uid}` | 获委派的项目成员管理者 | 分页查项目成员、移除指定成员；移除附 `If-Match`，原逐用户权限与临时评审随成员资格一并失效 |
| `PUT` | `/projects/{pid}/members/{uid}` | 获委派的项目成员管理者 | 设置本租户成员的项目角色；`If-Match` 检查当前版本（直接新增用 `If-None-Match: *`）；限制可授予角色，不允许自行提权 |
| `GET` / `PUT` | `/projects/{pid}/members/{uid}/permissions` | 获委派的项目权限管理者 | 读取或替换显式覆写 `{ overrides: [{ permission_key, effect, expires_at? }], reason }` 并用 `If-Match` 防止覆盖；字典必须可委派，说明原因，事务内审计并推送失效 |
| `GET` | `/projects/{pid}/my-permissions` | 当前项目成员 | 返回自己的有效项目动作模板及 `authz_revision`，不返回他人权限；单个资源仍使用服务端返回的 `allowed_actions` |
| `POST` | `/projects/{pid}/api-keys` | Maintainer+ | 签发限定 `scopes` 与过期时间的 CI / Webhook 服务密钥（明文仅返回一次） |
| `GET/POST` | `/governance/llm-providers` | 租户 Admin/Owner | 分页查询或新增供应商 `{ name, provider_type, access_mode, base_url, credential? }`；响应只返回 `key_present` |
| `GET/PATCH` | `/governance/llm-providers/{id}` | 租户 Admin/Owner | 获取详情，或带 `If-Match` 编辑名称、启停；连接地址变更需先验通再生效 |
| `POST` | `/governance/llm-providers/{id}/check` | 租户 Admin/Owner | 返回 `202 { check_id }`，云端用合成数据进行连通性检测 |
| `POST` | `/governance/llm-providers/{id}/rotate-credential` | 租户 Admin/Owner | `{ credential }` + `If-Match`；验证新凭证后原子替换，失败保留旧凭证 |
| `POST` | `/governance/llm-providers/{id}/revoke-credential` | 租户 Admin/Owner | 带 `If-Match` 紧急吊销本平台保存的凭证并停止使用；上游凭证也应在供应商侧作废 |
| `GET/POST` | `/governance/llm-models` | 租户 Admin/Owner | 分页查询或添加模型 `{ provider_id, upstream_model_id, display_name, capabilities, scope, project_ids?, embedding_dimensions?, embedding_space_id? }` |
| `GET/PATCH` | `/governance/llm-models/{id}` | 租户 Admin/Owner | 详情含引用摘要；带 `If-Match` 更新范围、名称和启停，已被引用的项不能破坏性修改 |
| `POST` | `/governance/llm-models/{id}/check` | 租户 Admin/Owner | 返回 `202 { check_id }`，探测对应模型与声明能力；启用须匹配本次通过的配置版本 |
| `GET` | `/governance/llm-checks/{check_id}` | 租户 Admin/Owner | 查询 `{ status, reason_code?, checked_at?, latency_ms? }`；错误体不含密钥、上游原始响应或真实用户内容 |
| `GET` | `/hub/models?profile=chat` | 当前项目成员 | 可用于 Agent 绑定的目录：`{ id, display_name, capabilities }`，含适用的当前默认路由摘要，不返回端点与密钥 |
| `GET/PUT` | `/governance/llm-routing` | 租户 Admin/Owner | 读取已发布集合及 `ETag`；发布带 `If-Match` 的 `{ routes: [{ profile, primary_model_id, fallback_model_id? }] }`，整组校验后原子发布 |
| `POST` | `/governance/pii-scrubber/preview` | Admin+ | 在线脱敏沙盒测试：输入样本日志/代码，返回命中规则明细与脱敏后文本 |
| `GET` | `/governance/finops/summary` | Admin+ | 查询时间窗内按项目/模块/模型聚合的 Token 消耗、**KV Cache 命中率**与压缩节省金额 |
| `GET` | `/governance/audit-logs` | Admin+ | 分页检索审计日志，支持 `?verify_hash_chain=true` 校验防篡改哈希链完整性 |

路由类别使用 `chat / vision / realtime / code / summary / embedding`。未配置的工作负载不隐式路由到其他类别。`409 MODEL_IN_USE` 返回当前调用者可见的引用；`412 MODEL_CONFIG_STALE` 表示版本已变；`422 MODEL_CAPABILITY_MISMATCH`、`MODEL_NOT_VERIFIED` 表示配置不合法。操作和密钥隔离见[模型管理专册](./09-cloud-model-management.md)。

Agent 的 `model_binding` 接受 `{ mode: "default" }` 或 `{ mode: "explicit", primary_model_id, fallback_model_id? }`；保存和试跑都在云端校验当前项目范围与编排能力。旧客户端按兼容映射读写已明确匹配的旧模型名，不能识别时返回绑定待修复，不静默切换默认。

---

### 3.3 模块三：边缘节点、设备注册与离线预签名续签接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/edge/agents` | 节点所有人或有节点管理权限的用户 | 查询可管理的桌面客户端或机柜，普通测试成员用设备池选择器，只看有权使用的型号和可用性 |
| `POST` | `/edge/tokens` | Developer+ | 签发个人桌面端或机柜级（需 Admin）`Agent Token`，返回 `token` 与 `aiworkbench://` 唤起链接 |
| `DELETE` | `/edge/agents/{agent_id}` | Owner/本人 | 吊销节点令牌并通知 `tunnel-gateway` 断开 WSS；保留节点及设备历史引用，不物理删除 |
| `POST` | `/edge/presign-refresh` | **Edge Token** | 供边缘 `LocalArtifactSpooler` 断网恢复后批量换取新的 S3 Presigned PUT URL |
| `GET` | `/edge/device-discoveries` | 设备管理权限 | 分页查询当前用户可处理的接入观察，返回 `discovery_id`、平台、节点、就绪状态与可用动作；有权时标记为可迁移 |
| `POST` | `/edge/device-discoveries/{id}/dismiss` | 设备管理权限 | 忽略本次发现；同一在线会话的心跳不恢复待办，重新接入才会产生新候选 |
| `GET` | `/edge/devices` | Viewer+，受可见范围约束 | 设备管理清单，含已停用；支持 `platform`、`status`、`q`、`cursor`、`limit`，返回筛选结果及独立汇总 |
| `POST` | `/edge/devices` | 设备管理权限 | 以 `discovery_id` 确认候选，或以 `edge_agent_id`、`platform`、`connection_ref` 提交手动注册 |
| `GET` / `PATCH` | `/edge/devices/{device_id}` | 读取同清单；修改需设备管理权限 | 读取详情；按 `If-Match` 更新名称、标签、可见范围、调度、温控和占用策略、隐私白名单或启停状态 |
| `POST` | `/edge/devices/{device_id}/transfer` | 有权管理原设备和目标节点 | `{ discovery_id }`，带 `If-Match` 与 `Idempotency-Key`；复核两侧状态，切换挂载节点，保留设备 ID 和历史 |
| `DELETE` | `/edge/devices/{device_id}` | 设备管理权限 | 逻辑注销；仍有租约返回 `DEVICE_LOCK_CONFLICT`，完成释放洗消后返回 `OK`；重试不重复注销或洗消 |

**设备契约**：
- 设备管理权限：个人设备由机主管理，项目共享设备由机主或有该项目管理动作的成员管理，租户公共设备及扩大为租户可见需租户公共资源管理权限。Web 和桌面共用同一授权；边缘上报鉴权后仅能更新自身设备的在线数据与发现状态，不能修改共享范围或批准注册。
- 注册请求为 `{ discovery_id }`，或 `{ edge_agent_id, platform, connection_ref, name, tags?, visibility_scope?, privacy_policy? }`；`project_id` 由请求项目上下文确定。`connection_ref` 是边缘节点已配置的设备标识，云端不直接连接用户输入的地址。节点确认设备身份和当前可用性后，按租户内规范化 `device_uid` 做唯一注册。两种路径均使用 `Idempotency-Key`；同一键、同一请求重放原结果，另一个请求遇已注册设备返回 `409 DEVICE_ALREADY_REGISTERED`，候选过期返回 `409 DEVICE_DISCOVERY_STALE`。
- 清单 `data` 含 `{ items, next_cursor, summary }`，汇总只基于当前用户可见设备。普通使用者只看到必要的设备名称、能力、状态和可用性；序列号、节点身份、隐私/调度配置与注册人只在有权的管理视图返回。配置修改使用 `ETag`，版本过期返回 `412 DEVICE_CONFIG_STALE`。
- 注册生命周期与心跳/占用状态分离：是否可用于自动测试仍以 `GET /test/devices` 为准，必须满足已注册且启用、对项目可用、允许调度、健康、在线且无占用。停用不改变 `allow_schedule`；配置变更和注销须与新租约准入串行化，待当前租约释放并收到边缘洗消确认才可注销。节点离线或处理未完成时，不向前端报告注销成功；成功写操作记录到现有审计日志。
- 待授权设备可显示在待处理清单，但 `VerifyDevice` 返回未就绪时拒绝注册。迁移发现旧绑定未释放时返回 `409 DEVICE_TRANSFER_BLOCKED`；仅旧节点离线不视作已释放。设备库存快照、增量、确认与复核报文见[设备接入与对账专册](./08-edge-device-enrollment-and-inventory.md)。

#### 核心接口 Schema：`POST /api/v1/edge/presign-refresh`
```json
// Request (Header: X-Edge-Token: eak_xxx)
{
  "expired_items": [
    { "execution_id": "exec_01JQ...", "artifact_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/exec_01/steps/004_after.webp", "content_type": "image/webp", "size_bytes": 142800 }
  ]
}
// Response data
{
  "refreshed_targets": [
    { "artifact_uri": "tenants/t_01/artifacts/.../004_after.webp", "put_url": "https://s3.../...", "expires_at": "2026-12-25T10:45:00Z" }
  ]
}
```

---

### 3.4 模块四：飞书需求文档（Docx/Wiki）、飞书测试用例双向同步与 RTM 接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/prd` | Viewer+ | **分页查询飞书需求拆解任务列表**（返回每份需求的飞书修订号、当前拆解/同步阶段百分比 `progress_pct`、`stage_label`、飞书用例数与最近通过率） |
| `POST` | `/prd/import-feishu` | Developer/QA+ | 传入飞书云文档 (`/docx/`) 或飞书知识库 (`/wiki/`) 链接，云端预检飞书阅读权限、拉取全量 Block 树与原型图并开启 `drive.file.edit_v1` 修订变更订阅 |
| `POST` | `/prd/import-jobs` | `requirements.edit` | 工作台异步入口。接收 `doc_token`、`revision`、可选 `agent_id`；入队持久化后返回 `202` 和任务快照。相同用户重复提交同一文档和修订时复用进行中的任务。 |
| `GET` | `/prd/import-jobs` | `requirements.read` | 读取当前项目中调用者本人提交的最近 50 条导入任务，进行中的任务优先。返回 `id`、`source_ref`、`revision`、`state`、`stage`、`error_message`、`prd_document_id`、`created_at` 和 `updated_at`。 |
| `GET` | `/prd/{prd_id}/feishu-conflicts` | QA/Dev+ | **飞书双向冲突检测**：检测绑定的飞书多维表格/飞书项目是否存在外部人工修订差异，供前端「暂存审核台」展示合并提示横幅 |
| `POST` | `/prd/{prd_id}/generate-spec` | Developer+ | **100% 云端 Agent 推理**：结合关联仓库 `Repo-Map` 与长期记忆流式生成技术方案与结构化测试用例草案 |
| `POST` | `/prd/{prd_id}/publish-feishu-doc` | Developer+ | 将协同定稿的技术方案（含 Mermaid 图与增量 DDL）一键发布为新的飞书知识库子文档并回填飞书项目需求卡 |
| `POST` | `/prd/{prd_id}/sync-feishu-cases` | QA/Dev+ | **生成并双向绑定「飞书测试用例」**：一键写入**飞书多维表格 (`bitable`) / 飞书项目 (`meego_case`) / 飞书电子表格 (`sheets`)**，记录每条用例的 `feishu_record_id` 双向映射 |
| `POST` | `/feishu/cases/pull-latest` | QA/Dev+ | 从绑定的飞书多维表格或飞书项目增量拉取 QA 在飞书内最新评审修订的用例步骤与优先级；若本地存在未同步修改则返回 `409` 并登记 `conflict` 同步操作，不静默覆盖 |
| `PATCH` | `/test-cases/{case_id}` | `requirements.edit` | 人工编辑用例：需 `If-Match` 或 `expected_revision` 乐观锁；生成不可变修订快照；已绑定飞书的用例登记出站同步并立即尝试写入 |
| `POST` | `/test-cases/{case_id}/archive` | `requirements.edit` | 归档用例（需版本校验）：不再进入已评审可运行清单，不物理删除以保留追溯与冻结项引用 |
| `GET` | `/test-cases/{case_id}/revisions` | `requirements.read` | 查看当前用户可见用例的修订历史（修订号、来源、修改原因、内容快照） |
| `POST` | `/test-cases/{case_id}/preflight` | `requirements.read` | 执行前用例可执行性校验：返回 `executable`、`normalized_assertion`、`errors`、`warnings`；创建测试运行时服务端同样校验，不可执行用例返回 `422`，不进入冻结清单 |
| `POST` | `/prd/{prd_id}/case-edit-sessions` | `requirements.edit` | 创建对话式用例修改会话（可限定 `case_ids` 范围与 Agent）；会话仅创建者可见 |
| `GET` | `/prd/{prd_id}/case-edit-sessions` | `requirements.read` | 列出当前用户在该需求下的修改会话摘要 |
| `GET` | `/case-edit-sessions/{session_id}` | `requirements.read` | 读取本人会话的消息、最新变更提案与逐项差异；提案只读展示，不直接改写用例 |
| `POST` | `/case-edit-sessions/{session_id}/messages` | `requirements.edit` | 发送对话消息，由用例修改 Agent 生成结构化变更提案（create / update / archive），等待人工确认 |
| `POST` | `/case-change-proposals/{proposal_id}/apply` | `requirements.edit` | 应用所选提案项：服务端按当前修订重新校验权限与版本，生成 `agent_edit` 修订并登记飞书出箱；版本冲突返回 `409` |
| `POST` | `/case-change-proposals/{proposal_id}/reject` | `requirements.edit` | 拒绝待处理提案，不产生用例变更 |
| `POST` | `/case-edit-agent/eval` | `requirements.read` | 对已配置的用例修改 Agent 运行固定黄金集评测，返回逐条通过情况与通过率、延迟、令牌用量；仅只读校验，不写入用例 |
| `GET` | `/projects/{pid}/sync-operations/{operation_key}/conflict` | `requirements.read` | 查看飞书同步冲突的三方内容：上次同步基线修订、本地当前修订、飞书远端修改 |
| `POST` | `/projects/{pid}/sync-operations/{operation_key}/resolve` | `requirements.edit` | 解决飞书同步冲突：`use_local` 强制回写本地内容，`use_remote` 采用远端并生成 `feishu_import` 修订，`use_merged` 保存人工三方合并结果为新修订并回写 |
| `POST` | `/webhooks/feishu/events` | 飞书集成应用 | PRD 文档事件、项目群指令或企业审批（回调按平台类型路由）；不接收个人机器人操作 |
| `GET` | `/projects/{pid}/rtm-matrix` | Viewer+ | 获取端到端追溯矩阵（飞书 PRD 功能点 $\leftrightarrow$ 飞书技术方案 $\leftrightarrow$ MR $\leftrightarrow$ 飞书测试用例 $\leftrightarrow$ 最新通过率与飞书缺陷卡） |

#### 核心接口 Schema：`POST /api/v1/prd/{prd_id}/sync-feishu-cases`
```json
// Request
{
  "carrier_type": "feishu_bitable",
  "create_new_bitable": false,
  "target_app_token": "bascn9X2kLp8...",
  "target_table_id": "tbl7Qm1Nv4...",
  "meego_project_key": "ruxiao",
  "meego_story_id": "4910283",
  "auto_writeback_execution_result": true,
  "auto_create_feishu_bug_on_fail": true,
  "case_draft_ids": ["draft_01", "draft_02", "draft_03"]
}
// Response data
{
  "synced_count": 3,
  "feishu_carrier_url": "https://corp.feishu.cn/base/bascn9X2kLp8?table=tbl7Qm1Nv4",
  "mappings": [
    { "test_case_id": "tc_01JQX...", "feishu_record_id": "rec9a8f12", "meego_case_id": "501291" }
  ]
}
```

---

### 3.5 模块五：跨端 AI 测试平台与跨天长时巡航任务 (`Durable Campaign`) 接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/test/devices` | Viewer+ | 按平台、标签、电量与温度健康度过滤当前项目可调度的跨端设备池 |
| `POST` | `/test/devices/{uid}/lease` | Dev/QA+ | 申请 30 分钟远程手动独占调试租约，返回 WebRTC P2P 投屏连接票据 |
| `DELETE` | `/test/devices/{uid}/lease` | 租借人/Admin | 提前归还真机租约，立即触发边缘端 `ReleaseAndHygiene` 洗消流水线 |
| `POST` | `/test/packages/upload-url` | QA/APIKey | 申请上传 `.apk` / `.ipa` 的 S3 分片直传 URL |
| `GET/POST` | `/test/datasets` | QA/Dev+ | 管理 DDT 参数表、并发互斥测试账号池及 **账号绑定的 TOTP/短信验证码提取源配置** |
| `POST` | `/test/playground/eval-step` | QA/Dev+ | **Midscene 风格单步 Playground 试跑接口**：针对当前定格的设备/浏览器现场即时执行微调后的单步自然语言动作或 `aiAssert`，验证通过后可一键回写飞书测试用例 |
| `POST` | `/test/runs` | QA/Dev/APIKey| 发起测试批次或跨天长测；排队前读取已评审用例并冻结执行清单。传 `release_candidate_id` 时按候选校验制品与环境；既有 `ci_metadata` 仅作关联，不能充当发布凭证。结果异步回写飞书 |
| `GET` | `/test/runs` | Viewer+ | **分页查询测试批次与跨天长测任务列表**（含实时分色计数 `passed/healed/failed/running/queued`、`progress_pct`、吞吐速率 `cases_per_hour`、动态 `eta_seconds` 与飞书已回写数） |
| `GET` | `/test/runs/{run_id}/live-matrix` | Viewer+ | **获取单批次二级实时进度矩阵快照**：返回所有并发活跃设备泳道（当前用例、当前步骤 `current_step/total_steps`、实时动作描述、2s 缩略帧 URL、温度/电量）及全量飞书用例实时步骤进度分页表 |
| `GET` | `/test/runs/{run_id}/progress-stream` (**SSE**) | Viewer+ | 支持 `Last-Event-ID`；事件附业务版本，游标过期发送 `resync_required` 后断开。前端重新读取带 `projection_version` 和 `stream_cursor` 的 `live-matrix` 快照再接增量，不按旧流继续累计 |
| `POST` | `/test/runs/{run_id}/pause`、`/resume`、`/cancel` | `test.run.pause` / `test.run.resume` / `test.run.cancel`，另校验本人或有权的项目范围 | 携带 `If-Match` 与 `Idempotency-Key`，返回 `202` 受理；新控制请求须校验当前状态、版本和授权。取消触发资源收尾，不回滚动作。 |
| `GET` | `/test/runs/{run_id}/durable-status`| Viewer+ | 查询长时任务持久化游标、当前纪元（Episode）上下文体积、云端 Worker 租约接管次数及真机过热自动换机漂移日志 |
| `GET` | `/test/runs/{run_id}/report` | 运行可读，证据独立授权 | 返回已授权的报告摘要和证据资源 ID；默认不返回直接对象存储下载 URL。截图、原始日志等证据仅通过受控资源读取 |
| `POST` | `/test/executions/{exec_id}/create-feishu-bug` | QA/Dev+ | 一键（或自动）在飞书项目创建关联失败证据的缺陷卡并回填至飞书多维表格用例行 |
| `POST` | `/test/executions/{exec_id}/escalate-to-dev` | QA/Dev+ | 一键打包失败步骤截图、HAR 5xx 报文与崩溃堆栈转交云端开发助手修复 |
| `GET` | `/test/execution-metrics` | `test.read` | 读取当前项目执行优化指标：确定性缓存命中/失效计数、执行路径分布（`deterministic` / `llm_healed` / `llm_heal_failed`）、LLM 调用与令牌用量、脚本问题自动修复提案数 |
| `POST` | `/device-agent/schedule/plan` | `test.run` | 预览设备调度方案：按优先级、平台/应用版本亲和、温度与电量冷却阈值计算可分配设备、跳过原因及未分配用例；只读预览，不实际派发 |

#### 全量跨端扩展示例：`POST /api/v1/test/runs`

下例展示后续 Android 场景，不是 P0 输入。P0 只接 Chromium，创建字段、冻结输入的排他关系、进度帧和证据路径以 [P0 OpenAPI](./contracts/p0-test-runs.openapi.yaml)为准。时间、暂停/取消和待核对语义见[任务生命周期](./14-task-lifecycle-and-recovery.md)。
```json
// Request
{
  "name": "收银台 v2.4 发版门禁回归",
  "suite_id": "suite_01JQX...",
  "case_ids": [],
  "app_package_id": "pkg_android_20401",
  "driver_mode": "cached_self_healing",
  "device_strategy": {
    "match_mode": "tag_pool",
    "platform": "android",
    "required_tags": ["pay_env_vpn"],
    "max_parallel_devices": 3
  },
  "driver_config": {
    "install_policy": "upgrade_and_clear_cache",
    "account_pool_dataset_id": "ds_vip_accounts",
    "auto_retry_on_fail": 1
  },
  "ci_metadata": {
    "repo_url": "https://gitlab.corp/pay/pay-app",
    "mr_iid": 412,
    "commit_sha": "a91f3c8"
  }
}
// Response data
{
  "test_run_id": "trun_01JQX9A2...",
  "status": "queued",
  "expanded_execution_count": 18,
  "live_monitor_url": "/test/runs/trun_01JQX9A2.../live"
}
```

---

### 3.6 模块六：线上问题排障助手接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/webhooks/alerts/{project_hook_token}` | Webhook Token | 接收 AlertManager / Grafana / 云监控告警载荷；10 分钟同指纹防风暴聚合，首次触发自动投递 `StrictlyReadOnly` 60s 后台预排障 |
| `GET` | `/ops/incidents` | Viewer+ | 分页查询告警排障工单列表（筛选 `triaging` / `investigating` / `mitigated` / `resolved`） |
| `POST` | `/ops/incidents/{id}/messages` | SRE/Dev+ | 在多人协同作战室发送追问指令，触发或接续 `agent_run` |
| `POST` | `/ops/incidents/{id}/pins` | SRE/Dev+ | 将某张指标图、日志切片或结论固定（Pin）到作战室右侧协同证据板 |
| `GET` | `/artifacts/{artifact_id}/slice` | 父对象可读且有证据查看权 | 由服务端解析对象地址，支持 `start_line`、`limit` 与受限搜索；拒绝客户端提供的对象存储 URI |
| `GET` | `/artifacts/{artifact_id}/content` | 父对象可读且有下载权 | 授权下载与 Range 续传；撤权后不得继续请求或重开已授权链接 |
| `POST` | `/ops/incidents/{id}/postmortem` | SRE/Maintainer+| 基于作战室时间轴与钉选证据一键生成标准化 COE 复盘报告（支持同步导出飞书文档）并返回待确认长期记忆候选条目 |

---

### 3.7 模块七：AI 开发助手接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `POST` | `/webhooks/git/push` | Webhook Token | 接收 GitLab/GitHub Push 事件，触发 `async-worker` 增量更新对应分支 `Repo-Map` 索引 |
| `GET/POST` | `/dev/workspaces` | Developer+ | 查询或注册 `edge_local`（绑定在线边缘节点目录与 `git_worktree` 策略）或 `cloud_sandbox`（绑定 Git 远端仓库）代码工作区 |
| `GET` | `/dev/sessions` | Viewer+ | **分页查询编码与缺陷修复任务列表**（含上游关联单据、当前阶段百分比 `progress_pct`、自愈单测轮次、变更行数与关联 MR 状态） |
| `POST` | `/dev/sessions` | Developer+ | 创建编码会话（可携带 `from_test_execution_id` 或 `from_incident_id` 自动注入缺陷全套证据上下文；云沙箱模式 1.5s 内绑定预热 gVisor Pod） |
| `POST` | `/dev/sessions/{id}/tasks` | Developer+ | 发送编码需求或迭代修改意见，触发“检索-修改-编译-单测自愈”循环（SSE 流式推送 Unified Diff 与终端输出） |
| `POST` | `/dev/sessions/{id}/apply-hunks` | Developer+ | **提交人工逐块（Hunk）勾选审阅后的最终补丁**：`edge_local` 模式合并回本地目标分支；`cloud_sandbox` 模式自动 Commit/Push 并创建 GitLab/GitHub MR |
| `POST` | `/dev/sessions/{id}/rollback` | Developer+ | 一键无损回滚本地快照或销毁临时 `git worktree` 分支 |
| `ANY` | `/sandbox-preview/{sandbox_id}/*`| Cookie JWT | 安全反向代理云端 gVisor 沙箱内启动的前端预览端口（供工作台右侧内嵌 iframe 实时验收） |

#### 核心接口 Schema：`POST /api/v1/dev/sessions/{id}/apply-hunks`
```json
// Request
{
  "commit_message": "fix(http): prevent upstream 502 by aligning pool keep_alive timeout (#INC-89)",
  "selected_files": [
    {
      "file_path": "src/http/client.rs",
      "accepted_hunk_indices": [0, 1],
      "manual_override_content": null
    },
    {
      "file_path": "src/config.rs",
      "accepted_hunk_indices": [0],
      "manual_override_content": null
    }
  ],
  "delivery_action": "create_gitlab_mr",
  "target_branch": "main"
}
// Response data
{
  "applied": true,
  "branch_name": "ai-wb/fix-inc-89",
  "commit_sha": "e4b821d",
  "merge_request_url": "https://gitlab.corp/pay/pay-core/-/merge_requests/518"
}
```

---

### 3.8 模块八：云端 Agent 智能体、SKILL 技能库、MCP 服务管理、长期记忆、四眼审批与 AgentOps Trace 接口

| 方法 | 路径 | 权限 | 接口说明 |
| :--- | :--- | :--- | :--- |
| `GET` | `/hub/agents` | Viewer+ | **分页查询云端 Agent 智能体列表**（按 `category`、系统预置/自定义、启用状态筛选，返回绑定的模型、挂载 SKILL 数与绑定 MCP 清单） |
| `POST` | `/hub/agents` | Maintainer/Dev+ | **创建自定义云端 Agent**（保存主备云端模型、System Prompt 模板、挂载 `bound_skill_ids`、绑定 `bound_mcp_ids`、最大步数预算与默认审批策略） |
| `PUT/DELETE` | `/hub/agents/{agent_id}` | Maintainer/Dev+ | **编辑修改或删除 Agent 配置**（更新 Prompt、增删挂载的 SKILL/MCP、切换启停或回滚历史版本；系统内置 Agent 仅允许修改模型与启停或克隆后定制） |
| `POST` | `/hub/agents/{agent_id}/clone` | Maintainer/Dev+ | 基于预置或已有 Agent 一键克隆为项目自定义副本进入编辑态 |
| `POST` | `/hub/agents/{agent_id}/debug-run` (**SSE**) | Maintainer/Dev+ | **Agent Studio 右栏在线试跑调试接口**：传入未保存草稿配置与测试指令，云端实时返回推理流、命中 SKILL 与拟调用 MCP 工具轨迹（高危写工具默认 Dry-Run 拦截预览） |
| `GET/POST` | `/hub/skills` | Viewer+ / Maintainer+ | 分页查询 SKILL 技能列表（按分类/关键词筛选），或新建自定义 `SKILL.md` |
| `PUT/DELETE` | `/hub/skills/{skill_id}` | Maintainer+ | **在线编辑修改 `SKILL.md` 正文、所需 MCP 声明、启停状态或删除自定义技能**（自动递增 `version` 留存历史快照） |
| `POST` | `/hub/skills/{skill_id}/evaluate` | Maintainer+ | 触发该 SKILL 绑定的历史基准案例集云端回归评测并返回通过率对比 |
| `GET/POST` | `/hub/mcp-servers` | Viewer+ / Maintainer+ | 查询已接入 MCP 服务列表，或接入新 MCP Server（`streamable_http` / `edge_tunnel`） |
| `PUT/DELETE` | `/hub/mcp-servers/{mcp_id}` | Maintainer+ | **编辑修改 MCP 连接地址/凭证/所属边缘节点、逐个修改 Tool 安全审批级别（`read_only`/`mutating_single`/`critical_four_eyes`/`blocked`）**，或移除 MCP |
| `POST` | `/hub/mcp-servers/{mcp_id}/probe-tools` | Maintainer+ | 一键测试 MCP 连通性（含 RTT 探测）并重新同步最新 Tool Schema 清单与 SHA-256 指纹 |
| `GET/POST` | `/hub/memories` | Viewer+ / Dev+ | 分页查询长期记忆列表（按 `tenant/project/user` 作用域过滤），或**手动新增团队规范记忆**（自动异步生成 `halfvec` 向量） |
| `GET` | `/hub/memories/search` | Viewer+ | 触发 `halfvec` 向量 + PostgreSQL BM25 的 **RRF 双路混合检索** |
| `PATCH/DELETE`| `/hub/memories/{mem_id}` | Maintainer/本人| **人工在线编辑修改记忆正文**、切换 `is_pinned=true` 置顶必召回，或删除/归档过时经验 |
| `GET` | `/runs/{run_id}/events` (**SSE**) | Viewer+ | **统一实时事件流端点**：支持 Header `Last-Event-ID: 1735092000123-0` 从 Redis Stream 无断层回放并尾随实时进度 |
| `POST` | `/runs/{run_id}/approve` | 获得该动作审批权限的 SRE/Maintainer+ | `{ decision: "approve"\|"reject", action_version, modified_args?, comment }`；若含修改参数，将请求作为新动作版本的提案，旧签批失效，本次不计签。仅同一版本满签且执行时权限仍有效，才由 PostgreSQL 条件认领动作 |
| `POST` | `/runs/{run_id}/rollback-action` | SRE/Maintainer+| **生产变更执行后一键回滚接口**：对刚放行执行的 ConfigMap/Deployment 变更立即触发逆向快照回滚 |
| `POST` | `/runs/{run_id}/resume-from-checkpoint` | Maintainer+ | 针对熔断（`circuit_broken`）任务注入人工引导提示词后断点续跑 |
| `GET` | `/traces/runs` | Viewer+ | **分页查询全局跨模块 Agent 运行队列列表**（含步数预算进度 `current_step/max_steps`、成本水位与实时状态） |
| `GET` | `/projects/{pid}/live-progress-stream` (**SSE**) | Viewer+ | **项目级全局列表实时进度聚合 SSE 流**：供云端各模块一级列表页订阅所有活跃 PRD 拆解、测试批次、排障工单与编码任务的阶段进度条实时跳动 |
| `GET` | `/traces/runs/{run_id}/spans` | Dev/SRE/QA+ | 查询 AgentOps 瀑布流火焰图 Span 树（含每次阶梯压缩前后 Token 对比与 KV Cache 命中明细） |

#### 核心接口 Schema：`POST / PUT /api/v1/hub/agents`（创建或编辑修改云端 Agent）
```json
// Request
{
  "name": "收银台跨端回归测试 Agent",
  "category": "test",
  "description": "负责拉取飞书测试用例并在 Android/iOS/Web 设备池执行三模式视觉自愈回归与飞书回写",
  "model_binding": { "mode": "explicit", "primary_model_id": "mdl_01", "fallback_model_id": "mdl_02" },
  "temperature": 0.1,
  "system_prompt": "你是收银台核心链路跨端测试专家。请严格遵循 {{project_rules}} 中的测试环境规范...",
  "bound_skill_ids": ["sk_mobile_checkout", "sk_totp_login", "sk_feishu_case_writeback"],
  "bound_mcp_ids": ["mcp_mobile_edge", "mcp_playwright_edge", "mcp_feishu_hub"],
  "max_steps": 40,
  "timeout_seconds": 1800,
  "approval_policy": "inherit_mcp_tool_matrix",
  "enabled": true
}
// Response data
{
  "id": "agt_01JR2M8K9P...",
  "version": 3,
  "is_builtin": false,
  "updated_at": "2026-12-25T15:30:00Z"
}
```

---

### 3.9 个人飞书机器人与任务交互

| 方法 | 路径 | 权限与契约 |
| --- | --- | --- |
| `GET` / `PATCH` | `/account/feishu-bot` | 本人且为当前租户成员；返回绑定状态、连接类型、应用显示名、绑定版本、通知偏好与投递结果，不返回凭据。`PATCH` 仅接受通知偏好，使用绑定 ID 与配置版本组成的 `ETag` / `If-Match`，更新偏好不改变卡片绑定版本 |
| `POST` | `/account/feishu-bot/attempts` | 本人已重新验证，且租户允许该接入方式；创建短时尝试，返回 `{ attempt_id, expires_at, state, challenge }`。自建模式接收写入型连接配置，统一模式只选租户已登记连接 |
| `GET` / `POST` | `/account/feishu-bot/attempts/{id}` / `/account/feishu-bot/attempts/{id}/confirm` | 原提交人读取验证进度或确认；必须已收到可信私聊验证并检查最新权限和账号会话。换绑原子增代，撤销旧连接 |
| `DELETE` | `/account/feishu-bot` | 本人，带 `If-Match`；撤销绑定和未执行动作，不联动需求/用例集成 |
| `POST` | `/account/feishu-bot/test` | 本人已绑定；返回 `202 { delivery_id }`，`GET /account/feishu-bot` 查看状态，不在测试消息内传业务数据 |
| `POST` | `/webhooks/feishu/personal/{connection_id}` | 仅 HTTPS 回调模式使用；从服务端登记的应用连接取得验证配置，SDK 验证且应用、组织匹配后进入对应租户，按连接与事件标识去重入库。长连接模式用同一归一化入口 |
| `GET` | `/runs/me` | 分页读取本人任务（含光标和当前阶段），按当前租户、可访问项目及负责人过滤；只读投影复用各业务模块进度 |
| `GET` / `POST` | `/runs/{run_id}/interventions` / `/runs/{run_id}/interventions/{id}/resolve` | 同一业务事项供 Web 与机器人查询和处理；处理提交 `{ choice_id }`，带 `If-Match` 与 `Idempotency-Key` |

机器人动作由 `PersonalChatOpsService` 调用既有业务服务，不对外开放任意命令执行 API。动作引用绑定用户、绑定版本、任务或配置版本；身份、权限、状态不符、过期或已被其他端处理时，返回可说明原因的拒绝/已处理结果（对应 `403 CHATOPS_FORBIDDEN`、`409 INTERVENTION_CHANGED`、`410 CHATOPS_ACTION_EXPIRED`）。审计采用映射到的用户作为操作者。回调、出箱和账号安全细节见[账号与个人飞书机器人专册](./10-user-accounts-and-personal-feishu-bot.md)。

### 3.10 交付与质量

| 方法 | 路径 | 权限与契约 |
| --- | --- | --- |
| `GET` / `POST` | `/projects/{pid}/requirement-baselines` | 可读项目成员 / 有基线确认权的产品负责人；`POST` 指定飞书修订、已确认验收项及对应评审结果，要求 `If-Match` 与 `Idempotency-Key`，返回冻结基线 |
| `POST` | `/projects/{pid}/requirement-baselines/{id}/withdraw` | 基线负责人或授权发布负责人；需版本和理由。停止后续发布复核，保留历史报告 |
| `GET` / `PUT` | `/projects/{pid}/delivery-config` | 可读项目成员 / 有权限的项目发布负责人；管理环境版本、主飞书载体、CI 映射和策略版本。编辑需 `If-Match`，密钥仅使用引用且不在响应返回 |
| `GET` / `POST` | `/projects/{pid}/release-candidates` | 项目可读成员 / 可信 CI 服务身份；列表按环境、状态、负责人和分页查询。登记服务从可信 CI 核验 `repo_id`、`commit_sha`、`pipeline_id` 和 `artifacts`，绑定已评审基线及 `environment_version`、`policy_version`；幂等登记同一构建候选 |
| `GET` | `/projects/{pid}/release-candidates/{id}` | 返回候选清单、追溯、当前门禁、必测计数、失败原因、测试运行链接和独立部署状态；敏感证据继续由原资源权限控制 |
| `POST` | `/projects/{pid}/release-candidates/{id}/deployment-checks` | 有目标环境权限的可信 CI；提交 `deployment_exec_id`、实际环境版本与制品标识清单。在线核验当前 `evaluation_seq`、证据状态和候选撤销；允许时 `200 { allowed: true, evaluation_seq, check_id }`，阻塞时 `409 GATE_BLOCKED`（带原因）；制品不符 `409 CANDIDATE_MISMATCH`，读不到权威状态 `503`，均由 CI 阻断 |
| `POST` | `/webhooks/ci/{connection_id}/deployments` | 可信 CI/CD 事件，以登记连接和事件键去重；回写部署实际状态、候选、环境、制品和部署执行 ID；未知或错配事件进入对账，不能将候选标成已部署 |
| `GET` / `POST` | `/projects/{pid}/sync-operations` / `/projects/{pid}/sync-operations/{id}/retry` | 可读连接摘要的成员 / 项目集成管理者；按冲突、待核对、可重试筛选。重试复用业务键；不确定写入先回读，不盲写 |

`release_candidate_id`、活动策略和测试证据在服务层按 `tenant_id + project_id` 核对。Web 的「发起必要回归」使用已有测试接口，必须接受候选固定清单，无任意覆盖制品或必测项的参数。对账操作 ID 是服务端对项目内连接、方向、操作键的引用，不暴露凭据。详细判定见[交付质量与可靠性](./11-delivery-quality-and-reliability.md)。

---

## 四、实时流、反向隧道、WebRTC 信令与本地 MCP 协议契约

### 4.1 前端 UI `Last-Event-ID` SSE 事件帧规范 (`GET /api/v1/runs/{run_id}/events`)

服务端基于 Redis Stream 输出标准 `text/event-stream`，每帧携带精确 `id`：
```text
id: 1766628912045-0
event: thought.delta
data: {"step":3,"delta":"检测到 POST /api/v1/order/pay 返回 500，正在拉取该时间窗后端日志切片..."}

id: 1766628912410-0
event: context.epoch_compressed
data: {"step":6,"before_tokens":48200,"after_tokens":11450,"kv_cache_hit_ratio":0.862,"offloaded_uris":["tenants/t_01/.../tool_04.txt"]}

id: 1766628913100-0
event: approval.required
data: {"step":7,"policy":"critical_four_eyes","tool":"k8s_rollout_restart","args":{"namespace":"prod","deployment":"pay-core"},"blast_radius":"滚动重启 6 个 Pod","required_approvers":2,"approved_by":[]}

id: 1766628913850-0
event: test.batch_and_case_tick
data: {"test_run_id":"trun_01JQX9A2","progress_pct":69.4,"counts":{"total":1800,"passed":1216,"healed":19,"failed":14,"running":4,"feishu_written":1249},"eta_seconds":47320,"device_lane":{"device_uid":"xiaomi_14_01","temp_c":36.2,"execution_id":"exec_1249","feishu_case_id":"FTC-1249","step_index":4,"total_steps":5,"step_pct":80,"live_action":"正在校验支付成功金额断言...","elapsed_ms":15200}}
```

### 4.2 实时投屏操控与 WebRTC 信令 WSS 协议 (`WSS /ws/devices/{device_uid}/viewport?ticket=...`)

```ts
// 服务端 -> 浏览器事件 (Text JSON 帧；若走云端降级帧流，Binary 帧直接为 JPEG/H.264 字节)
export type ViewportServerEvent =
  | { type: 'stream_meta'; width: number; height: number; transport: 'webrtc_p2p' | 'cloud_relay'; privacyBlurred: boolean }
  | { type: 'webrtc_signal'; fromEdgeId: string; signal: RTCSessionDescriptionInit | RTCIceCandidateInit }
  | { type: 'ai_action'; stepIndex: number; actionType: 'tap' | 'swipe' | 'input'; point: { x: number; y: number }; endPoint?: { x: number; y: number }; thought: string; executionPath: 'cache_fast' | 'cache_healed' | 'llm_explore' | 'realtime' }
  | { type: 'control_state'; mode: 'ai_running' | 'manual_takeover' | 'idle'; controllerUserId: string | null; viewers: { id: string; name: string }[] }
  | { type: 'telemetry_tick'; cpuPct: number; memMb: number; networkAnomaly?: { method: string; url: string; status: number } };

// 浏览器 -> 服务端指令
export type ViewportClientCommand =
  | { type: 'webrtc_signal'; signal: RTCSessionDescriptionInit | RTCIceCandidateInit }
  | { type: 'interrupt_ai'; reason: 'user_double_esc' | 'manual_button' }
  | { type: 'resume_ai'; operatorNote?: string }
  | { type: 'manual_pointer'; kind: 'tap' | 'swipe'; from: { x: number; y: number }; to?: { x: number; y: number }; durationMs?: number }
  | { type: 'manual_input_text'; text: string; submit?: boolean }
  | { type: 'manual_key'; key: 'back' | 'home' | 'app_switch' | 'rotate' | 'return_to_allowed_app' }
  | { type: 'sync_clipboard'; text: string };
```

### 4.3 云端跨角色内部 Tonic gRPC 服务定义 (`proto/tunnel_relay.proto`)

```protobuf
syntax = "proto3";
package workbench.tunnel.v1;

service TunnelRelayService {
  // api-orchestrator / async-worker 向持有连接的 tunnel-gateway 下发反向 MCP 工具调用（带 call_uid 幂等键）
  rpc InvokeEdgeMcp (EdgeMcpRequest) returns (EdgeMcpResponse);
  // 下发边缘本地切帧、锁释放洗消或编解码切换控制指令
  rpc SendEdgeControl (EdgeControlCommand) returns (EdgeControlAck);
  // Realtime 实时流测试模式下订阅边缘端经 8x8 dHash 去重后的低频推理帧流
  rpc SubscribeInferenceFrames (FrameStreamQuery) returns (stream DeduplicatedFrame);
}
```

### 4.4 四大核心 MCP 工具集全量方法矩阵与统一返回信封 (`EvidenceEnvelope v3.2`)

| MCP Server | 运行位置 | 暴露的核心 Tool 清单（括号内为默认安全分级） |
| :--- | :--- | :--- |
| **`mcp-mobile`** | 本地边缘端 | `mobile_get_state` (`read_only`)、`mobile_tap` (`mutating`)、`mobile_input_text` (`mutating`)、`mobile_swipe` (`mutating`)、`mobile_press_key` (`mutating`)、`mobile_app_lifecycle` (`mutating`)、`mobile_install_package` (`mutating`)、`mobile_replay_cached_steps` (`mutating`, 批量确定性零 Token 回放)、`mobile_fetch_logs` (`read_only`) |
| **`playwright-web-mcp`** | 本地边缘端 | `web_navigate` (`mutating`, 强校验内网域名白名单)、`web_get_state` (`read_only`)、`web_click` (`mutating`)、`web_fill` (`mutating`)、`web_wait_for` (`read_only`)、`web_replay_cached_steps` (`mutating`)、`web_get_network_har` (`read_only`)、`web_get_console_logs` (`read_only`)、`web_eval_assert` (`read_only`) |
| **`mcp-dev`** | 本地边缘端 & 云端 gVisor 沙箱共用 | `repo_search_rg` (`read_only`, 强过滤 `.aiignore`)、`repo_read_file` (`read_only`, `canonicalize` 防越界)、`repo_ast_outline` (`read_only`, `tree-sitter` 符号大纲)、`repo_apply_patch_in_worktree` (`mutating_workspace`)、`repo_run_test_cmd` (`mutating_workspace`)、`repo_git_diff` (`read_only`) |
| **`sql-readonly-mcp`** | 云端排障网关 | `db_list_tables` (`read_only`)、`db_describe_table` (`read_only`)、`db_readonly_query` (`read_only`, 强制经 `sqlparser-rs` AST 单语句 `SELECT/EXPLAIN` 校验 + 自动改写 `LIMIT 500` + `5000ms` 超时) |

所有边缘测试工具统一返回轻量 `EvidenceEnvelope`（大文件均在本地经 `LocalArtifactSpooler` 并发 PUT 直传 S3）：
```json
{
  "ok": true,
  "idempotency_hit": false,
  "execution_path": "cache_fast",
  "duration_ms": 312,
  "summary_for_llm": "已命中本地缓存点击 [e14: 立即支付]，耗时 312ms；捕获 1 条 POST /api/v1/order/pay 500 异常。",
  "evidence": {
    "action_type": "click",
    "action_payload": { "ref_id": "e14", "normalized_xy": [0.52, 0.89] },
    "before_screenshot_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/e_9/steps/003_before.webp",
    "after_screenshot_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/e_9/steps/003_after.webp",
    "ui_tree_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/e_9/steps/003_ui_tree.json",
    "log_slice_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/e_9/steps/003_logs.jsonl",
    "har_slice_uri": "tenants/t_01/artifacts/test_runs/r_1/executions/e_9/steps/003_network.har.json",
    "anomalies": [
      { "source": "network", "level": "error", "detail": "POST /api/v1/order/pay -> 500 Internal Server Error" }
    ]
  }
}
```
