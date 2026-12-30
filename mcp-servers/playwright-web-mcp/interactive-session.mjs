#!/usr/bin/env node
/**
 * 持久化交互式 Playwright Web UI 自动化会话驱动（同步运行于 ~/ai-workbench/scripts/builtin/interactive-session.mjs）。
 * 专供阶段二「UI 自动化造数（如备授课 Web 教师端）」与跨系统 Web 交互使用：
 * - 通过 stdin/stdout 行分隔 JSON-Lines 维持单个 Chromium 会话，完整保留登录 Cookie、LocalStorage 与当前页面；
 * - 每步自动抽取最多 120 个可见可交互 DOM 元素（w1..w120，密码框值严格脱敏），并捕获受控 JPEG 截图落盘至 ~/ai-workbench/artifacts/；
 * - 零 AI 推理、零模型密钥、严禁回显输入明文密码。
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

function loadPlaywrightCore() {
  const req = createRequire(import.meta.url);
  const scriptDir = path.dirname(fileURLToPath(import.meta.url));
  const candidates = [
    process.env.WORKBENCH_PLAYWRIGHT_CORE_PATH,
    path.join(scriptDir, "node_modules", "playwright-core"),
  ].filter(Boolean);

  for (const candidate of candidates) {
    try {
      return req(candidate);
    } catch {
      // try next candidate
    }
  }
  return req("playwright-core");
}

const { chromium } = loadPlaywrightCore();

function findChromiumExecutable() {
  if (process.env.CHROMIUM_EXECUTABLE_PATH && fs.existsSync(process.env.CHROMIUM_EXECUTABLE_PATH)) {
    return process.env.CHROMIUM_EXECUTABLE_PATH;
  }

  const cacheDir = path.join(os.homedir(), "Library", "Caches", "ms-playwright");
  if (fs.existsSync(cacheDir)) {
    const entries = fs
      .readdirSync(cacheDir)
      .filter((d) => d.startsWith("chromium-"))
      .sort()
      .reverse();
    for (const dir of entries) {
      const candidates = [
        path.join(
          cacheDir,
          dir,
          "chrome-mac-arm64",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing"
        ),
        path.join(cacheDir, dir, "chrome-mac", "Chromium.app", "Contents", "MacOS", "Chromium"),
        path.join(cacheDir, dir, "chrome-linux", "chrome"),
      ];
      for (const candidate of candidates) {
        if (fs.existsSync(candidate)) {
          return candidate;
        }
      }
    }
  }

  const macChrome = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
  if (fs.existsSync(macChrome)) {
    return macChrome;
  }
  return undefined;
}

function isPathInsideDir(targetPath, allowedDir) {
  if (!allowedDir) return true;
  const resolvedBase = fs.realpathSync(allowedDir);
  const resolvedTarget = path.resolve(targetPath);
  return resolvedTarget === resolvedBase || resolvedTarget.startsWith(resolvedBase + path.sep);
}

function validateHttpUrl(rawUrl) {
  try {
    const u = new URL(rawUrl);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

const allowedOutDir = process.env.WORKBENCH_ALLOWED_OUTPUT_DIR || "";
const headless = process.env.WORKBENCH_WEB_HEADLESS !== "false";
const viewportW = Number(process.env.WORKBENCH_WEB_VIEWPORT_W || 1366);
const viewportH = Number(process.env.WORKBENCH_WEB_VIEWPORT_H || 840);

let browser = null;
let context = null;
let page = null;
let lastElements = new Map();

async function ensureBrowser() {
  if (browser && context && page && !page.isClosed()) {
    return;
  }
  const executablePath = findChromiumExecutable();
  browser = await chromium.launch({
    headless,
    executablePath,
    args: ["--no-sandbox", "--disable-gpu", "--disable-blink-features=AutomationControlled"],
  });
  context = await browser.newContext({
    viewport: { width: viewportW, height: viewportH },
    ignoreHTTPSErrors: true,
    locale: "zh-CN",
  });
  // 自动切换到新弹出标签页（例如备授课点开新窗口）
  context.on("page", (newPage) => {
    page = newPage;
    page.setDefaultTimeout(15000);
  });
  page = await context.newPage();
  page.setDefaultTimeout(15000);
}

async function captureObservation(screenshotPath) {
  await ensureBrowser();
  // 如果当前页已关闭，自动切回最后一个存活页面
  if (page.isClosed()) {
    const openPages = context.pages().filter((p) => !p.isClosed());
    page = openPages.length > 0 ? openPages[openPages.length - 1] : await context.newPage();
  }

  let domSnapshot = { elements: [], body_text: "", width: viewportW, height: viewportH };
  try {
    domSnapshot = await page.evaluate(() => {
      // 清除上一帧残留的 data-aiw-ref，防止已关闭的浮层/弹窗节点仍占着旧 w1/w2 导致 .first() 命中隐藏元素
      for (const old of document.querySelectorAll("[data-aiw-ref]")) {
        old.removeAttribute("data-aiw-ref");
      }
      const vw = window.innerWidth || 1366;
      const vh = window.innerHeight || 840;
      // 优先采集当前处于打开状态的浮层/下拉菜单选项（NaiveUI / ElementPlus / AntD / ARIA），
      // 避免被主页面大量元素挤出 120 槽位上限。
      const popupOptionSelector = [
        ".n-base-select-option",
        ".n-dropdown-option",
        ".n-cascader-option",
        ".el-select-dropdown__item",
        ".ant-select-item-option",
        "[role='option']",
        "[role='menuitem']",
      ].join(",");
      const selector = [
        "a[href]",
        "button",
        "input",
        "textarea",
        "select",
        "[role='button']",
        "[role='tab']",
        "[role='checkbox']",
        "[role='radio']",
        "[role='switch']",
        "[contenteditable='true']",
        "[tabindex]:not([tabindex='-1'])",
      ].join(",");

      const candidates = [
        ...Array.from(document.querySelectorAll(popupOptionSelector)),
        ...Array.from(document.querySelectorAll(selector)),
      ];
      const seen = new Set();
      const elements = [];
      let idx = 0;

      const tryAddElement = (el) => {
        if (elements.length >= 120) return;
        if (seen.has(el)) return;
        seen.add(el);

        if (
          typeof el.checkVisibility === "function" &&
          !el.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true })
        ) {
          return;
        }
        const style = window.getComputedStyle(el);
        if (
          style.display === "none" ||
          style.visibility === "hidden" ||
          Number(style.opacity || "1") < 0.05 ||
          (el.offsetParent === null && style.position !== "fixed" && style.position !== "sticky")
        ) {
          return;
        }
        const rect = el.getBoundingClientRect();
        if (rect.width < 4 || rect.height < 4) return;
        if (rect.bottom < 0 || rect.top > vh + 120 || rect.right < 0 || rect.left > vw + 120) {
          return;
        }

        idx += 1;
        const refId = `w${idx}`;
        el.setAttribute("data-aiw-ref", refId);

        const tag = el.tagName.toLowerCase();
        const inputType = (el.getAttribute("type") || "").toLowerCase();
        const isPassword =
          tag === "input" &&
          (inputType === "password" ||
            (el.getAttribute("name") || "").toLowerCase().includes("pass") ||
            (el.getAttribute("placeholder") || "").includes("密码"));

        let value = "";
        if (tag === "input" || tag === "textarea" || tag === "select") {
          const rawVal = String(el.value || "");
          value = isPassword ? (rawVal ? "[REDACTED_PASSWORD]" : "") : rawVal.slice(0, 80);
        }

        const rawText = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
        const aria = (el.getAttribute("aria-label") || "").trim();
        const placeholder = (el.getAttribute("placeholder") || "").trim();
        const role = (el.getAttribute("role") || (inputType ? `${tag}:${inputType}` : tag)).trim();
        const disabled = Boolean(el.disabled || el.getAttribute("aria-disabled") === "true");

        const cx = Math.max(0, Math.min(1, (rect.left + rect.width / 2) / vw));
        const cy = Math.max(0, Math.min(1, (rect.top + rect.height / 2) / vh));

        elements.push({
          ref_id: refId,
          tag,
          role,
          text: rawText.slice(0, 80),
          placeholder: placeholder.slice(0, 60),
          aria_label: aria.slice(0, 60),
          value,
          disabled,
          center_x: Number(cx.toFixed(4)),
          center_y: Number(cy.toFixed(4)),
          bounds: [
            Math.round(rect.left),
            Math.round(rect.top),
            Math.round(rect.right),
            Math.round(rect.bottom),
          ],
        });
      };

      for (const el of candidates) {
        tryAddElement(el);
      }

      // 补充 Ant Design / ElementUI / Vue 中常见的 cursor:pointer 可点击菜单/标签/卡片项
      if (elements.length < 110) {
        const extra = document.querySelectorAll("div, span, li, label, p");
        for (const el of extra) {
          if (elements.length >= 120) break;
          if (seen.has(el)) continue;
          const style = window.getComputedStyle(el);
          if (style.cursor !== "pointer") continue;
          if (el.children.length > 3) continue;
          const txt = (el.innerText || el.textContent || "").replace(/\s+/g, " ").trim();
          if (!txt || txt.length > 42) continue;
          const rect = el.getBoundingClientRect();
          if (rect.width > vw * 0.7 || rect.height > vh * 0.35) continue;
          tryAddElement(el);
        }
      }

      const bodyText = (document.body?.innerText || "").replace(/\s+/g, " ").trim().slice(0, 1400);
      return { elements, body_text: bodyText, width: vw, height: vh };
    });
  } catch {
    // 页面正在导航时允许回退空列表
  }

  lastElements = new Map();
  for (const el of domSnapshot.elements) {
    lastElements.set(el.ref_id, el);
  }

  let imageB64 = "";
  let savedPath = null;
  try {
    const buf = await page.screenshot({ type: "jpeg", quality: 78, fullPage: false });
    imageB64 = buf.toString("base64");
    if (screenshotPath && (!allowedOutDir || isPathInsideDir(screenshotPath, allowedOutDir))) {
      fs.mkdirSync(path.dirname(screenshotPath), { recursive: true });
      fs.writeFileSync(screenshotPath, buf);
      savedPath = screenshotPath;
    }
  } catch {
    // screenshot optional if page transitioning
  }

  let title = "";
  try {
    title = await page.title();
  } catch {
    title = "";
  }

  return {
    url: page.url(),
    title,
    width: domSnapshot.width,
    height: domSnapshot.height,
    mime_type: "image/jpeg",
    image_b64: imageB64,
    screenshot_path: savedPath,
    elements: domSnapshot.elements,
    body_text: domSnapshot.body_text,
  };
}

async function resolveLocator(cmd) {
  if (cmd.ref_id && typeof cmd.ref_id === "string" && cmd.ref_id.trim()) {
    const loc = page.locator(`[data-aiw-ref="${cmd.ref_id.trim()}"]`).first();
    if ((await loc.count()) > 0) {
      return loc;
    }
  }
  if (cmd.selector && typeof cmd.selector === "string" && cmd.selector.trim()) {
    return page.locator(cmd.selector.trim()).first();
  }
  if (cmd.match_text && typeof cmd.match_text === "string" && cmd.match_text.trim()) {
    const txt = cmd.match_text.trim();
    // 若当前打开了下拉/浮层菜单，优先命中可见浮层中的匹配选项，避免误点页面底层静态文本
    const popupSel =
      ".n-base-select-option, .n-dropdown-option, .n-cascader-option, .el-select-dropdown__item, .ant-select-item-option, [role='option'], [role='menuitem']";
    const popupExact = page.locator(popupSel).filter({ hasText: txt });
    const popupCount = await popupExact.count().catch(() => 0);
    for (let i = 0; i < Math.min(popupCount, 8); i++) {
      const cand = popupExact.nth(i);
      if (await cand.isVisible().catch(() => false)) {
        return cand;
      }
    }
    const visMatch = page.getByText(txt, { exact: false }).locator("visible=true").first();
    if ((await visMatch.count().catch(() => 0)) > 0) {
      return visMatch;
    }
    return page.getByText(txt, { exact: false }).first();
  }
  return null;
}

async function handleCommand(cmd) {
  const action = String(cmd.action || "observe");
  const screenshotPath = cmd.screenshot_path || null;

  if (action === "close") {
    if (browser) {
      await browser.close().catch(() => {});
      browser = null;
      context = null;
      page = null;
    }
    return { ok: true, summary: "Playwright 会话已关闭", closed: true };
  }

  await ensureBrowser();

  let summary = "";
  let ok = true;

  try {
    if (action === "navigate") {
      const url = String(cmd.url || "").trim();
      if (!validateHttpUrl(url)) {
        throw new Error(`非法 URL（仅允许 http/https）：${url}`);
      }
      const resp = await page.goto(url, { waitUntil: "domcontentloaded", timeout: 25000 });
      await page.waitForTimeout(800);
      summary = `已打开 ${page.url()} (HTTP ${resp ? resp.status() : 0})`;
    } else if (action === "observe") {
      summary = `已采集页面 ${page.url()}`;
    } else if (action === "click") {
      const loc = await resolveLocator(cmd);
      if (loc) {
        await loc.scrollIntoViewIfNeeded({ timeout: 3000 }).catch(() => {});
        try {
          await loc.click({ timeout: 3500 });
          summary = `已点击元素 ${cmd.ref_id || cmd.selector || cmd.match_text}`;
        } catch (clickErr) {
          // 兼容 NaiveUI / AntDesign 下拉遮罩层（如 .n-base-selection-input）拦截标准 click：回退 force click 或中心坐标点击
          const box = await loc.boundingBox().catch(() => null);
          if (box && box.width > 0 && box.height > 0) {
            await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2);
            summary = `已坐标点击元素 ${cmd.ref_id || cmd.selector || cmd.match_text} (穿透遮罩)`;
          } else {
            await loc.click({ force: true, timeout: 3000 });
            summary = `已强制点击元素 ${cmd.ref_id || cmd.selector || cmd.match_text}`;
          }
        }
      } else if (typeof cmd.x === "number" && typeof cmd.y === "number") {
        const px = Math.round(Math.max(0, Math.min(1, cmd.x)) * viewportW);
        const py = Math.round(Math.max(0, Math.min(1, cmd.y)) * viewportH);
        await page.mouse.click(px, py);
        summary = `已点击坐标 (${px}, ${py})`;
      } else {
        throw new Error("click 动作需要提供 ref_id、selector 或 (x, y) 坐标");
      }
      await page.waitForTimeout(650);
    } else if (action === "fill") {
      const text = String(cmd.text ?? "");
      const clearFirst = cmd.clear_first !== false;
      const loc = await resolveLocator(cmd);
      if (loc) {
        await loc.scrollIntoViewIfNeeded({ timeout: 4000 }).catch(() => {});
        await loc.click({ timeout: 6000 });
        if (clearFirst) {
          await loc.fill(text, { timeout: 6000 });
        } else {
          await loc.type(text, { delay: 20 });
        }
        summary = `已向 ${cmd.ref_id || cmd.selector} 输入 ${text.length} 字符`;
      } else if (typeof cmd.x === "number" && typeof cmd.y === "number") {
        const px = Math.round(Math.max(0, Math.min(1, cmd.x)) * viewportW);
        const py = Math.round(Math.max(0, Math.min(1, cmd.y)) * viewportH);
        await page.mouse.click(px, py);
        if (clearFirst) {
          await page.keyboard.press(process.platform === "darwin" ? "Meta+A" : "Control+A");
          await page.keyboard.press("Backspace");
        }
        await page.keyboard.type(text, { delay: 20 });
        summary = `已向坐标 (${px}, ${py}) 输入 ${text.length} 字符`;
      } else {
        throw new Error("fill 动作需要提供 ref_id、selector 或 (x, y) 坐标");
      }
      if (cmd.submit) {
        await page.keyboard.press("Enter");
      }
      await page.waitForTimeout(450);
    } else if (action === "select_option") {
      const loc = await resolveLocator(cmd);
      if (!loc) {
        throw new Error("select_option 动作需要提供 ref_id 或 selector");
      }
      const val = String(cmd.value ?? cmd.label ?? "");
      await loc.selectOption(cmd.label ? { label: String(cmd.label) } : val, { timeout: 6000 });
      await page.waitForTimeout(400);
      summary = `已选择下拉项 ${val}`;
    } else if (action === "press") {
      const key = String(cmd.key || "Enter");
      await page.keyboard.press(key);
      await page.waitForTimeout(450);
      summary = `已按下按键 ${key}`;
    } else if (action === "scroll") {
      const dx = Number(cmd.dx || 0);
      const dy = Number(cmd.dy || 480);
      await page.mouse.wheel(dx, dy);
      await page.waitForTimeout(450);
      summary = `已滚动页面 (${dx}, ${dy})`;
    } else if (action === "wait") {
      const ms = Math.max(100, Math.min(10000, Number(cmd.wait_ms || 1200)));
      await page.waitForTimeout(ms);
      summary = `已等待 ${ms}ms`;
    } else {
      throw new Error(`不支持的 Web UI 动作：${action}`);
    }
  } catch (err) {
    ok = false;
    summary = err instanceof Error ? err.message : String(err);
  }

  const screen = await captureObservation(screenshotPath);
  return { ok, summary, screen };
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", async (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let cmd;
  try {
    cmd = JSON.parse(trimmed);
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, summary: `JSON 解析失败: ${err}` }) + "\n");
    return;
  }
  const resp = await handleCommand(cmd);
  process.stdout.write(JSON.stringify(resp) + "\n");
  if (resp.closed) {
    rl.close();
    process.exit(0);
  }
});

rl.on("close", async () => {
  if (browser) {
    await browser.close().catch(() => {});
  }
  process.exit(0);
});
