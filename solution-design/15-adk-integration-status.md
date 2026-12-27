# ADK 3.1 接入与验收边界

本文记录代码已接入的业务入口和仍待实现的部分，不替代[权限](./12-user-level-authorization.md)、[恢复](./14-task-lifecycle-and-recovery.md)或[发布](./11-delivery-quality-and-reliability.md)契约。

| 入口 | 当前行为 | 边界 |
| --- | --- | --- |
| 需求 → 生成思维导图草稿 | 全文分段、独立查漏、分批生成并校验覆盖，全部通过才保存。已授权绑定的 SKILL 参与生成；绑定 MCP 时通过 ADK/rmcp 查阅已授权的只读文档工具，并在私有运行追踪记录实际调用 | 不将完整 PRD 发给 MCP。只读检索最多两轮、四次调用，之后依据已取得的证据总结；这不限制用例条数。无可用文档工具、调用失败或生成不完整时不落部分草稿。生成模型目前仍走默认需求连接器；原 `LoopAgent` 开关只影响旧连接器方法。结果仍须人工评审 |
| 测试运行与报告 → 失败会诊 | 运行归属人且仍有报告及证据权限时，可请求三路并行诊断；使用脱敏后的短回执、结构化指标和有权访问的历史记忆 | 不将截图发给会诊模型，不重跑设备，不改写原报告或判定 |
| 链路追踪 → 检查点与运行复盘 | 保存运行边界的检查点摘要，可在内存中生成只读分支预览；本人可对已完成运行的回答及成功的 MCP 调用顺序离线评分 | 摘要不含原始事件或外部动作，不支持从任意历史步骤续跑；复盘记录对同项目其他成员不可见 |
| AgentOps 执行 | 新执行接入模型和工具的输入/输出护栏；授权的项目/租户共享技能可按需加载；支持目录主备模型与路由；测试类 Agent 有 JSON Pointer 断言 | 护栏不代替权限和审批；JSON 断言不执行任意脚本、不读取宿主机 |
| MCP 工具服务 → 连通性、自动发现与执行 | 使用同一 rmcp 握手实现。对端明确拒绝 MCP 协议版本时，按 SDK 支持的协议版本从新到旧协商 | 不因鉴权、网络或其他请求错误回退版本；版本协商不重试工具调用，审批动作回执未知时仍等待核对 |
| 模型管理 | 支持原生供应商连接、列表与文本探测；官方 OpenAI/Gemini 实时端点可从「能力探测」使用合成文本验证双向回包 | 不向实时探针发送真实设备音视频、不保存对话 |
| 模型管理 → 基准评测 | 当前项目中可用的已验证文本模型可跑 3 条版本化合成样例，记录逐项成败、耗时和可用的 Token 计数 | 需要租户治理权限和项目成员身份；结果仅归属人可读；不改变模型启用、验证或发布状态 |
| 云端遥测 | 设置 `WORKBENCH_ADK_OTLP_ENDPOINT` 后导出 ADK Agent/模型/工具跨度 | 配置不采集模型内容；真实收集器须另行联调 |
| 边缘回合观测 | 启动边缘进程前设置 `WORKBENCH_EDGE_VISUAL_PRIVACY=true` 后，ADB、HDC、单显示器 macOS 对原生控件树可识别的敏感区域先遮罩、再编码和计算感知哈希 | 控件树缺失、坐标空间不匹配或浏览器裁剪路径不明时拒绝发图。只覆盖回合观测，不覆盖连续视频、手动投屏或缺少原生节点的像素内容 |
| AgentOps 与真机/PC 测试 → 自动脚本 | ADK 模型可按需调用 `run_sandbox_script`：首次调用自动创建任务专属工作区，后续推理轮次可读取已有文件、修改脚本并重跑，不用上传 WASM 或配置用例 | 正式部署使用 gVisor，本地服务测试可显式使用 Docker Desktop；工作区只在同一次连续 ADK 执行内保留，无网络、仓库或宿主文件访问，AgentOps 试运行不挂载此工具 |
| 测试运行与报告 → WASM 自定义断言 | 在 `adk-sandbox::WasmBackend` 中用 WASI Preview 1 模块对用户提供的 JSON 运行断言 | 手动运行，不把作业、输入或模块作为执行证据保存，也不改变原报告或发布结论 |
| 桌面 → 本机边缘控制台 → 本机编码 Agent CLI | 扫描 Claude Code、Codex、Gemini CLI、OpenCode 及已知 ACP 入口；机主选中后登记到已配对节点，可在云端边缘节点页面查看 | 仅登记安装候选，不启动 CLI、不声明协议握手成功、不调度任务 |

## 文本基准评测接口

`GET|POST /api/v1/governance/llm-models/{id}/benchmark`，要求 `X-Tenant-Id` 和 `X-Project-Id`。`GET` 返回该用户在该项目对该模型的最近一次结果，未评测时 `data` 为 `null`；`POST` 不接受自定义题目，以当前模型配置运行 `synthetic_text_v1`。每项返回 `case_id`、`passed`、`latency_ms`、`total_tokens` 和 `reason_code`。未上报的 Token 数为 `null`，原始回答不入库或返回。模型或供应商在评测期间换版本时返回冲突，不把旧配置结果记为新配置。

## WASM 断言与本机 CLI 登记

- `POST /api/v1/device-agent/wasm-assertions` 使用 `X-Project-Id`，要求真人账号具备该项目的 `test.run`。请求为 `{module_b64, document}`：前者是最大 256 KiB 的 WebAssembly 核心模块的 Base64，后者是最大 64 KiB 的 JSON。模块提供 `_start`，从 stdin 读 JSON，在 stdout 只写 `true` 或 `false` 并以零退出。允许的导入仅限 WASI 的 `fd_read`、`fd_write`、`proc_exit`、`args_get`、`args_sizes_get`、`environ_get`、`environ_sizes_get`，不继承宿主参数和环境。线性内存上限 16 MiB，实例执行上限 2 秒，每个服务进程最多并行 2 次。响应只返回 `outcome` 和 `duration_ms`，不会回显 stdout、stderr 或业务输入。
- 可用 `wat2wasm solution-design/contracts/wasm-assertion-example.wat -o assertion.wasm` 编译[示例](./contracts/wasm-assertion-example.wat)，上传后输入 JSON `1` 会通过，输入 `2` 则不通过。示例也是 Rust 回归测试使用的模块。
- 桌面扫描可在配对前运行。机主确认时客户端复扫所选项，并使用当前云配置的登录会话和节点令牌调用 `PUT /api/v1/edge/coding-cli-inventory`。以 `{kind, acp_entrypoint_detected}` 数组全量替换当前节点的登记，空数组可清除。云端不接收启动命令、文件路径、环境变量、CLI 凭据或代码。`GET /api/v1/edge/agents` 只向机主投影登记数据；节点吊销或失去所属项目权限后不再返回。`0018` 迁移对旧节点默认返回空列表。
- `acp_entrypoint_detected` 仅表示发现已知入口：Claude Code 与 Codex 检测独立适配器，Gemini CLI 与 OpenCode 检测原生命令的候选入口，不保证当前版本或认证可用。真实 ACP `initialize`、会话和补丁回传仍需接入隔离的执行环境。

## Agent 自动脚本沙箱

- ADK 负责工具选择和后续推理。`run_sandbox_script` 只接受 `language` 和 `source`（Python、JavaScript 或 POSIX shell）；可在短脚本中处理任务已有的合成或脱敏数据。没有模型可填写的宿主路径、镜像、环境变量或运行时配置。运行归属人必须仍有该项目的 `test.run` 权限，执行前和结果返回前复核；真机取消后不再返回脚本结果。每条运行最多 12 次尝试，单进程最多同时持有 2 个沙箱工作区，不增加或扣除真机物理动作步数，仍占用原有 ADK 推理轮次。
- 执行环境与云端应用分开部署：在专用 Linux Docker 主机安装并注册 `runsc`，通过双向 TLS 接入。设置 `WORKBENCH_AGENT_SANDBOX_DOCKER_HOST=tcp://<执行主机>:2376`、`WORKBENCH_AGENT_SANDBOX_IMAGE=<执行主机上的镜像摘要或镜像 ID>` 及 `WORKBENCH_AGENT_SANDBOX_TLS_DIR=<绝对目录>`（包含 `ca.pem`、`cert.pem`、`key.pem`，仅供 API 进程读取）。Compose 部署在现有配置后附加 `-f docker-compose.agent-sandbox.yml`；标准镜像不包含 Docker 客户端，也不挂载 Docker socket。
- 首次调用启动容器，不现场拉取镜像。后续调用默认在同一 `/workspace` 执行（32 MiB 内存文件系统）；普通脚本失败仍保留文件，允许 Agent 根据 stderr 修复并重试。根文件系统只读，脚本以非 root 身份执行，无网络、无宿主挂载，另有有限 `/tmp`。每次脚本上限 16 KiB、执行上限 10 秒，标准输出和标准错误分别保留前 8 KiB 并脱敏。
- 工作区不跨任务共享。执行结束、取消、撤权、超时或运行时失联时尝试回收，容器自启动后最长存活 10 分钟。审批挂起、执行进程重启后即使能恢复推理，也不能恢复旧文件。工作区丢失后返回 `workspace_lost`，不自动重建或重放。检查点不保存该工具源码、输出或文件。镜像或运行环境不可用时返回 `unavailable`，不会退回宿主机执行。

在仓库根目录为当前 Docker 主机构建并读取镜像 ID：

```sh
docker build -f docker/agent-script-sandbox.Dockerfile \
  -t ai-workbench-agent-script-sandbox:local ./docker
docker image inspect ai-workbench-agent-script-sandbox:local --format '{{.Id}}'
```

应用使用镜像 ID，不使用可变标签。镜像必须已存在于实际执行命令的 Docker 主机；本机 Docker Desktop 构建的镜像不会自动出现在专用执行主机上。到执行主机重新构建、预载或从镜像仓库预拉取后，以该主机解析的 ID 或仓库摘要配置服务。

本机 Compose 已在运行时，可切换 API 服务而不重建 Web、数据库或网关：

```sh
export WORKBENCH_AGENT_SANDBOX_IMAGE="$(docker image inspect ai-workbench-agent-script-sandbox:local --format '{{.Id}}')"
docker compose -f docker-compose.yml -f docker-compose.agent-sandbox.local.yml build api-orchestrator
docker compose -f docker-compose.yml -f docker-compose.agent-sandbox.local.yml up -d --no-deps --wait api-orchestrator
```

本地覆盖配置构建带 `local-script-sandbox` 特性的 API，用预加载的镜像及本地 `runc`。只将 Docker socket 挂给本地 API，不挂进脚本容器。API 能控制该 Docker 守护进程，配置仅用于可信的本机测试；它和正式 gVisor 覆盖配置是两种不同的启动方式。Linux 可用 `WORKBENCH_LOCAL_DOCKER_SOCKET` 和 `WORKBENCH_LOCAL_DOCKER_GID` 指定本机 socket 及其组。恢复普通 API：`docker compose up -d --no-deps --wait api-orchestrator`。

## 验收结论与中断对账

- 真机/PC 报告把执行状态和验收结论分开。即使真实模型自报通过并附有实拍截图，也不能证明逐项断言都通过或安装的制品身份，因此当前真机结果不自动判为验收通过。正式模式记录冻结用例和逐项预期，试跑不参与发布门禁。
- MCP 同意只代表允许尝试下发。下发前复核运行归属人及全体签署人的项目成员身份、工具策略、已审批参数和连接配置版本；收到成功回执才标记已执行。历史记录缺少回执时显示未核验，缺少配置版本的旧审批不下发。丢失回执进入待核对，不自动续跑或重发。
- 真机任务先入队，随后按设备领取独立租约，实际执行截止受所选 Agent 配置约束。API 调度器只重新领取未开始的队列项；已开始但结果未知的运行写入待核对，不重新下发。AgentOps 的试点 Worker 仍每 15 秒扫配置的租户与项目。未迁移的旧运行需要单独核对。

## 本地真机与脚本自主执行验收

- 2026-12-27，向本机工作台服务提交同一台 HUAWEI MatePad Pro（经 ADB 纳管）的两条用例。两条实际取得实拍截图并完成；租约代分别为 6 和 7，数据库确认第二条开始晚于第一条的洗消回执。运行期间同账号手动接管返回 `409 DEVICE_LOCK_CONFLICT`；草稿用例尝试以正式模式启动返回 `400`。
- 第一条由实时模型通过工作台服务自动调用脚本工具。Docker 记录同一沙箱容器创建一次、执行三轮、结束后销毁；平板观测与容器执行都通过运行中的服务触发。这不是已安装制品的正式验收，也不覆盖远端 gVisor。
- 最终版本复测：让两条队列记录跨过 API 容器重启，再释放原手动租约。运行 `dar_01MAV0G0E32KTQD188190C78SX` 的沙箱回执记录退出码 `0 → 1 → 0`、工作区 `new → reused → reused`，且 Agent 在平板上实际点击计算器按键，点击前后的 JPEG 均可由工作台证据接口下载。第一条洗消确认后，`dar_01MAV0G0E6WD3VYS3ZB5PXCEH6` 才获得下一代租约。未评审用例和不受支持的凭据挂载请求被拒绝；两条实际设备执行都没有被标记为正式验收通过。

- 2026-12-27，USB 连接的华为 Android 真机，云端真实模型 `deepseek-v4.1-flash`。用原生计算器作为起始界面；下发目标后无人工操作。回合模式 `dar_01MATWBDMJMSCPFTX1C1BS5S36` 自主点击 `7 + 5 =`，四次真实下发均有动作账本回执，末步按画面判通过；独立通过 Android 控件树核实实际显示 `12`。
- 错误预期 `13` 的反例 `dar_01MATWDGAAQ5X1HKJ0VMEW3H2Y` 正确判失败，动作账本没有物理动作。实时流模式 `dar_01MATWEHFS0BVE29NH8HZPXCGV` 经 `scrcpy` 取到 Android 真机帧，按画面正确作只读断言；不代表持续帧率或断线恢复已通过。
- 三条任务的飞书报告出箱记录均为 `sent` 且有飞书消息 ID。首条有五张截图，实测末步截图与 JSON、Markdown 均从 MinIO 下载成功；同项目非归属用户三个接口均返回 `404`。
- 另从已部署工作台「设备管理 → Agent 驱动测试」页面提交任务 `dar_01MATWKXCJWAKMBM6WRGAJN85A`。Agent 自主清除原值、点击 `9 - 4 =` 并根据真机画面判通过；五次点击有回执。同一任务在页面历史中可读到结论和末步断言，末步真机截图以 `960 × 600` 像素实际加载。
- 设置 `WORKBENCH_TEST_SANDBOX_DOCKER_CONTEXT` 及 `WORKBENCH_TEST_SANDBOX_IMAGE`（测试镜像 ID）后，可运行 `cargo test -p cloud-engine --lib executes_script_in_local_docker_fixture -- --ignored`，验证 ADK 多轮写入、出错、修复和重跑，以及任务间文件隔离、超时后不重建。另用已配置的真实模型运行 `cargo test -p cloud-engine --lib live_model_debugs_script_in_shared_workspace -- --ignored`，验证模型根据错误修复并读取同一工作区内的随机结果。二者只使用测试构建中的 `runc` 夹具，不替代正式服务经双向 TLS 调用远端 gVisor 的验收。
- 本地 Compose API 已通过工作台入口 `http://127.0.0.1:18088` 实测。运行 `arun_01MATXWHZE39YC69KRF6DYD423` 的检查点依次记录 `completed/new`、`script_error/reused`、`completed/reused`，模型返回了修复后脚本生成的合成样本；独立运行 `arun_01MATXWQJWEDW00J1FGTMCFHR9` 使用新工作区并确认同名文件不存在。任务结束后，本地 Docker 无遗留脚本容器。
- 启用本地执行环境或专用执行环境后，从工作台「链路追踪」发起实际运行：让 Agent 把随机样本写入一个文件，再写一份含错误文件名的读取脚本；收到失败后，要求它修改原文件名引用并重跑，最终报告样本值，不重新生成数据。验收同时核对运行记录中的失败、复用和成功状态，以及执行主机的容器回收；另起任务读取同名文件应找不到。远端 gVisor 联调尚未取得这组证据。

## 仍待实现和验证

- 跨设备及任意项目的持久化任务调度；Graph 的实际执行图、步骤级检查点与确认后接管。不得对结果未知的外部动作重放。
- 可维护的多模型、Agent 黄金集及发布门禁。当前模型固定样例及 Agent 离线复盘不构成发布资格。
- 真实设备音视频接入实时模型、授权与隐私处理、断线恢复；连续流和无控件树场景的隐私覆盖。
- 把已审阅的 WASM 断言纳入冻结用例；隔离执行环境中的 ACP 握手、任务下发、补丁审阅仍未接入。脚本沙箱的真实专用 `runsc` 主机与双向 TLS 需部署验收。
- 真实飞书审批按钮回调、其他物理设备平台、OTLP 收集器和生产环境仍需分别取得联调证据。
