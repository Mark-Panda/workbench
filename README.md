# AI Workbench 设计文档

- [方案总索引](./solution-design/00-README.md)：现行产品、界面、API、架构、数据库与专题设计，以此为实施依据。
- [首期实施与验收](./solution-design/13-p0-implementation-and-acceptance.md)：开发 Agent 从这里领取 P0 工作项，按依赖和验收结果推进。
- [离线交互原型](./solution-design/07-ui-interactive-prototype.html)：浏览器可直接打开；演示账号和飞书任务交互不连接线上服务。

## AI 辅助开发规则

在当前目录打开项目或启动工具。三种工具共用 [AGENTS.md](./AGENTS.md) 和其中列出的专项工程规则；更新规范时改共享正文，只有路径范围变更才需要同步更新工具侧入口。

| 工具 | 项目规则入口 |
| --- | --- |
| Cursor | [常驻项目规则](./.cursor/rules/00-project.mdc)；其他 `.cursor/rules/*.mdc` 在匹配路径时提示读取对应专项。 |
| Codex | 从当前目录启动，读取根 `AGENTS.md`；专项 Markdown 链接不自动导入，由 Agent 按任务读取。 |
| Claude Code | [CLAUDE.md](./CLAUDE.md) 导入 `AGENTS.md`；`.claude/rules/*.md` 按路径导入对应专项。 |

专项包括 [Rust 与服务分层](./engineering-rules/rust-backend.md)、[前端与 TypeScript](./engineering-rules/frontend.md)、[数据与授权](./engineering-rules/data-authorization.md)、[运行与外部集成](./engineering-rules/runtime-integrations.md)、[测试与验证](./engineering-rules/verification.md)。

## 早期工程参考

以下保留了新版未展开的选型、参数和示例，不属于现行接口或依赖版本基线。若与 `solution-design/` 冲突，以新版为准。

- [技术选型清单](./01-tech-stack-and-selection.md)：桌面驱动、可观测接入与 UI 组件候选。
- [记忆与上下文压缩](./04-memory-and-context-compression.md)：结构化摘要、短期与长期记忆示例。
- [MCP 早期接口样例](./05-mcp-tools-protocol.md)：设备与浏览器工具的入参及证据信封样例。
- [Cargo 工作区示例](./06-monorepo-and-cargo-setup.md)：依赖分组与配置样例，版本和目录在建工程时按现行架构复核。

