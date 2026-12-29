#!/usr/bin/env node
/**
 * P0-06 本地全链路浏览器 E2E 验证（真实 PG16 + Redis + MinIO + api-orchestrator + async-worker + Playwright + Vite React 19 Web UI）。
 */

import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { spawn, execSync } from "node:child_process";
import { createRequire } from "node:module";

const require = createRequire(
  path.resolve("mcp-servers/playwright-web-mcp/package.json"),
);
const { chromium } = require("playwright-core");

function findChromiumExecutable() {
  if (process.env.CHROMIUM_EXECUTABLE_PATH && fs.existsSync(process.env.CHROMIUM_EXECUTABLE_PATH)) {
    return process.env.CHROMIUM_EXECUTABLE_PATH;
  }
  const cacheDir = path.join(os.homedir(), "Library", "Caches", "ms-playwright");
  if (fs.existsSync(cacheDir)) {
    const dirs = fs.readdirSync(cacheDir).filter((d) => d.startsWith("chromium-")).sort().reverse();
    for (const dir of dirs) {
      const candidate = path.join(
        cacheDir,
        dir,
        "chrome-mac-arm64",
        "Google Chrome for Testing.app",
        "Contents",
        "MacOS",
        "Google Chrome for Testing",
      );
      if (fs.existsSync(candidate)) {
        return candidate;
      }
    }
  }
  const macChrome = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
  return fs.existsSync(macChrome) ? macChrome : undefined;
}

async function waitForHttp(url, timeoutMs = 20000) {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    try {
      const res = await fetch(url);
      if (res.ok) {
        return;
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 300));
  }
  throw new Error(`Timed out waiting for ${url}`);
}

function startPilotTargetServer(port) {
  return new Promise((resolve) => {
    const server = http.createServer((_req, res) => {
      res.writeHead(200, {
        "Content-Type": "text/html; charset=utf-8",
        "x-workbench-env-version": "test-v1",
        "x-workbench-artifact-digest":
          "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      });
      res.end(
        "<!doctype html><html><head><title>Workbench Pilot</title></head><body><h1>Pilot</h1><p>healthy</p></body></html>",
      );
    });
    server.listen(port, "127.0.0.1", () => resolve(server));
  });
}

function cleanupE2eRows() {
  try {
    execSync(
      `docker exec ai-workbench-postgres-1 psql -U workbench_admin -d ai_workbench -v ON_ERROR_STOP=1 -c "
        DELETE FROM device_control_leases WHERE device_id IN (SELECT id FROM devices WHERE edge_agent_id IN (SELECT id FROM edge_agents WHERE hostname LIKE 'e2e-edge-mac-%'));
        DELETE FROM account_step_up_verifications;
        DELETE FROM agents WHERE name LIKE 'E2E Studio %';
        DELETE FROM skills WHERE name LIKE 'E2E 502 %';
        DELETE FROM mcp_servers WHERE name LIKE 'e2e-k8s-%';
        DELETE FROM devices WHERE edge_agent_id IN (SELECT id FROM edge_agents WHERE hostname LIKE 'e2e-edge-mac-%') OR name LIKE 'E2E Web Device %';
        DELETE FROM edge_device_observations WHERE edge_agent_id IN (SELECT id FROM edge_agents WHERE hostname LIKE 'e2e-edge-mac-%');
        DELETE FROM edge_agents WHERE hostname LIKE 'e2e-edge-mac-%';
        DELETE FROM release_candidates WHERE registration_key LIKE 'e2e_rc_%';
        DELETE FROM durable_workflows WHERE id NOT LIKE 'dwf_fixture_%';
        DELETE FROM test_runs WHERE id NOT LIKE 'trun_fixture_%';
        DELETE FROM test_cases WHERE id NOT LIKE 'tc_fixture_%';
        DELETE FROM requirement_baselines WHERE baseline_no LIKE 'BL-rev-1-%' OR baseline_no LIKE 'BL-E2E-%';
        DELETE FROM prd_documents WHERE source_uri LIKE 'feishu://docx/doc_e2e_%';
        DELETE FROM project_sync_operations WHERE operation_key LIKE 'docx:doc_e2e_%' OR operation_key LIKE 'base_sync:tc_%';
      "`,
      { stdio: "pipe" },
    );
  } catch (err) {
    console.warn("E2E cleanup warning:", err?.stderr?.toString?.().slice(0, 500) ?? err?.message ?? err);
  }
}

async function main() {
  cleanupE2eRows();

  const children = [];
  const logs = { api: [], worker: [], tunnel: [], edge: [], vite: [] };
  const pilotServer = await startPilotTargetServer(18099);

  const attachLog = (proc, bucket) => {
    proc.stdout?.on("data", (d) => {
      bucket.push(String(d));
      if (bucket.length > 40) bucket.shift();
    });
    proc.stderr?.on("data", (d) => {
      bucket.push(String(d));
      if (bucket.length > 40) bucket.shift();
    });
  };

  const cleanup = () => {
    for (const child of children) {
      try {
        child.kill("SIGTERM");
      } catch {
        // ignore
      }
    }
    pilotServer.close();
    cleanupE2eRows();
  };

  try {
    console.log("==> [E2E 1/12] Starting api-orchestrator, async-worker, tunnel-gateway, and Vite Web UI");
    const apiProc = spawn("./target/debug/cloud-engine", ["serve", "--role", "api-orchestrator"], {
      stdio: ["ignore", "pipe", "pipe"],
      env: {
        ...process.env,
        API_BIND_ADDR: "127.0.0.1:18080",
        TUNNEL_BIND_ADDR: "127.0.0.1:18081",
        FEISHU_CONNECTOR_MODE: "stub",
        LLM_CONNECTOR_MODE: "stub",
      },
    });
    attachLog(apiProc, logs.api);
    children.push(apiProc);

    const tunnelProc = spawn("./target/debug/cloud-engine", ["serve", "--role", "tunnel-gateway"], {
      stdio: ["ignore", "pipe", "pipe"],
      env: {
        ...process.env,
        TUNNEL_BIND_ADDR: "127.0.0.1:18081",
        FEISHU_CONNECTOR_MODE: "stub",
        LLM_CONNECTOR_MODE: "stub",
      },
    });
    attachLog(tunnelProc, logs.tunnel);
    children.push(tunnelProc);

    const workerProc = spawn("./target/debug/cloud-engine", ["serve", "--role", "async-worker"], {
      stdio: ["ignore", "pipe", "pipe"],
      env: {
        ...process.env,
        FEISHU_CONNECTOR_MODE: "stub",
        LLM_CONNECTOR_MODE: "stub",
        WORKBENCH_PILOT_TENANT_ID: "ten_pilot",
        WORKBENCH_PILOT_PROJECT_ID: "prj_web_pilot",
        WORKBENCH_PILOT_TARGET_URL: "http://127.0.0.1:18099/",
      },
    });
    attachLog(workerProc, logs.worker);
    children.push(workerProc);

    const viteProc = spawn("pnpm", ["--filter", "@ai-workbench/web", "dev"], {
      stdio: ["ignore", "pipe", "pipe"],
      env: { ...process.env, VITE_API_ORIGIN: "http://127.0.0.1:18080" },
    });
    attachLog(viteProc, logs.vite);
    children.push(viteProc);

    await waitForHttp("http://127.0.0.1:18080/readyz");
    await waitForHttp("http://127.0.0.1:18081/readyz");
    await waitForHttp("http://127.0.0.1:5173/");

    const browser = await chromium.launch({
      headless: true,
      executablePath: findChromiumExecutable(),
      args: ["--no-sandbox", "--disable-gpu"],
    });

    try {
      const context = await browser.newContext({ viewport: { width: 1440, height: 900 } });
      const page = await context.newPage();

      // 1. AC-01 in Browser: email-only user sees waiting-for-invitation screen & zero localStorage token
      console.log("==> [E2E 2/5] Verifying email-only & admin-only isolation in browser");
      await page.goto("http://127.0.0.1:5173/", { waitUntil: "networkidle" });
      await page.fill("#login-email", "email-only@pilot.local");
      await page.fill("#login-password", "DevPass123!");
      await page.click('button:has-text("登录工作台")');
      await page.waitForSelector('h2:has-text("等待企业邀请")', { timeout: 10000 });

      const lsLen = await page.evaluate(() => window.localStorage.length + window.sessionStorage.length);
      if (lsLen !== 0) {
        throw new Error(`Expected zero browser persistent storage entries, got ${lsLen}`);
      }
      await page.click('button:has-text("退出登录")');
      await page.waitForSelector("#login-email", { timeout: 10000 });

      // 2. Admin-only user without project_members sees zero projects
      await page.fill("#login-email", "admin@pilot.local");
      await page.fill("#login-password", "DevPass123!");
      await page.click('button:has-text("登录工作台")');
      await page.waitForSelector('h2:has-text("暂无有权访问的项目空间")', { timeout: 10000 });
      await page.click('button:has-text("退出登录")');
      await page.waitForSelector("#login-email", { timeout: 10000 });

      // 3. Full P0 pilot loop as maintainer@pilot.local
      console.log("==> [E2E 3/5] Running Feishu requirements import & baseline approval in browser");
      await page.fill("#login-email", "maintainer@pilot.local");
      await page.fill("#login-password", "DevPass123!");
      await page.click('button:has-text("登录工作台")');
      await page.waitForSelector('h2:has-text("测试运行与报告中心")', { timeout: 10000 });

      // Ensure A/B private runs are NOT visible to maintainer
      const initialBodyText = await page.locator("body").innerText();
      if (
        initialBodyText.includes("Fixture A Private Web Run") ||
        initialBodyText.includes("Fixture B Private Web Run")
      ) {
        throw new Error("Privacy violation: maintainer UI displayed A/B private test runs!");
      }

      // Requirements & Base approval
      const uniqueTag = Date.now().toString(36);
      await page.click('button:has-text("飞书需求与用例")');
      await page.waitForSelector('h2:has-text("飞书需求与思维导图用例中心")', { timeout: 10000 });
      await page.click('button:has-text("导入飞书需求（Agent 拆分）")');
      await page.locator('label:has-text("飞书文档 Token") input').fill(`doc_e2e_${uniqueTag}`);
      await page.locator('label:has-text("修订版本号") input').fill("rev-1");
      await page.click('button:has-text("提交导入任务")');
      const importJobItem = page.locator("li", { hasText: `doc_e2e_${uniqueTag}` });
      await importJobItem.waitFor({ state: "visible", timeout: 15000 });
      await importJobItem.locator("text=已完成").waitFor({ timeout: 30000 });
      await importJobItem.locator('button:has-text("打开需求与用例")').click();
      await page.waitForSelector('button:has-text("同步飞书多维表格")', { timeout: 10000 });
      await page.click('button:has-text("同步飞书多维表格")');
      await page.fill('input[placeholder^="基线编号"]', `BL-E2E-${uniqueTag}`);
      await page.fill('input[placeholder="飞书多维表格 App Token"]', `app_e2e_${uniqueTag}`);
      await page.fill('input[placeholder="数据表 Table ID"]', `tbl_e2e_${uniqueTag}`);
      await page.click('button:has-text("确认基线并写入多维表格")');
      await page.waitForSelector('text=基线已确认', { timeout: 10000 });

      // 3b. 用例人工编辑 + 执行前预检 + 修订历史 + 对话 Agent 提案修改（本轮新增 UI）
      console.log("==> [E2E 3b] Verifying case edit, preflight, revisions and case-edit Agent proposal UI");
      await page.click('button:has-text("测试用例列表")');
      const firstCaseRow = page.locator("tbody tr", { hasText: "AC-SMOKE-TITLE" }).first();
      await firstCaseRow.waitFor({ timeout: 10000 });
      await firstCaseRow.locator('button:has-text("编辑")').click();
      await page.waitForSelector("text=执行前校验通过", { timeout: 10000 });
      const editedTitle = `E2E 人工编辑标题 ${uniqueTag}`;
      await page.locator('label:has-text("用例标题") input').fill(editedTitle);
      await page.locator('label:has-text("修改原因") input').fill("E2E 人工编辑");
      await page.click('button:has-text("保存修订")');
      await page.waitForSelector("text=用例已更新为修订 2", { timeout: 10000 });
      const editedRow = page.locator("tbody tr", { hasText: editedTitle }).first();
      await editedRow.waitFor({ timeout: 10000 });
      await editedRow.locator("text=rev 2").waitFor({ timeout: 5000 });
      await editedRow.locator('button:has-text("修订")').click();
      await page.waitForSelector("text=用例修订历史", { timeout: 10000 });
      await page.waitForSelector("text=人工编辑", { timeout: 10000 });
      // 键盘可达：Esc 关闭抽屉，焦点回到触发按钮
      await page.keyboard.press("Escape");
      await page.locator('div[role="dialog"][aria-label="用例修订历史"]').waitFor({ state: "detached", timeout: 5000 });
      const focusedText = await page.evaluate(() => document.activeElement?.textContent ?? "");
      if (!focusedText.includes("修订")) {
        throw new Error(`Focus was not restored to the revisions trigger (got: ${focusedText})`);
      }

      // 对话修改：桩 Agent 指令 "新标题：..."，生成待确认提案后应用
      await page.click('button:has-text("对话修改用例")');
      await page.waitForSelector("text=对话修改测试用例（提案制）", { timeout: 10000 });
      const agentTitle = `E2E Agent 标题 ${uniqueTag}`;
      await page.fill('textarea[placeholder^="描述要修改的用例"]', `新标题：${agentTitle}`);
      await page.click('button:has-text("发送")');
      await page.waitForSelector("text=变更提案", { timeout: 15000 });
      await page.waitForSelector("text=待确认", { timeout: 5000 });
      await page.click('button:has-text("应用所选修改")');
      await page.locator('div[role="dialog"][aria-label="对话修改测试用例"]').locator("text=已应用").first().waitFor({ timeout: 10000 });
      await page.click('button[aria-label="关闭对话修改测试用例"]');
      await page.waitForSelector(`text=${agentTitle}`, { timeout: 10000 });

      // 4. Create real Playwright Web run via UI, wait for async-worker SSE completion, preview PNG evidence
      console.log("==> [E2E 4/5] Triggering real Web Playwright run via UI & verifying live SSE + PNG evidence");
      await page.click('button:has-text("测试运行与报告")');
      await page.waitForSelector('h2:has-text("测试运行与报告中心")', { timeout: 10000 });
      await page.click('button:has-text("发起 Web 回归运行")');
      await page.waitForSelector("#run-name", { timeout: 10000 });
      const e2eRunName = `E2E Real Chromium Run ${uniqueTag}`;
      await page.fill("#run-name", e2eRunName);
      // 仅选择本次导入并在 UI 中编辑过的两条用例，避免历史遗留已评审用例拖慢执行
      const checkedBoxes = page.locator('form input[type="checkbox"]:checked');
      for (let i = (await checkedBoxes.count()) - 1; i >= 0; i -= 1) {
        await checkedBoxes.nth(i).uncheck();
      }
      const runCaseCheckboxes = page
        .locator('label:has(input[type="checkbox"])', { hasText: agentTitle })
        .locator('input[type="checkbox"]');
      const runCaseCount = await runCaseCheckboxes.count();
      if (runCaseCount !== 2) {
        throw new Error(`Expected 2 edited cases in create-run drawer, got ${runCaseCount}`);
      }
      for (let i = 0; i < runCaseCount; i += 1) {
        await runCaseCheckboxes.nth(i).check();
      }
      await page.click('button:has-text("确认排队执行")');

      // Wait for async-worker to execute all frozen cases and push SSE completion
      await page.waitForFunction(
        (name) => {
          const heading = Array.from(document.querySelectorAll("h3")).find((el) =>
            (el.textContent || "").includes(name),
          );
          return Boolean(heading?.parentElement?.innerText.includes("已完成"));
        },
        e2eRunName,
        { timeout: 60000 },
      );

      // Load authorized PNG evidence image directly from MinIO through api-orchestrator
      await page.waitForSelector('img[alt*="证明截图"]', { timeout: 15000 });
      const imgLoaded = await page
        .locator('img[alt*="证明截图"]')
        .first()
        .evaluate((img) => img.complete && img.naturalWidth > 0);
      if (!imgLoaded) {
        throw new Error("Authorized Playwright screenshot image did not render");
      }

      // 5. Register a trusted CI release candidate & verify Delivery & Release Gate report-mode view
      console.log("==> [E2E 5/5] Verifying Delivery & Release Gate report-mode view with CI candidate");
      const maintLoginRes = await fetch("http://127.0.0.1:18080/api/v1/auth/login", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ email: "maintainer@pilot.local", password: "DevPass123!" }),
      });
      if (!maintLoginRes.ok) {
        throw new Error(`Maintainer API login failed (${maintLoginRes.status})`);
      }
      const maintToken = (await maintLoginRes.json()).data.access_token;
      const baselinesRes = await fetch(
        "http://127.0.0.1:18080/api/v1/projects/prj_web_pilot/requirement-baselines",
        { headers: { Authorization: `Bearer ${maintToken}` } },
      );
      if (!baselinesRes.ok) {
        throw new Error(`List baselines failed (${baselinesRes.status})`);
      }
      const baselines = (await baselinesRes.json()).data;
      const approvedBaseline = baselines.find((b) => b.status === "approved");
      if (!approvedBaseline) {
        throw new Error("Expected at least one approved baseline after E2E step 3");
      }

      const candidateRes = await fetch(
        "http://127.0.0.1:18080/api/v1/projects/prj_web_pilot/release-candidates",
        {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-API-Key": "wbk_dev_ci_web_pilot_local_key_01",
          },
          body: JSON.stringify({
            registration_key: `e2e_rc_${uniqueTag}`,
            baseline_id: approvedBaseline.id,
            repo_id: "gitlab/pilot-web",
            pipeline_id: `pipe-e2e-${uniqueTag}`,
            commit_sha: "e2e00112233445566778899aabbccddeeff00112",
            artifact_digest:
              "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            environment_version: "test-v1",
            required_case_ids: ["tc_fixture_title", "tc_fixture_health"],
            policy_version: "v1",
          }),
        },
      );
      if (!candidateRes.ok) {
        const body = await candidateRes.text();
        throw new Error(`CI candidate registration failed (${candidateRes.status}): ${body}`);
      }

      await page.click('button:has-text("交付与质量")');
      await page.waitForSelector('h2:has-text("交付与质量门禁")', { timeout: 10000 });
      await page.waitForSelector('text=报告模式 · 未设为 CI 必选阻断', { timeout: 10000 });
      await page.waitForSelector('text=未部署（报告不冒充部署）', { timeout: 10000 });
      await page.waitForSelector('button:has-text("重新评估门禁")', { timeout: 10000 });

      // 6. Personal Feishu Bot UI & Step-Up verification
      console.log("==> [E2E 6/7] Verifying Personal Feishu Bot settings page & Step-Up re-auth");
      await page.click('button:has-text("个人飞书机器人")');
      await page.waitForSelector('h2:has-text("个人飞书机器人")', { timeout: 10000 });
      await page.fill("#stepup-password", "DevPass123!");
      await page.click('button:has-text("验证身份")');
      await page.waitForSelector('text=已完成近期身份再验证', { timeout: 10000 });

      // 7. Enterprise Cloud Model Management 3-tab UI (admin visible, non-admin hidden)
      console.log("==> [E2E 7/11] Verifying Enterprise Model Management 3-tab UI");
      await page.click('button:has-text("模型管理")');
      await page.waitForSelector('h2:has-text("云端模型管理")', { timeout: 10000 });
      await page.click('button:has-text("供应商连接")');
      await page.waitForSelector('button:has-text("添加供应商")', { timeout: 10000 });
      await page.click('button:has-text("默认路由")');
      await page.waitForSelector('text=对话编排', { timeout: 10000 });
      await page.waitForSelector('text=向量检索', { timeout: 10000 });

      // 8. Overview + Cmd/Ctrl+K Command Palette -> Unified Inbox
      console.log("==> [E2E 8/11] Verifying Project Overview, Cmd/Ctrl+K palette & Unified Inbox");
      await page.click('nav button:has-text("工作台概览")');
      await page.waitForSelector('h2:has-text("工作台概览")', { timeout: 10000 });
      await page.click('button[aria-label="打开快捷命令面板"]');
      await page.waitForSelector('div[aria-label="快捷命令面板"]', { timeout: 5000 });
      await page.fill('div[aria-label="快捷命令面板"] input', "待办");
      await page.keyboard.press("Enter");
      await page.waitForSelector('h2:has-text("我的待办中心")', { timeout: 10000 });

      // 9. Edge Nodes pairing token + Real edge-daemon WSS tunnel + Device enrollment & live viewport control
      console.log("==> [E2E 9/12] Verifying Edge Nodes pairing, live edge-daemon tunnel & viewport control lease");
      await page.click('nav button:has-text("边缘节点")');
      await page.waitForSelector('h2:has-text("边缘节点与设备拓扑管理")', { timeout: 10000 });
      await page.click('button:has-text("签发配对令牌")');
      await page.fill("#edge-node-hostname", `e2e-edge-mac-${uniqueTag}`);
      await page.click('button:has-text("立即签发")');
      await page.waitForSelector('text=一次性节点配对凭据', { timeout: 10000 });

      // 读取一次性配对令牌并拉起真实的 edge-daemon 出站连接 tunnel-gateway
      const issuedCodes = await page.locator("code").allInnerTexts();
      const rawEdgeToken = issuedCodes.find((t) => t.trim().startsWith("eak_"))?.trim();
      if (!rawEdgeToken) {
        throw new Error("Could not extract issued edge pairing token from UI");
      }
      const edgeProc = spawn(
        "./target/debug/edge-daemon",
        [
          "--gateway-url",
          "ws://127.0.0.1:18081",
          "--hostname",
          `e2e-edge-mac-${uniqueTag}`,
        ],
        {
          stdio: ["ignore", "pipe", "pipe"],
          env: {
            ...process.env,
            WORKBENCH_EDGE_TOKEN: rawEdgeToken,
          },
        },
      );
      attachLog(edgeProc, logs.edge);
      children.push(edgeProc);

      // 等待 tunnel-gateway 报告已连接边缘节点数 >= 1
      for (let i = 0; i < 30; i += 1) {
        const h = await (await fetch("http://127.0.0.1:18081/healthz")).json();
        if (h?.data?.connected_edge_agents >= 1) {
          break;
        }
        await new Promise((r) => setTimeout(r, 150));
      }

      await page.click('nav button:has-text("设备管理")');
      await page.waitForSelector('h2:has-text("实时生效设备管理")', { timeout: 10000 });
      // 由在线边缘节点实时检测本机 Chromium（Playwright）槽位，再在 UI 中确认纳管
      const discoveryRow = page
        .locator("div.rounded-lg", { hasText: `所属节点：e2e-edge-mac-${uniqueTag}` })
        .filter({ hasText: "Chromium" })
        .first();
      for (let i = 0; i < 10; i += 1) {
        await page.click('button:has-text("检测设备")');
        await page.waitForSelector('button:has-text("检测设备")', { timeout: 15000 });
        if (await discoveryRow.count()) break;
        await new Promise((r) => setTimeout(r, 1000));
      }
      await discoveryRow.locator('button:has-text("确认纳管")').click();
      await page.waitForSelector('text=已按规范命名纳管实时设备', { timeout: 10000 });
      await page.waitForSelector('text=实时在线可用', { timeout: 10000 });

      // 打开只读投屏 -> 校验帧加载 + 只读态锁定输入 + 真实局域网 WebRTC P2P H.264 60fps 解码 -> 升级独占控制 -> 点击画布 -> 归还并边缘洗消
      await page.locator('button:has-text("只读投屏")').first().click();
      await page.waitForSelector('text=只读投屏观摩（未持控制权）', { timeout: 10000 });
      await page.waitForSelector('img[alt^="设备实时画面"]', { timeout: 10000 });
      await page.click('button:has-text("协商 WebRTC P2P")');
      await page.waitForSelector('text=WebRTC P2P H.264', { timeout: 15000 });
      await page.waitForFunction(
        () => {
          const el = document.querySelector('[data-testid="webrtc-live-stats"]');
          if (!el) return false;
          const text = el.textContent || "";
          const m = text.match(/已解码\s+(\d+)\s+帧/);
          return text.includes("H264") && m && Number(m[1]) > 0;
        },
        undefined,
        { timeout: 15000 },
      );
      const webrtcStatsLine = await page.locator('[data-testid="webrtc-live-stats"]').innerText();
      console.log("    [WebRTC P2P H.264 Verified]", webrtcStatsLine);

      await page.click('button:has-text("申请 30 分钟独占控制")');
      await page.waitForSelector('text=已确认控制权（可交互）', { timeout: 10000 });
      await page.locator('[data-testid="viewport-canvas"]').click({ position: { x: 160, y: 240 } });
      await page.waitForFunction(
        () => {
          const text = document.body.innerText || "";
          return (
            text.includes("已执行指针操作 tap") ||
            text.includes("[ADB 真机] 已点击真实像素") ||
            text.includes("[本机浏览器]")
          );
        },
        undefined,
        { timeout: 10000 },
      );

      await page.click('button:has-text("归还并触发边缘清理")');
      await page.waitForSelector('text=已发起租约归还', { timeout: 10000 });
      await page.click('button[aria-label="关闭投屏控制抽屉"]');

      // 10. AI Hub: SKILL + MCP + Agent Studio Dry-Run
      console.log("==> [E2E 10/11] Verifying AI Hub (SKILL, MCP & Agent Studio Dry-Run)");
      await page.click('nav button:has-text("SKILL 技能库")');
      await page.waitForSelector('h2:has-text("SKILL 技能知识库")', { timeout: 10000 });
      await page.click('button:has-text("新建 SKILL")');
      await page.fill("#skill-name-input", `E2E 502 排障规范 ${uniqueTag}`);
      await page.click('button:has-text("保存 SKILL")');
      await page.waitForSelector(`text=E2E 502 排障规范 ${uniqueTag}`, { timeout: 10000 });

      await page.click('nav button:has-text("MCP 服务")');
      await page.waitForSelector('h2:has-text("MCP 工具服务与安全边界")', { timeout: 10000 });
      await page.click('button:has-text("注册 MCP 服务")');
      await page.fill("#mcp-name-input", `e2e-k8s-${uniqueTag}`);
      await page.fill("#mcp-endpoint-input", "https://mcp.e2e.local/sse");
      await page.click('button:has-text("保存配置")');
      await page.waitForSelector(`text=e2e-k8s-${uniqueTag}`, { timeout: 10000 });

      await page.click('nav button:has-text("Agent 智能体")');
      await page.waitForSelector('h2:has-text("Agent 智能体中心")', { timeout: 10000 });
      await page.click('button:has-text("新建 Agent")');
      await page.fill("#agent-studio-name", `E2E Studio 智能体 ${uniqueTag}`);
      await page.click('button:has-text("保存 Agent")');
      await page.waitForSelector('text=可直接在右侧沙箱执行调试', { timeout: 10000 });
      await page.click('button:has-text("执行沙箱调试")');
      await page.waitForSelector('text=确定性沙箱推演', { timeout: 10000 });

      // 11. System Settings (Project Members & Audit Log Hash Chain Verify) + Non-Admin Isolation
      console.log("==> [E2E 11/11] Verifying System Settings (Audit Hash Chain) & Non-Admin Isolation");
      await page.click('nav button:has-text("系统设置")');
      await page.waitForSelector('h2:has-text("系统设置与安全治理")', { timeout: 10000 });
      await page.click('button:has-text("审计日志与防篡改校验")');
      await page.waitForSelector('text=哈希链完整性校验通过', { timeout: 10000 });

      // Switch to non-admin member a@pilot.local -> must NOT see 模型管理 or 系统设置
      await page.click('button:has-text("退出登录")');
      await page.waitForSelector("#login-email", { timeout: 10000 });
      await page.fill("#login-email", "a@pilot.local");
      await page.fill("#login-password", "DevPass123!");
      await page.click('button:has-text("登录工作台")');
      await page.waitForSelector('h2:has-text("测试运行与报告中心")', { timeout: 10000 });
      const nonAdminModelNav = await page.locator('nav button:has-text("模型管理")').count();
      const nonAdminSettingsNav = await page.locator('nav button:has-text("系统设置")').count();
      if (nonAdminModelNav !== 0 || nonAdminSettingsNav !== 0) {
        throw new Error(
          `Non-admin user unexpectedly saw admin nav items (model=${nonAdminModelNav}, settings=${nonAdminSettingsNav})`,
        );
      }
      // Also verify Cmd/Ctrl+K palette hides admin items from non-admin
      await page.click('button[aria-label="打开快捷命令面板"]');
      await page.waitForSelector('div[aria-label="快捷命令面板"]', { timeout: 5000 });
      const paletteText = await page.locator('div[aria-label="快捷命令面板"]').innerText();
      if (paletteText.includes("模型管理") || paletteText.includes("系统设置")) {
        throw new Error("Non-admin Cmd/Ctrl+K palette exposed admin routes!");
      }
      await page.keyboard.press("Escape");

      // Ensure private Agent/SKILL/MCP created by maintainer are NOT visible to a@pilot.local
      await page.click('nav button:has-text("Agent 智能体")');
      await page.waitForSelector('h2:has-text("Agent 智能体中心")', { timeout: 10000 });
      const aAgentBody = await page.locator("main").innerText();
      if (aAgentBody.includes(`E2E Studio 智能体 ${uniqueTag}`)) {
        throw new Error("Privacy violation: a@pilot.local saw maintainer's private Agent!");
      }

      await context.close();
    } finally {
      await browser.close();
    }

    console.log("==> P0-06 Full-Stack Browser E2E Verification PASSED");
  } catch (err) {
    console.error("--- api-orchestrator log tail ---\n" + logs.api.join(""));
    console.error("--- tunnel-gateway log tail ---\n" + logs.tunnel.join(""));
    console.error("--- edge-daemon log tail ---\n" + logs.edge.join(""));
    console.error("--- async-worker log tail ---\n" + logs.worker.join(""));
    console.error("--- vite log tail ---\n" + logs.vite.join(""));
    throw err;
  } finally {
    cleanup();
  }
}

main().catch((err) => {
  console.error("E2E FAILED:", err);
  process.exit(1);
});
