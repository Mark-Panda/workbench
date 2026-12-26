# 04. 系统总体技术架构与核心引擎实施方案（v3.12）

> **定位**：定义 AI Workbench **100% 云端 Agent 大脑 + 瘦边缘确定性执行器**总体架构、跨天级持久化长时执行机制、飞书双向集成中枢以及核心技术引擎底层契约。  
> **配套阅读**：前端界面布局见 [02-frontend-ui-and-layout-design.md](./02-frontend-ui-and-layout-design.md)，后端 API 与协议报文见 [03-backend-services-and-api-spec.md](./03-backend-services-and-api-spec.md)，数据库与部署见 [05](./05-database-ddl-storage-and-deployment.md)，专题见[长时任务与飞书](./06-long-running-agent-feishu-and-enterprise-ops.md)、[边缘设备库存](./08-edge-device-enrollment-and-inventory.md)、[云端模型管理](./09-cloud-model-management.md)与[个人账号和飞书机器人](./10-user-accounts-and-personal-feishu-bot.md)。

---

## 一、云边端全景分层架构与八大设计原则

### 1.1 八大核心架构原则
1. **100% 云端 Agent 大脑 + 零 AI 瘦边缘执行器**：全部 AI 推理、Agent 状态机编排、视觉自愈、记忆检索与独立裁判 100% 运行在云端；桌面端与机柜边缘端**零本地模型、零 API 密钥、零自主 AI 决策**，仅做确定性硬件/文件指令执行与媒体直传。
2. **同构 UI 与跨端边缘内核双层复用**：`packages/workbench-ui` 实现远端 Web 与 Tauri v2 桌面端 100% 业务界面复用；`crates/edge-runtime` 实现桌面客户端与实验室机柜无头守护进程 `apps/edge-daemon` 100% 边缘能力复用。
3. **跨天长时持久化执行 (`DurableWorkflowEngine`)**：以 PostgreSQL 游标、执行代与动作日志管理恢复，最高 7 天是 P1 验收目标。Redis 负责提示与加速；外部结果未知时暂停核对；可以在用例边界换机，但不把中断的连续浸泡记录为通过。排队、到期和收尾以[任务生命周期](./14-task-lifecycle-and-recovery.md)为准。
4. **飞书研发生态原生双向闭环 (`FeishuIntegrationHub`)**：原生打通飞书云文档/知识库 PRD 解析（含画板与原型图 VLM 识别 + `revision_id` 变更订阅）与三大飞书测试用例载体（飞书多维表格 Base / 飞书项目 Meego / 飞书表格）双向同步及移动端卡片四眼直批。
2. **控制面、媒体面、存储面三轨彻底分离**：
   - *控制面*：出站 WSS 反向隧道传轻量 JSON-RPC 控制信令与语义摘要；库存全量对账走同一通道的有界分片，禁止夹带媒体数据；
   - *媒体面*：人工接管与远程真机借用优先走 **WebRTC ICE 同办公网 UDP P2P 60fps 直连（云端零带宽、<35ms）**，跨网回退独立 `coturn/SFU`，严禁二进制视频帧走 Redis Pub/Sub；
   - *存储面*：边缘本地切出高清 WebP 关键帧并免重编码直接封装 H.264 为 `video.mp4`，经短期 **S3 Presigned PUT URL** 并发直传，云端彻底零 FFmpeg 转码负载。
3. **云端单二进制三角色物理隔离部署**：`apps/cloud-engine` 按 `--role` 拆分为 `tunnel-gateway`（有状态长连接）、`api-orchestrator`（高频发版 AI 编排）与 `async-worker`（后台队列消费）。分角色发版将影响限制在对应职责内；滚动升级与故障时的连接中断和任务恢复按场景量测，不承诺零闪断。
4. **闭包短事务强制 RLS 多租户隔离**：PostgreSQL 开启 `FORCE ROW LEVEL SECURITY` 配合 PgBouncer 事务级连接池；通过 `run_in_tenant_tx` 闭包从编译期禁止跨 LLM/MCP 网络 `.await` 占用数据库连接。
5. **KV Cache 友好型阶梯上下文压缩**：L1 大载荷外置对象存储；L2/L3/L4 采用 **Append-Only 前缀保护 + 阶梯水位（Compaction Epoch）批量压缩**，按模型和任务样本测量缓存命中率，不把目标当作固定保证。
6. **AI 探索缓存自愈与动作级恢复**：首次探索沉淀 `CachedActionStep`，常规回归走确定性回放，定位失效才唤起云端 VLM。`call_uid` 用于关联意图与回执，只有可证实安全的动作才允许重放。
7. **纵深安全与共享真机隐私围栏**：数据库排障经 `sqlparser-rs` AST 只读铁笼校验；公网模型出口经 PII/高熵密钥脱敏；共享真机切出白名单包名 `<200ms` 自动高斯模糊打码并禁触控；本地代码默认隔离在独立 `git worktree`。
8. **跨端任务交互复用同一授权**：身份服务建立个人账号与会话，个人飞书通道将可信飞书身份映射到 Workbench 用户。`api-orchestrator` 用同一任务/业务服务验权，`async-worker` 消费通知出箱与确认动作。飞书收发不依赖桌面在线，不授予工作流服务身份。

**交付质量边界**：`api-orchestrator` 管理需求基线、候选、门禁及 CI 实时复核；`async-worker` 消费稳定业务键的同步任务、对账和刷新证据投影；`tunnel-gateway` 仍只传输边缘指令与回执。不增加独立部署角色，也不接管 CI 发布和回滚。权威清单与状态保存在 PostgreSQL 和受控对象存储。详见[交付质量与可靠性](./11-delivery-quality-and-reliability.md)。

**用户授权边界**：统一授权组件由 API、Worker、流网关和飞书入口复用。数据库 RLS 保住租户边界，查询侧按主体、参与项目、动作、资源归属和字段权限约束列表、检索与汇总；共享缓存或搜索索引不是授权来源。用户任务只用最小的用户委托权限，服务身份单独授予且不代理任意用户。权限撤销由权威数据与授权版本传播到订阅、媒体发送端和任务控制器；旧 JWT、缓存或旧卡片不延长授权。详见[用户级权限与数据可见性](./12-user-level-authorization.md)。

### 1.2 云边端全景分层架构图

```mermaid
flowchart TB
    subgraph Clients["同构客户端与机柜边缘层"]
        WebUI["远端 Web 工作台 (apps/web)<br/>React 19 + WebPlatformAdapter"]
        subgraph Desktop["完整桌面端 (apps/desktop, Tauri v2)"]
            DeskUI["共享 workbench-ui + 本机边缘控制台<br/>TauriPlatformAdapter / 系统托盘"]
            NativeSec["OS Keychain + 防休眠锁 + Ed25519 OTA"]
            EdgeGUI["内嵌 crates/edge-runtime"]
            DeskUI <-->|"Tauri IPC"| EdgeGUI
            EdgeGUI <--> NativeSec
        end
        RackDaemon["机柜无头守护进程 (apps/edge-daemon)<br/>复用 crates/edge-runtime (单机挂载 32+ 真机)"]
        
        subgraph EdgeExec["边缘本地执行与媒体处理层"]
            McpMatrix["mcp-mobile (ADB/scrcpy/u2/WDA)<br/>playwright-web-mcp (内网域名白名单)<br/>mcp-vm & mcp-dev (Git Worktree 隔离)"]
            PrivacyMedia["8x8 dHash 去重 / 本地 FrameRingBuffer 切 WebP<br/>免重编码 H.264->MP4 / 包名越界 32px 高斯模糊"]
            LocalSQLite["SQLite LocalArtifactSpooler (断网续签补传)<br/>+ 30min call_uid 本地幂等表"]
        end
        EdgeGUI <--> EdgeExec
        RackDaemon <--> EdgeExec
    end

    subgraph Cloud["云端三角色控制面集群 (apps/cloud-engine)"]
        TGW["角色1: tunnel-gateway<br/>万级 Edge WSS 连接池 / seq_id 15s 重放<br/>WebRTC 信令桥 / Tonic gRPC 服务端"]
        subgraph ApiOrch["角色2: api-orchestrator"]
            RestSse["三轨鉴权网关 & Last-Event-ID SSE"]
            AdkCore["adk-graph 工作流 / RunBudgetGuard<br/>四眼高危审批 / call_uid 幂等 Outbox"]
            EpochComp["KV Cache 阶梯上下文压缩器<br/>(L1 即时外置 + Epoch L2/L3/L4)"]
            MemRrf["混合记忆检索 (halfvec + BM25 RRF)"]
        end
        subgraph Workers["角色3: async-worker (跨天长时持久化执行层)"]
            DurableWF["DurableWorkflowEngine（跨天长测）<br/>PG 执行代与动作账本 / Episode 上下文上限<br/>设备保护 / 用例边界换机"]
            FeishuHub["FeishuIntegrationHub (飞书双向中枢)<br/>飞书Docx/Wiki PRD <-> 飞书多维表格/飞书项目用例<br/>执行结果回写 / 自动建飞书缺陷卡 / 群卡片审批"]
            AlertRepo["告警 60s 只读预排障 & 增量 Repo-Map & Judge"]
        end
        LlmGW["100% 云端模型与隐私网关 (crates/llm-gateway)<br/>公网 BYOK / 云 VPC 私有 vLLM / PII 脱敏 / Spotlighting 防注入"]
        GVisor["云端 gVisor 预热代码沙箱池<br/>出网白名单 / 前端端口预览反代 / GitLab MR"]
        TurnSfu["独立 coturn / SFU 媒体中继"]

        TGW <-->|"Tonic gRPC Stream"| ApiOrch
        TGW <-->|"Tonic gRPC Stream"| Workers
        ApiOrch <--> LlmGW
        ApiOrch <--> GVisor
        Workers <--> LlmGW
    end

    subgraph Data["多租户强隔离存储层"]
        PG[("PgBouncer + PostgreSQL 16<br/>FORCE RLS / halfvec + tsvector<br/>月度时间分区表")]
        Redis[("Redis 7 Cluster (t:{tid}:*)<br/>设备锁 / 队列 / UI事件 Stream / 幂等表")]
        S3[("S3 / MinIO / OSS<br/>tenants/{tid}/artifacts/...")]
    end

    WebUI <-->|"HTTPS / Last-Event-ID SSE"| RestSse
    DeskUI <-->|"HTTPS / Last-Event-ID SSE"| RestSse
    WebUI <==>|"同办公网 WebRTC UDP P2P 60fps (<35ms)"| EdgeGUI
    WebUI -.->|"跨网降级"| TurnSfu
    TurnSfu -.-> EdgeGUI
    EdgeGUI ==>|"出站 WSS 信令"| TGW
    RackDaemon ==>|"出站 WSS 信令"| TGW
    LocalSQLite -.->|"Presigned PUT 直传 WebP/MP4/HAR"| S3
    Cloud <--> PG
    Cloud <--> Redis
    Cloud <--> S3
```

---

## 二、Monorepo 工程结构与同构平台桥接

### 2.1 混合 Workspace 工程目录树
```text
ai-workbench/
├── Cargo.toml                         # Rust Workspace 根配置
├── pnpm-workspace.yaml                # 前端与 Playwright MCP 工作区
├── docker-compose.yml                 # 本地依赖按需启动：PG16(pgvector)、PgBouncer、Redis、MinIO（持久卷）、coturn
├── packages/
│   └── workbench-ui/                  # Web 与 Tauri Desktop 100% 共享 React 19 业务界面包
│       └── src/
│           ├── platform/              # PlatformAdapter 接口定义与 Context 注入
│           ├── shell/                 # 全局顶栏、Cmd+K 命令框、待审抽屉、状态栏
│           ├── features/              # 概览、治理、边缘、PRD、测试、排障、开发、技能记忆、Trace
│           └── lib/                   # Last-Event-ID SSE 客户端、WebRTC+WebCodecs 画布引擎
├── apps/
│   ├── web/                           # 远端 Web 部署薄壳（注入 WebPlatformAdapter）
│   ├── desktop/                       # Tauri v2 完整桌面端（注入 TauriPlatformAdapter + 系统托盘）
│   ├── edge-daemon/                   # 无头边缘守护进程 CLI（面向实验室 Linux/Mac 真机机柜）
│   └── cloud-engine/                  # 云端单二进制三角色服务 (--role=tunnel-gateway|api-orchestrator|async-worker)
├── crates/
│   ├── shared-protocol/               # TunnelPacket、EvidenceEnvelope、CachedActionStep、gRPC Proto
│   ├── edge-runtime/                  # 共享边缘内核：隧道重连、硬件发现、本地切帧/MP4、隐私模糊、Spooler
│   ├── llm-gateway/                   # 云端多模型路由、BYOK 解密、云 VPC 私有端点、出站脱敏与计量
│   ├── security-guard/                # sqlparser-rs AST 只读校验、KMS 信封加密、路径防逃逸校验
│   ├── mcp-mobile/                    # Android (ADB/scrcpy/u2) & iOS (usbmuxd/WDA/devicectl) MCP
│   └── mcp-dev/                       # ripgrep + tree-sitter + git2 (Worktree 隔离 + .aiignore)，云边共用
├── mcp-servers/
│   └── playwright-web-mcp/            # 本地 PC Web 自动化、StorageState 注入、内网域名白名单与 HAR 切片
├── skills/                            # 官方内置标准化 SKILL.md 技能模板库
└── migrations/                        # PostgreSQL 16 完整多租户迁移脚本
```

云端角色在开发阶段可在本机运行、按模块联调；这里的「云端」指服务职责，不要求先部署远程环境。对象存储默认使用本机 Docker MinIO，数据写入命名卷。启动范围及存储地址见[数据库与部署专册](./05-database-ddl-storage-and-deployment.md)。

### 2.2 同构平台适配层接口契约 (`PlatformAdapter`)
业务 UI 组件严禁直接引用 `@tauri-apps/api`，全部通过 `usePlatformAdapter()` 调用平台能力：
```ts
export interface DevicePrivacyHygienePolicy {
  allowedBundleIds: string[];       // 越出白名单立即在边缘端 32px 高斯模糊并阻断触控
  blurOnEscape: boolean;
  clearClipboardOnRelease: boolean;
  forceStopAppOnRelease: boolean;
  clearAppDataOnRelease: boolean;
}

export interface PlatformAdapter {
  readonly runtimeType: 'web' | 'desktop';
  readonly supportsLocalEdge: boolean;
  auth: {
    getAccessToken(): Promise<string | null>;
    setAccessToken(token: string | null): Promise<void>;
    getEdgeAgentToken(): Promise<string | null>;
    setEdgeAgentToken(token: string | null): Promise<void>;
  };
  system: {
    notify(opts: { title: string; body: string; urgent?: boolean; onClickRoute?: string }): Promise<void>;
    openExternalUrl(url: string): Promise<void>;
  };
  localEdge?: {
    subscribeTunnelMetrics(cb: (m: TunnelRuntimeMetrics) => void): () => void;
    subscribeLocalDevices(cb: (devices: LocalDeviceSummary[]) => void): () => void;
    setDeviceSchedulePolicy(uid: string, allow: boolean, scope: 'owner_only' | 'project' | 'tenant', privacy?: DevicePrivacyHygienePolicy): Promise<void>;
    forceRevokeLocalExecution(uid: string, reason: string): Promise<void>;
    pickAndAuthorizeCodeDirectory(mode: 'git_worktree' | 'snapshot' | 'read_only'): Promise<string | null>;
    runEnvironmentDoctor(): Promise<DependencyHealthItem[]>;
    bootstrapDependency(id: string, onProgress: (pct: number) => void): Promise<void>;
    setPreventHostSleep(enabled: boolean): Promise<void>;
    checkAndApplyAppUpdate(): Promise<{ available: boolean; version?: string }>;
  };
}
```

---

## 三、六大核心技术引擎详细实施方案

### 3.1 引擎一：闭包短事务 RLS 隔离 (`run_in_tenant_tx`) 与信封加密
- **防跨网络 `.await` 占满连接池**：所有数据库 Repository 禁止直接接收 `&PgPool`，必须通过闭包函数 `run_in_tenant_tx(pool, &scope, |conn| Box::pin(async move { ... }))` 访问：
  1. 事务开启首条语句固定执行 `SELECT set_config('app.current_tenant_id', $1, true), set_config('app.current_project_id', $2, true)`；
  2. 闭包内仅做毫秒级纯 SQL 读写，严禁在闭包内等待 LLM 响应或反向 MCP 返回，完美适配 **PgBouncer 事务级连接池**，单实例支撑数千并发运行不爆连接；
  3. 数据库应用角色 `workbench_app` 严禁授予 `SUPERUSER` 或 `BYPASSRLS`。
- **租户级信封加密（Envelope Encryption）**：每个租户拥有独立数据加密密钥 `DEK`（由 KMS 主密钥 `KEK` 加密保存），所有第三方 MCP Kubeconfig、只读 DB 密码、BYOK 模型 API Key 均采用 `AES-256-GCM(DEK)` 加密存储，仅在调用瞬间于 Rust 内存解密并零日志打印。

### 3.2 引擎二：KV Cache 友好型阶梯上下文压缩与 `halfvec`+BM25 混合记忆
1. **解决传统滑动裁剪破坏大模型前缀缓存的痛点**：
   - **L1（确定性载荷外置）**：工具返回文本 $> 4\text{KB}$ 时，在入栈瞬间即转存 S3 `context_offload/` 并替换为首尾 15 行 + 异常行摘要（暴露 `read_artifact_slice` 按行回读工具），历史前缀一旦写入永不微调。
   - **Append-Only 周期（连续 6~8 步）**：保持历史消息严格只追加不修改，使连续多步推理享受 **85%~90% Prompt KV Cache 命中率**。
   - **Epoch 阶梯批量整理（每满 6~8 步或达窗口 65% 水位触发一次）**：一次性对中间冷区间同步执行 **L2 图像剥离（豁免保留最近 1 张含 HTTP 5xx/Crash 的异常现场图）+ L3 探测工具对折叠 + L4 锚点保护滚动摘要**（锁定 `Pinned` 锚点区与最近 4 轮 `Raw Tail`），并在锚点末尾显式注入 `cache_control: {"type": "ephemeral"}`。
2. **`pgvector halfvec` + PostgreSQL 全文 BM25 倒数秩融合（RRF）召回**：
   - 采用 `halfvec` 半精度向量降低 50% HNSW 内存占用，并存储 `embedding_model` 标识兼容企业私有 `BGE-M3 (1024维)` 等多模型；
   - 结合 `tsvector` GIN 全文索引执行 $k=60$ **RRF (Reciprocal Rank Fusion)** 双路打分，既能按语义召回相似历史故障，又能 100% 精准命中特定错误码（如 `ERR_PAY_9012`）或文件名。

### 3.3 引擎三：三模式跨端测试引擎、视觉自愈缓存与边缘本地切帧封装
1. **三模式互补协同**：
   - `turn_based`（回合制截图 + 剪枝控件树 `ref_id: e1~e120`）：首次探索通过后，自动提取目标元素的 `{ accessibility_role_name, resource_id/test_id, structural_path_hash, normalized_bbox, visual_crop_uri }` 存入 `test_action_caches`；
   - `cached_self_healing`（**日常回归默认**）：将确定性 `CachedActionStep[]` 批量下发边缘端本地毫秒级连续回放（**零 LLM Token**）；仅当某一步因前端改版定位失败时，自动局部唤醒云端 VLM 对比历史局部视觉小图与当前新画面完成自愈重定位，并生成新版本缓存待确认；
   - `realtime_stream`（类 Skydive 实时流模式）：应对瞬时弹窗、滑块与无控件树的 Canvas/游戏动态界面。
2. **边缘本地冷路径切帧与免重编码 MP4 合成**：
   - `crates/edge-runtime` 本地维护 15s 高清 `FrameRingBuffer`；推往云端推理前先做 **8x8 dHash 汉明距离比对**（静止帧直接丢弃）；
   - 收到云端 `SliceEvidenceCommand(t_act_ms, settle_ms)` 后，由边缘本地切出全分辨率 `before.webp` 与 `after.webp`，同时直接将 `scrcpy` 硬件输出的原始 H.264 NALU 码流通过纯 Rust `mp4` Muxer **免重编码直接封装为 `video.mp4`（CPU $< 1\%$）**，经 SQLite `LocalArtifactSpooler` 直传 S3。

### 3.4 引擎四：死循环熔断、生产四眼审批与工具执行 Outbox 幂等 (`call_uid`)
- **`RunBudgetGuard` 重复调用指纹熔断**：计算 `(tool_name, canonical_args)` 哈希指纹；5 步窗口内同一指纹重复 3 次注入警告 Prompt 强制换策略，第 4 次仍重复立即熔断为 `circuit_broken` 挂起待人工引导。
- **双人四眼高危审批**：两名不同授权人审批同一个动作、参数与目标版本，至少含一名合格的 `SRE`/`Maintainer`/`Admin`。动作参数或目标变更即撤销旧审批。执行前复验当前权限和有效期，使用 PostgreSQL 条件认领动作，Redis 只加速。
- **动作级恢复 `call_uid`**：云端在下发前写入持久化动作意图，并将动作标识、工作流执行代与设备独占租约下发。已确认的结果可从边缘 SQLite 或云端账本核对，Redis 只加速已确认的读取。进程可能在实际执行之后、落盘之前失败，必须进入可核对或等待人工状态，不能用缓存缺失推定可重放。审批恢复也需经过持久化状态转换和当次权限校验。

### 3.5 引擎五：代码安全隔离沙箱（本地 Worktree + 云端 gVisor）与增量 `Repo-Map`
- **本地 `edge_local` 三道防线**：`canonicalize()` 真实路径防软链逃逸 + `.aiignore` 与硬黑名单密钥屏蔽 + 默认在 `~/.ai-workbench/worktrees/` 创建独立 `git worktree` 影子分支执行修改与单测（主目录零污染、随时一键无损回滚）。
- **云端 `cloud_sandbox` 预热池**：K8s `RuntimeClass: gvisor (runsc)` 热备池 1.5s 内绑定，正向代理限制仅可访问授权 Git 与包镜像源，支持沙箱内前端端口安全反向代理实时预览。
- **增量 `Repo-Map` 索引器**：Git Push Webhook 触发 `tree-sitter` 增量提取接口路由、导出符号与 `migrations/*.sql` 最新表结构（`<80KB` JSON），供 PRD 拆解与线上排障 **50ms 内秒级注入精准架构地图**。

### 3.6 引擎六：数据库 `sqlparser-rs` AST 只读铁笼与出站 PII 高熵脱敏
- **SQL AST 强制只读与限流**：排障数据库网关在 Rust 层解析 AST，强制单语句、根节点仅限 `SELECT` 或 `EXPLAIN SELECT`（拦截一切 DML/DDL、`SELECT INTO`、`FOR UPDATE` 及 `pg_sleep`/`dblink`/`pg_read_file` 危险函数），未带 `LIMIT` 或 `>500` 自动改写为 `LIMIT 500` 并附加 `5000ms` 语句超时。
- **PII 与密钥双向脱敏**：发往公网模型前经 Aho-Corasick 正则 + Shannon 信息熵（长度 $\ge 20$ 且熵 $> 4.2$）双重扫描，替换为保持上下文等价关系的确定性占位符 `<REDACTED_SECRET_01>`。
