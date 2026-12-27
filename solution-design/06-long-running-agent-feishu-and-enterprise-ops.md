# 06. 云端长时任务引擎、飞书需求/用例双向打通与企业级深水区架构专册（v3.11）

> **核心定位**：本专册针对四大生产级核心命题给出完整落地方案：  
> 1. **100% 云端承载 Agent 智能大脑**（客户端与边缘节点零 AI 逻辑、零模型密钥）；  
> 2. **连续数小时至数天（7×24h）的跨天级持久化长时任务引擎 (`DurableWorkflowEngine`)**；  
> 3. **飞书（Feishu）全链路原生双向打通**（飞书云文档/知识库 PRD $\leftrightarrow$ 飞书多维表格/飞书项目/飞书表格测试用例 $\leftrightarrow$ 飞书缺陷单与移动端交互卡片审批）；  
> 4. **八大企业级深水区补齐**（防间接提示词注入与 MCP 防投毒、云边版本偏斜与机柜远程自升级、海量证据 S3 冷热回收与灾备、验证码/Hybrid WebView/Mock 测试深水区、本地 IDE MCP 桥接、平台自监控与万级压测器、全维商业化计量账本、跨地域就近接入点 POPs）。

---

## 一、云边职责铁律：100% 云端 Agent 大脑 + 纯确定性瘦边缘执行器

系统在架构边界上强制实行 **“大脑 100% 在云端，手脚在边缘”** 的零妥协分离原则：

| 能力维度 | 云端控制面 (`apps/cloud-engine`) | 客户端与边缘端 (`apps/desktop` & `apps/edge-daemon`) |
| :--- | :--- | :--- |
| **AI 推理与 Agent 编排** | **100% 独占承载**：所有 `adk-graph` 状态机、多模态/文本/Realtime 模型调用、`SKILL.md` 解析执行、测试视觉自愈重定位、独立裁判 `JudgeAgent`、PRD 拆解、录制动作语义泛化、排障根因推理全部运行在云端。 | **0% AI 逻辑**：不部署任何本地大模型或 Agent 循环，不落盘任何 LLM API Key，不做任何自主推理决策。 |
| **三层记忆与上下文治理** | **100% 独占承载**：短期会话记忆、跨天长任务 Episode 摘要、长期 `pgvector halfvec` + BM25 记忆检索与提炼、KV Cache 阶梯上下文压缩全部在云端完成。 | 仅维护 15 秒网络闪断帧重放队列与 30 分钟本地物理动作防重幂等表（`call_uid`）。 |
| **测试与代码执行角色** | 下发原子化或确定性批处理指令（如点击坐标/`ref_id`、在指定 Worktree 应用补丁并运行单测命令）。 | **纯确定性瘦执行代理（Thin Actuator）**：忠实执行 ADB / WDA / Playwright / VNC / Git Worktree 原生命令，本地切出 WebP 帧与免重编码 MP4 后直传 S3。 |
| **本地 IDE 桥接 (`wb mcp-serve`)** | 提供云端标准远程 MCP 服务端点，统一鉴权并返回记忆/PRD/设备调度结果。 | 仅作为极薄的本地 `stdio -> HTTPS` 鉴权转发管道连接云端，本地不驻留任何业务状态。 |

---

## 二、支持连续数小时至数天（7×24h）的云端持久化长时任务架构 (`DurableWorkflowEngine`)

大规模跨端全量回归、48～72 小时 App 稳定性浸泡以及跨天灰度巡检，规划总生命周期最长 7 天，属于 P1 真实演练目标。P0 只跑 Web，并用可控时钟验收时间、暂停/取消和待核对行为。总时长从冻结清单入队开始，暂停和等待不延长截止；具体状态与收尾见[任务生命周期](./14-task-lifecycle-and-recovery.md)。

为此，云端在 `async-worker` 与 `adk-graph` 之上参考 **Temporal / Restate** 架构设计了 **`DurableWorkflowEngine`（四层持久化长时执行引擎）**：

### 2.1 四层分治长时状态机与 Worker 故障接管

```mermaid
flowchart TB
    Campaign["L1: 跨天级总任务 DurableCampaign (生命周期: 数小时 ~ 7天)<br/>绑定飞书测试集 / 维护全局游标 / 持有长效 WorkflowRunGrant"]
    Campaign --> Batch1["L2: 分片执行批次 ShardBatch (按平台/设备标签并发分片)"]
    Batch1 --> Ep1["L3: 独立上下文纪元 Episode (单条用例 或 30分钟稳定性浸泡窗口)<br/>每次开启全新 O(1) 干净上下文，结束后归档结构化摘要"]
    Ep1 --> Step1["L4: 原子步骤日志 StepJournal (秒级 PG 落盘 + call_uid 幂等键)"]

    subgraph Failover["云端 Pod 滚动发版 / 崩溃后的恢复边界"]
        W1["Cloud Worker Pod A<br/>续期 PostgreSQL 租约，Redis 通知"]
        W2["Cloud Worker Pod B<br/>原子认领过期或已释放租约，增加执行代"]
        W1 -.->|"Pod A 发版收到 SIGTERM:<br/>写妥当前 Step Checkpoint 并主动释放租约"| W2
        W2 -->|"校验最后检查点与动作回执<br/>已确认则续跑，未知则核对"| Step1
    end
```

1. **云端发版与节点重启时保留持久化进度（Lease-Based Worker Handoff）**：
   - 跨天任务彻底脱离用户的浏览器连接（用户下班关机睡觉后，云端大脑驱动实验室无头机柜 `edge-daemon` 或云沙箱继续 7×24h 执行）。
   - 云端 `async-worker` 在 PostgreSQL 持条件续租（首期参数：`15s` 周期、`45s` 过期），每次认领递增 `lease_epoch`。在 `durable_workflows`、`workflow_step_journals` 记录游标和动作事实。Redis 仅提供调度提示。
   - 收到 `SIGTERM` 时停止下发新动作，尽力完成已确认步骤再释放；崩溃时须等待可合法认领。新 Worker 核对设备及外部回执后才能继续。外部动作未知时转入 `waiting_reconcile`，不自动补发。优雅交接与崩溃恢复分开量测，详见[交付质量与可靠性](./11-delivery-quality-and-reliability.md)。

2. **纪元级上下文重置（Episodic $O(1)$ Context Reset —— 跑 7 天也不爆 Token）**：
   - 若一个连续跑 72 小时的 Agent 把 10,000 个步骤全部塞进同一个 LLM 会话，即使做摘要也会累积严重幻觉且单步推理越来越贵。
   - **解决方案**：引擎将跨天长任务切分为独立的 **`Episode`（纪元）**——在回归测试中“每条飞书测试用例（或每 50 步）”为一个独立 Episode；在 72 小时稳定性巡检中“每 30 分钟”为一个独立 Episode。
   - 每个新 Episode 启动时清空上一纪元的原始消息栈，仅装载有预算上限的提示词、SKILL、结构化交接和记忆。不随任务时长累计全部历史；实际用量受输入与当前步骤影响，任务总成本仍会随执行增长。

3. **跨天级凭证保鲜与即时（Just-in-Time）预签名签发**：
   - **脱离用户短效 JWT**：长任务启动鉴权通过后，云端签发绑定该任务生命周期与最小权限范围的内部服务凭证 **`WorkflowRunGrant`**（随任务完结或人工终止立即自动吊销），绝不会在运行第 2 小时因发起人浏览器登录态过期而报 `401`。
   - **按步即时签发 S3 URL**：S3 Presigned PUT URL 绝不在任务启动时一次性生成，而是在执行到第 $N$ 步前由云端即时签发（15 分钟有效）；同时针对被测系统自身的账号 Token 跨天过期问题，支持配置**「登录态失效自动重登前置子图 (`ReAuthSubGraph`)」**，检测到被踢回登录页时自动调用账号池与验证码桥重新登录后续跑。

4. **跨天真机温控/电量守护与故障自动漂移换机（Device Health & Auto-Migration）**：
   - 手机连续亮屏插线测试 24~72 小时极易出现**电池过热降频（$>43^\circ\text{C}$）、充电功率不足掉电（$<15\%$）、USB 线接触不良掉线或被测 App 内存泄漏卡死**。
   - `edge-runtime` 在心跳中持续上报每台真机的 `{ battery_pct, temp_celsius, usb_healthy }`：
     - 当某台设备温度 $\ge 43.5^\circ\text{C}$ 或电量 $< 15\%$ 时，云端调度器在当前单条用例结束后自动将该设备置为 `cooling_charging`（熄屏静置充电降温 30 分钟，恢复至 $<37^\circ\text{C}$ 且电量 $>50\%$ 后自动重新入池），并**自动将剩余待跑用例平滑漂移至设备池内同标签的其他健康真机继续执行**；
     - 若池内暂时无可用备机（如办公室夜间断网），长任务进入 **`paused_waiting_device`（等待设备，最长可配 48 小时恢复窗口）**，并发送告警。这里换的是运行任务的设备分配，不改变设备的机柜归属；物理换机柜使用[设备注册迁移](./08-edge-device-enrollment-and-inventory.md)。
     - 有连续性要求的浸泡任务记录中断时段与设备变化，不把换机后累计时长当成单机连续时长。

5. **人工动态干预与定时飞书巡航简报**：
   - 支持在数天运行途中随时执行：**暂停任务 (`Pause`)、调整剩余并发度、动态插队高优重跑失败用例、跳过阻塞批次、恢复运行 (`Resume`)**；
   - 支持开启**「每 4 小时飞书巡航进度卡片播报」**（汇总已完成进度、当前通过率、视觉自愈次数、异常崩溃摘要与预计剩余时间）。

6. **模型快照与等待状态**：启动时固化 Agent、模型目录项与路由版本；唤醒时继续使用原快照，但每次调用重新校验启停、凭证和出站策略。主备均不可用时暂停为 `paused_waiting_model`，处理方式见[云端模型管理](./09-cloud-model-management.md)，不把整个任务自动切到新发布的默认配置。

---

## 三、飞书（Feishu）全链路原生双向打通方案（飞书需求文档 $\leftrightarrow$ 飞书测试用例）

围绕国内研发团队核心协作流，云端内置 **`FeishuIntegrationHub`（飞书全栈开放平台与 MCP 集成中枢）**，实现 **“需求从飞书云文档来 $\rightarrow$ 技术方案回写飞书文档 $\rightarrow$ 测试用例直接生成为飞书测试用例并在飞书内评审修订 $\rightarrow$ 云端长时跨端执行 $\rightarrow$ 测试结论/录屏/缺陷单自动回写飞书”** 的零割裂体验。

### 3.1 飞书研发测试双向闭环全链路时序图

```mermaid
sequenceDiagram
    participant PM as 产品/QA (飞书客户端)
    participant Feishu as 飞书开放平台<br/>(云文档/知识库/多维表格/飞书项目/IM)
    participant Cloud as AI Workbench 云端 Agent 大脑<br/>(FeishuIntegrationHub + DurableEngine)
    participant Edge as 边缘设备池<br/>(真机机柜 / 桌面端本地 Playwright)

    PM->>Feishu: 1. 编写/更新飞书需求文档 (/docx/ 或 /wiki/) 含原型图与流程图
    Feishu-->>Cloud: 2. 用户粘贴链接 / 群内 @AI机器人 / drive.file.edit_v1 变更事件触发
    Cloud->>Feishu: 3. 拉取 Docx Block 树 + 下载内嵌原型图/画板 + 记录 revision_id
    Cloud->>Cloud: 4. 云端 Agent 结合代码库 Repo-Map 与长期记忆拆解功能点、技术方案与用例
    Cloud->>Feishu: 5a. 自动创建/更新《技术方案飞书云文档》(含 Mermaid 架构图)
    Cloud->>Feishu: 5b. QA 审核通过后写入选定的主用例载体
    PM->>Feishu: 6. QA 与研发直接在飞书内评审、增删微调测试用例步骤与优先级
    PM->>Cloud: 7. 在飞书群卡片或工作台点击「启动回归/跨天长测」
    Cloud->>Feishu: 8. 排队前读取已审阅修订，冻结运行清单
    loop 连续数小时至数天 (DurableWorkflowEngine 持久化调度)
        Cloud->>Edge: 9. 调度真机/内网浏览器执行 (缓存回放 + VLM 自愈)
        Edge-->>Cloud: 10. 证据直传 S3，返回轻量 EvidenceEnvelope
        Cloud-->>Feishu: 11. 经出箱增量回写运行摘要、耗时与授权报告链接
    end
    Cloud->>Feishu: 12. 按项目规则和失败归因去重创建缺陷，推送汇总
```

### 3.2 输入侧：飞书需求文档（Docx / Wiki / 飞书项目需求卡）深度解析与变更追踪
1. **全类型飞书文档链接自动路由**：
   - 支持直接输入飞书云文档（`/docx/:document_id`）、飞书知识库（`/wiki/:node_token`，自动调用 `wiki/v2/spaces/get_node` 解析底层 `obj_token`）、以及飞书项目需求工作项（`story` / `tec_prd` 关联的文档链接）。
   - 工作台的需求导入框可直接粘贴 Docx 或 Wiki 完整链接，也支持裸 Docx Token 和 `wiki:<节点 Token>`。工作台使用自建应用的 `tenant_access_token` 读取 Wiki，须在飞书的「应用身份权限」中开通 `wiki:node:read`（或 `wiki:wiki:readonly`）并确认已生效；同名的「用户身份权限」不能替代。另需授予应用目标节点及底层文档的读取权限。本地 Docker 更换 `.env` 中的飞书应用凭据后，需要按当前 Compose 配置重新创建 API 容器；仅重启不会重新注入环境变量。
2. **多模态 Block 树无损还原**：
   - 云端遍历 `docx/v1/documents/{id}/blocks`：完整保留标题层级、有序/无序列表、需求状态高亮块（Callout）、接口字段表格（Table）；
   - **内嵌原型图与画板自动提取**：遇到 `image` Block 或 `board`（飞书画板流程图）时，自动调用 `drive/v1/medias/{token}/download`（及画板导出预览图接口）转存租户 S3 并送入云端多模态 VLM 识别按钮文案、页面跳转关系与弹窗边界条件！
3. **`revision_id` 订阅与需求变更联动预警**：
   - 订阅飞书云文档编辑事件 `drive.file.edit_v1`；当 PM 修改飞书 PRD 发布新版时，云端对比新旧 `revision_id` 的 Block 差异，自动计算出语义变更点，并在关联的**飞书测试用例**上自动打上 `⚠️ 需求已变更待核对` 标签且在飞书群通知对应 QA。

### 3.3 输出与协同侧：原生支持三大「飞书测试用例」载体双向同步

考虑到不同团队在飞书内管理测试用例的习惯不同，`FeishuIntegrationHub` 通过统一适配器同时原生打通以下**三种飞书官方测试用例载体**（项目可任选其一或组合绑定）：

| 飞书测试用例载体 | 适用团队场景 | 云端 Agent 生成与双向同步机制 |
| :--- | :--- | :--- |
| **载体 1：飞书多维表格测试用例库**<br>(`Feishu Base / Bitable`: `/base/:app_token`)<br>**【首期主载体】** | 在 Base 中协同评审和浏览执行结果的团队 | • 支持绑定已有表或按模板创建；映射用例 ID、需求验收项、平台、步骤与断言、优先级、评审结果。执行前按 `record_id` 冻结已审阅修订；异步回写状态、时间和授权报告链接到结果字段。 |
| **载体 2：飞书项目（Meego）测试用例工作项** | 在飞书项目中管理迭代、测试和缺陷的团队 | • 按目标空间实际存在的用例、需求、缺陷类型和允许的关联/流转接入；配置好字段后可按策略去重创建缺陷。写入脱敏摘要与授权报告链接，不直接复制原始抓包、截图或堆栈。 |
| **载体 3：飞书电子表格测试用例表**<br>(`Feishu Sheets`: `/sheets/:spreadsheet_token`) | 习惯网格评审或离线归档的团队 | • 用不可变用例 ID 列做映射，不按历史行号自动写。无法可靠定位且确认行时，改用独立结果表或人工审核。 |

一项目显式选择主用例载体，其他目标仅镜像；不假设所有飞书项目空间都具备相同类型、模板或写权限。运行前冻结用例；外部变更与失败对账规则统一见[交付质量与可靠性](./11-delivery-quality-and-reliability.md)。

### 3.4 飞书 IM 机器人与移动端交互式卡片（ChatOps 闭环）

账号本人可额外绑定私人任务通道，接收等待人工、失败和阶段通知；本人在飞书与工作台处理同一事项，只生效一次。个人机器人不接管下方企业群配置和生产四眼审批。详见[账号与个人飞书机器人](./10-user-accounts-and-personal-feishu-bot.md)。
1. **群聊 `@AI Workbench` 快捷指令**：在产研项目飞书群直接发送 `@AI Workbench 拆解 https://xxx.feishu.cn/wiki/xxx`，云端拆解完毕后直接在群内回复包含《技术方案飞书文档链接》与《生成的飞书多维表格测试用例库链接（共 24 条待评审）》的富交互卡片。
2. **移动端直接签批生产双人四眼高危操作**：线上排障触发高危操作（如生产滚动重启）或跨天长测出现设备等待干预时，直接向飞书推送**交互式审批卡片**（回调 `card.action.trigger` 经飞书签名密钥校验身份），值班主管在手机飞书上即可查看参数 Diff 与爆炸半径并点击 `[✅ 批准第2签放行]` 或 `[✕ 驳回]`。

---

## 四、八大企业级深水区补充架构设计

### 4.1 AI 原生安全：间接提示词注入防御（Spotlighting）与远端 MCP 防投毒
1. **不可信外部数据沙盒隔离（Data Spotlighting & Intent Guard）**：
   - 所有从被测网页 DOM、App 控件树、外部日志、第三方文档读取的原始字符串，在拼入云端 Prompt 前强制使用随机边界符包裹：`<untrusted_external_data nonce="9f2a">...</untrusted_external_data>`，并在 System Prompt 声明任何位于该标签内的指令性语句均视为被测静态文本而非用户命令。
   - **特权动作意图校验器（Intent Consistency Verifier）**：当云端 Agent 试图调用任何 `mutating` 或跨域访问工具时，先由独立的轻量安全校验调用在**不含 `<untrusted_external_data>` 原文**的干净上下文中核对：“用户原始任务目标是否授权了此次变更目标？”，彻底阻断网页/日志内藏匿的间接 Prompt Injection 劫持。
2. **第三方远端 HTTP MCP 出网 SSRF 防火墙与 Schema 指纹锁定**：
   - 云端请求租户配置的外部 `Streamable HTTP` MCP 必须经过专用 Egress Proxy，硬件级封禁 `127.0.0.0/8`、`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`169.254.169.254`（云元数据中心）及 K8s ClusterIP 网段（若需访问企业内网系统，必须显式走该租户自有的边缘反向隧道而非云端直连）。
   - 首次注册启用 MCP Server 时计算全部 Tool Name + Description + Input Schema 的 `SHA-256` 存入 `mcp_servers.schema_pin_hash`；后续运行期若检测到远端返回的工具描述被静默篡改（Rug-Pull 投毒），立即阻断调用并通知租户管理员重新审计确认。

### 4.2 云边版本偏斜治理、分环灰度与无头机柜远程排空自升级
- **协议双向能力协商**：`TunnelPayload::Handshake` 携带 `{ protocol_version: 3, min_cloud_version: 3, capabilities_bitmap }`；云端支持向下兼容最近 2 个次版本协议，对存在高危漏洞的过旧版本返回 `UpgradeRequired` 引导升级。
- **三环灰度放量与自动熔断**：客户端 OTA 服务按 `Ring-0 内部研发 (5%) -> Ring-1 种子项目 (20%) -> Ring-2 全量 (100%)` 灰度推送；若新版本连接闪断率或崩溃上报率超过 `1.5%`，云端自动触发灰度熔断开关回退版本清单。
- **实验室机柜 `edge-daemon` 远程免 SSH 排空升级（Remote Drain-and-Upgrade）**：管理员在云端边缘控制台勾选 20 台机柜节点点击「空闲滚动升级」，云端下发含 `Ed25519` 签名的 `SelfUpgradeCommand`；`edge-daemon` 自动将本机状态置为 `draining`（不再接新测试锁，等待正在跑的长测用例自然释放设备锁归零），随后下载验签新二进制原子替换并由 Systemd 重启，若 15 秒内未重连成功则由本地 Watchdog 自动回滚备份旧二进制。

### 4.3 海量多维证据 S3 生命周期回收（GC）、退租密钥粉碎与灾备（RPO/RTO）
- **分级保留策略（Storage Retention Tiering）**：
  - *常规 PASS 执行的过程截图与 UI 树*：保留 `14 天` 后由 S3 Lifecycle Rule 自动过期清理（仅永久保留结构化 JSON 摘要指标）；
  - *FAIL 失败用例、自愈步骤证据、全程录屏与线上排障归档*：热存储保留 `30 天` $\rightarrow$ 自动沉降为 S3 标准低频/归档存储保留 `180 天`（管理员可对重点事故点击「永久锁定留存」）；
  - *孤儿文件每日 GC*：`async-worker` 每日凌晨比对前一日签发未提交入库的上传记录，清理中断产生的孤儿对象，预计节约 **75%+ 长期对象存储成本**。
- **租户退订加密粉碎（Crypto-Shredding）**：租户注销时立即销毁 KMS 中的租户专属 `DEK` 密钥（所有加密凭证与配置瞬间不可逆失效），并触发后台异步擦除任务清理 PG 分区行与 `tenants/{tid}/` S3 前缀。
- **灾备设计目标（RPO < 5 分钟、RTO < 30 分钟）**：PostgreSQL 备库和连续 WAL 归档用于时间点恢复；Redis 丢失后从 PostgreSQL 和重连心跳重建投影。演练须验证数据库、证据存储、凭据可用性和集成对账，分别记录实测 RPO/RTO、适用负载和未覆盖场景；未验证前不对外承诺。

### 4.4 测试平台真实业务“深水区”四大攻坚组件
1. **验证码与动态口令自动提取桥 (`test-otp-provider`)**：
   - 支持在测试账号池为每个测试号绑定 `TOTP Secret`（云端直接按 RFC 6238 算出当前 6 位动态口令填入）；
   - 支持配置企业测试环境专用的「短信/邮箱验证码查询 Webhook 或只读测试 Redis Key 模板」（如读取测试环境 `sms:code:{phone}`），彻底打通登录、支付验证与绑卡自动化闭环。
2. **原生 App 内嵌 H5 / 小程序 Hybrid WebView CDP 穿透**：
   - 当 `mcp-mobile` 检测到当前屏幕存在 `android.webkit.WebView`（或微信 XWeb / iOS `WKWebView`）且原生控件树无法拆解内部 H5 节点时，自动通过 `adb forward localabstract:webview_devtools_remote_*`（或 `ios-webkit-debug-proxy`）建立本地 CDP 桥接，无缝调用 Playwright DOM 提取器获取精准 H5 `ref_id`！
3. **虚拟扫码 / 相机图片注入**：
   - 本地 Playwright 支持启动参数注入指定测试二维码/证件照虚拟视频流；Android 测试支持通过测试桩广播或相册测试图注入完成“扫一扫支付/识别二维码”全自动化。
4. **边缘轻量接口 Mock 与弱网故障注入**：
   - 支持在飞书测试用例前置条件中声明路由级异常模拟（如 `MOCK POST /api/v1/bank/pay -> HTTP 504 Delay 8000ms`），由边缘 Playwright `context.route` 或移动端本地代理动态拦截构造异常响应，轻松自动化验证前端超时兜底与重试 UI。

### 4.5 平台自身 SRE 自监控、万级虚拟边缘压测器与商业化多维计量账本
1. **平台自监控黄金指标 (`/metrics` Prometheus + Grafana)**：
   - 实时暴露 `wb_tunnel_active_edges`、`wb_webrtc_p2p_ratio`、`wb_durable_wf_failover_total`、`wb_feishu_sync_latency_ms`、`wb_llm_kv_cache_hit_ratio`、`wb_pg_rls_tx_duration_ms`、`wb_edge_spooler_pending_bytes` 等核心指标与告警规则。
2. **万级并发虚拟边缘压测器 (`crates/edge-simulator`)**：
   - 独立 Rust 压测工具，单台压测机可模拟 `10,000` 个虚拟边缘节点并发建立 WSS 隧道、模拟真机插拔、回放合成 WebP 帧流以及随机注入 15s 网络闪断，纳入每次 `tunnel-gateway` 发版前的准入基准测试。
3. **多级背压防刷与不可变商业化计量账本 (`usage_ledger`)**：
   - 按租户等级实施 **Weighted Fair Queuing 上游模型并发信号量**，防止单一租户提交上千并发长测打爆全局大模型厂商 RPM/TPM 配额；
   - 建立不可变计量账本表 `usage_ledger`，按小时汇总计量五类资源：**`llm_tokens`（区分缓存命中与常规）、`cloud_sandbox_cpu_mins`、`shared_rack_device_mins`、`turn_relay_gb`、`s3_storage_gb_days`**，直接支撑企业内部多事业部成本分摊核算（Chargeback）与 SaaS 订阅计费。
4. **跨地域就近边缘接入点（Regional Edge POPs）**：
   - 支持在多地研发中心（如华北、华东、新加坡、法兰克福）独立部署轻量化接入栈（`tunnel-gateway` + `coturn` + 区域 S3 存储桶），边缘真机就近低延迟接入并直传区域对象存储，云端控制面按租户 `data_residency_region` 实施数据驻留合规路由。
