# 05. 设备与本地 Web 测试 MCP 工具接口规范（云边直传版）

Android/iOS 真机 MCP (`mcp-mobile`) 与 PC Web 测试 MCP (`playwright-web-mcp`) **均默认运行在本地桌面端 Edge 引擎侧**，遵循 **“双轨返回信封 + S3 预签名直传”** 规范：
- **给云端 LLM 看的轻量化上下文**：精简后的交互树（带短 `ref_id`）与异常摘要，沿 WSS 控制隧道返回。
- **给报告引擎存的完整证据链**：云端下发工具调用时在 `upload_targets` 中附带 S3 Presigned PUT URL，本地执行器采集完毕后并发直传 S3，不在 WSS 隧道传输大文件。

---

## 一、统一入参上下文与多维证据信封 (`EvidenceEnvelope`)

### 公共入参扩展 (`trace_ctx`)
```json
{
  "trace_ctx": {
    "tenant_id": "t_01",
    "test_run_id": "run_01",
    "execution_id": "exec_09",
    "step_index": 3,
    "upload_targets": {
      "before_screenshot": { "uri": "tenants/t_01/artifacts/.../003_before.webp", "put_url": "https://s3.../..." },
      "after_screenshot":  { "uri": "tenants/t_01/artifacts/.../003_after.webp",  "put_url": "https://s3.../..." },
      "ui_tree":           { "uri": "tenants/t_01/artifacts/.../003_ui_tree.json", "put_url": "https://s3.../..." },
      "log_slice":         { "uri": "tenants/t_01/artifacts/.../003_logs.jsonl",   "put_url": "https://s3.../..." }
    }
  }
}
```

### 统一返回信封 (`EvidenceEnvelope`)
```json
{
  "ok": true,
  "error": null,
  "duration_ms": 842,
  "summary_for_llm": "已点击按钮 [e14: 立即支付]，页面跳转至收银台，捕获到 1 条 500 接口报错。",
  "evidence": {
    "action_type": "click",
    "action_payload": { "ref_id": "e14", "fallback_xy": [540, 1820] },
    "before_screenshot_uri": "tenants/t_01/artifacts/test_runs/run_01/executions/exec_09/steps/003_before.webp",
    "after_screenshot_uri": "tenants/t_01/artifacts/test_runs/run_01/executions/exec_09/steps/003_after.webp",
    "ui_tree_uri": "tenants/t_01/artifacts/test_runs/run_01/executions/exec_09/steps/003_ui_tree.json",
    "log_slice_uri": "tenants/t_01/artifacts/test_runs/run_01/executions/exec_09/steps/003_logs.jsonl",
    "anomalies": [
      { "source": "network", "level": "error", "detail": "POST /api/v1/order/pay -> 500 Internal Server Error" }
    ]
  }
}
```

---

## 二、Android / iOS 真机 MCP (`mcp-mobile`，运行于本地 Edge)

| Tool 名称 | 权限分级 | 核心职责 | 关键入参 |
| :--- | :--- | :--- | :--- |
| `mobile_get_state` | `read_only` | 获取截图、剪枝控件树（带 `ref_id`）及前台 App 信息 | `device_uid`, `include_screenshot`, `max_nodes` |
| `mobile_tap` | `mutating` | 点击控件或归一化坐标，采集前后证据并直传 S3 | `device_uid`, `target: {ref_id/selector/fallback_xy}`, `settle_ms` |
| `mobile_input_text` | `mutating` | 向输入框输入文本 | `device_uid`, `ref_id`, `text`, `clear_first`, `submit` |
| `mobile_swipe` | `mutating` | 滑动屏幕 | `device_uid`, `direction` 或 `from_xy`/`to_xy` |
| `mobile_press_key` | `mutating` | 触发系统物理/导航键 | `device_uid`, `key` (`home`/`back`/`enter`) |
| `mobile_app_lifecycle` | `mutating` | 启动、强杀、清缓存或安装应用 | `device_uid`, `action` (`launch`/`terminate`/`clear`), `app_id` |
| `mobile_fetch_logs` | `read_only` | 按时间窗拉取 Logcat / Syslog | `device_uid`, `since_ts`, `until_ts`, `level`, `keyword` |

---

## 三、PC Web Playwright MCP (`playwright-web-mcp`，运行于本地 Edge)

随本地桌面客户端运行，直接复用本机网络与 VPN，支持测试内网系统与 `localhost` 服务：

| Tool 名称 | 权限分级 | 核心职责 | 关键入参 |
| :--- | :--- | :--- | :--- |
| `web_navigate` | `mutating` | 打开指定 URL 并等待加载状态 | `session_id`, `url`, `wait_until` |
| `web_get_state` | `read_only` | 获取 URL、视口截图及 Accessibility Tree（带 `ref_id`） | `session_id`, `full_page` |
| `web_click` | `mutating` | 点击元素，自动切片 Console/Network 异常并直传 S3 | `session_id`, `target: {ref_id/locator}`, `settle_ms` |
| `web_fill` | `mutating` | 填充表单输入框或下拉框 | `session_id`, `ref_id`/`locator`, `value` |
| `web_wait_for` | `read_only` | 等待元素可见、文本出现或接口返回 | `session_id`, `condition_type`, `target`, `timeout_ms` |
| `web_get_network_logs` | `read_only` | 查询时间窗内 HTTP/Fetch 请求 | `session_id`, `since_ts`, `status_gte`, `url_pattern` |
| `web_get_console_logs` | `read_only` | 查询 Console 输出与 JS Exception | `session_id`, `since_ts`, `levels` |
| `web_eval_assert` | `read_only` | 执行只读 JS 表达式用于状态断言 | `session_id`, `expression` |

---

## 四、落地工程细节
1. **`ref_id` 映射**：`*_get_state` 过滤不可见容器节点，按序分配 `e1`~`e120` 并缓存在本地会话内存，避免 LLM 拼接 XPath/CSS 产生幻觉。
2. **日志环形缓冲**：设备连接或浏览器启动时后台挂载 `adb logcat` / `idevicesyslog` / Playwright `page.on('response'/'console')` 写入内存环形队列，动作结束按 `[t_start, t_end]` 瞬时切片并直传 S3。
3. **截图双尺寸**：直传 S3 的归档证据保存 WebP（质量 80）；喂给云端多模态 LLM 的图像缩放至长边不超过 1280px。
