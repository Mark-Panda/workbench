# 04. 三层记忆与单次上下文压缩架构设计

建立 **“单次压缩管当前、短期记忆管会话、长期记忆管复利”** 的三层体系，解决多步测试截图/UI 树 Token 爆炸、线上排障海量日志截断、以及团队研发排障经验无法跨会话复用的痛点。

---

## 一、单次上下文压缩中间件 (`ContextCompressionMiddleware`)

在 ADK-Rust 每次请求 LLM 前的 Hook 中执行 **四级渐进式压缩管线**（按计算成本由低到高触发）：

### L1：载荷外置与截断（Deterministic Offloading，零 LLM 成本）
* **触发条件**：任意 MCP 工具返回文本体积超过阈值（默认 `> 4KB`，如原始 UI 树、K8s 全量日志、大段源码/HTTP Body）。
* **处理方式**：
  1. 完整原始内容自动写入 S3：`tenants/{tid}/artifacts/context_offload/{run_id}/tool_{seq}.txt`。
  2. 上下文消息中替换为结构化占位符与首尾/异常摘要：
     ```text
     [Payload Offloaded] uri=tenants/t1/artifacts/context_offload/run_01/tool_04.txt (1,420 lines, 68KB)
     摘要: 检测到 2 条 ERROR (500 Internal Server Error on /api/order/pay)。
     如需查看具体行，请调用 read_artifact_slice(uri, start_line, end_line)。
     ```

### L2：多模态视觉衰减（Visual Decay，测试平台核心降本）
* **触发条件**：消息历史中包含图片 Block（`image_url` / Base64）。
* **处理方式**：**仅保留最近 2 步的原始图片 Block**；更早步骤的图片在进入下一轮推理前，自动剥离图像字节并替换为该步骤已记录的文本摘要（如 `[Step 3 视觉摘要: 收银台页面，点击"立即支付"后弹出错误 Toast]`），Token 消耗可降低 70%~85%。

### L3：过时工具调用对折叠（Tool-Pair Pruning）
* **触发条件**：当前已推进超过 5 步，且历史中存在多次探测类只读调用（如旧的 `mobile_get_state`、`web_get_state`、`ripgrep_search`）。
* **处理方式**：将早期成对的 `assistant(tool_call)` + `tool(result)` 折叠为单行操作轨迹记录，保留因果链路但剔除冗余 JSON 结构。

### L4：滚动摘要与锚点保护（Rolling Summarization，水位触发）
* **触发条件**：经过 L1~L3 处理后，估算总 Token 仍超过模型上下文窗口的 **70%**。
* **分区保护策略**：
  * **永久锚定区（Pinned，绝对不压缩）**：`System Prompt` + `SKILL.md` + 原始任务目标（测试用例/排障问题）+ 召回的 `<long_term_memory>`。
  * **近期热区（Raw Tail）**：保留最近 3~4 轮原始交互，维持思维连贯性。
  * **压缩区（Compactable Middle）**：将中间历史交给轻量快模型生成结构化 `<compressed_context>`，强制包含四个字段：
    1. `verified_facts`（已确认的客观事实与环境信息）
    2. `key_errors_and_artifacts`（关键错误码、异常堆栈及 S3 证据 URI）
    3. `touched_entities`（涉及的文件路径、接口名、Pod 名、页面路由）
    4. `progress_and_next_step`（已完成步骤与当前待办目标）

---

## 二、短期记忆（Short-Term Working Memory）

1. **热缓存（Redis）**：
   - Key：`t:{tid}:mem:short:{session_id}`（TTL 24 小时）。
   - 存储当前会话滑动窗口消息、当前绑定设备/代码工作区上下文、近期临时文件索引，支撑云端无状态集群水平扩展。
2. **冷快照（PostgreSQL Checkpoint）**：
   - 触发高危审批（`waiting_approval`）、人工接管（`manual_takeover`）或长任务阶段完成时，ADK-Rust 将完整图状态与压缩后上下文落盘至 `agent_runs.checkpoint_state`。

---

## 三、长期记忆（Long-Term Memory，基于 PG + `pgvector`）

### 1. 记忆分类与三级作用域
* **作用域（Scope）**：`tenant`（租户共享）/ `project`（项目级共享）/ `user`（个人私有）。
* **记忆类型（Memory Type）**：`episodic`（排障根因与测试教训）/ `semantic`（业务规则与表结构）/ `procedural`（设备与工具操作技巧）。

### 2. 异步写入闭环（Memory Extractor）
每次 `agent_run` 结束后异步触发：
1. 提炼高价值、可复用原子事实（过滤一次性噪音）。
2. 调用 Embedding 模型向量化。
3. 在 `long_term_memories` 中按同 `tenant_id + scope + scope_id` 检索余弦相似度 `> 0.88` 的记录执行 **去重/合并/冲突覆盖（Upsert）**。

### 3. 混合召回注入（Hybrid Retrieval）
新任务启动时，结合 **向量相似度（0.65） + 重要度（0.20） + 时间衰减（0.15）** 综合打分召回 Top-5（受 RLS 自动隔离租户），以 `<long_term_memory>` 注入 System Prompt，并异步递增 `access_count`。
