# Rust 与服务分层

实现前读[总体架构](../solution-design/04-system-architecture-and-core-engines.md)及[后端 API](../solution-design/03-backend-services-and-api-spec.md)的相关章节。

- 跟随 Cargo workspace 的 edition、MSRV 和统一依赖；初建仓库时以实际验证过的工具链和 `Cargo.lock` 定版本，不照搬历史 Cargo 示例。Rust 模块、方法和字段用 `snake_case`，类型与枚举用 `PascalCase`，常量用 `SCREAMING_SNAKE_CASE`。保持 `rustfmt` 格式。
- 按业务组织云端模块。HTTP/SSE/gRPC/MCP/Tauri 入口只解析 DTO、校验边界、传递服务端构造的 `ActorContext` 并映射错误。应用服务组织授权、幂等、事务和异步请求；纯领域状态转换不做网络 I/O；基础设施封装 SQLx、Redis、对象存储和 SDK。业务逻辑不落在路由、中间件、前端或 SQL 拼接处。
- Rust 类型表达不同业务标识、合法状态及可选值；针对运行、设备、审批等有限状态优先使用枚举和显式转换。API DTO、领域模型、持久化行各司其职；避免把数据库行直接序列化给客户端。新增公开类型只在需要跨 crate 时公开。
- 业务错误用 `Result` 和明确错误类型；在应用/传输边界映射稳定错误码。外部输入、设备响应和存储结果不能用 `unwrap`、`expect`、`panic!` 或静默吞错。对上游加可取消的截止时间、并发上限和有限重试；只重试被判为可安全重试的操作。
- 短事务仅包含数据库工作，不等待 LLM、MCP、飞书、对象存储或设备。要可靠交接外部副作用时持久化意图，事务后发送。同步阻塞工作不能长期占用 Tokio 执行线程；后台循环支持取消、排空与退出。
- 按 [API 契约](../solution-design/03-backend-services-and-api-spec.md) 使用版本、字段、状态、错误语义与请求标识。不假设 `Viewer+` 表示放行。对可重试写入遵守 `Idempotency-Key`；并发编辑使用 `ETag`/`If-Match` 或既有版本契约。响应沿用既有命名和信封，兼容改动优先新增字段；不要重用 Protobuf 已移除字段编号。
- 日志用 `tracing` 结构化字段区分 `request_id / run_id / call_uid`，客户内容只写经授权、脱敏的摘要；指标标签不用原始用户输入或高基数资源 ID。不可用时返回可诊断、可展示的错误，不用假成功填补。

例：`暂停运行` 的 handler 解析运行 ID 和版本；应用服务从用户身份和资源归属判定权限，调用领域状态转换并原子提交；Worker 从持久化状态发现暂停。不要在 handler 里直接改 Redis 键当成暂停完成。
