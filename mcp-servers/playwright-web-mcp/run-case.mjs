#!/usr/bin/env node
/**
 * 确定性 Playwright Web 用例执行器（同步运行于 ~/ai-workbench/scripts/builtin/run-case.mjs）。
 * 原则：零 AI 决策、零模型密钥；仅执行受控步骤与确定性断言，
 * 严格限制截图输出在 ~/ai-workbench/artifacts 内并输出 JSON 结果。
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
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

function isUrlAllowed(rawUrl, allowedHosts) {
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    return false;
  }
  if (!allowedHosts || allowedHosts.length === 0) {
    return parsed.hostname === "127.0.0.1" || parsed.hostname === "localhost";
  }
  return allowedHosts.includes(parsed.hostname) || allowedHosts.includes(parsed.host);
}

function isPathInsideDir(targetPath, allowedDir) {
  if (!allowedDir) return true;
  const resolvedBase = fs.realpathSync(allowedDir);
  const resolvedTarget = path.resolve(targetPath);
  return resolvedTarget === resolvedBase || resolvedTarget.startsWith(resolvedBase + path.sep);
}

async function readStdin() {
  const chunks = [];
  for await (const chunk of process.stdin) {
    chunks.push(chunk);
  }
  return Buffer.concat(chunks).toString("utf8");
}

async function main() {
  const rawInput = await readStdin();
  const input = JSON.parse(rawInput);

  const {
    target_url: targetUrl,
    assertion,
    screenshot_path: screenshotPath,
    allowed_hosts: allowedHosts = ["127.0.0.1", "localhost"],
    timeout_ms: timeoutMs = 15000,
  } = input;

  if (!isUrlAllowed(targetUrl, allowedHosts)) {
    process.stdout.write(
      JSON.stringify({
        ok: false,
        outcome: "failed",
        verdict_reason: `target url rejected by domain allowlist: ${targetUrl}`,
        screenshot_path: null,
        environment_fingerprint: null,
      }) + "\n"
    );
    process.exit(0);
  }

  const allowedOutDir = process.env.WORKBENCH_ALLOWED_OUTPUT_DIR || "";
  if (screenshotPath && allowedOutDir && !isPathInsideDir(screenshotPath, allowedOutDir)) {
    process.stdout.write(
      JSON.stringify({
        ok: false,
        outcome: "failed",
        verdict_reason: "screenshot path rejected: must reside inside ~/ai-workbench/artifacts",
        screenshot_path: null,
        environment_fingerprint: null,
      }) + "\n"
    );
    process.exit(0);
  }

  const executablePath = findChromiumExecutable();
  const browser = await chromium.launch({
    headless: true,
    executablePath,
    args: ["--no-sandbox", "--disable-gpu"],
  });

  let outcome = "failed";
  let verdictReason = "unknown assertion";
  let environmentFingerprint = null;
  let capturedPath = null;

  try {
    const context = await browser.newContext({
      viewport: { width: 1280, height: 720 },
    });
    const page = await context.newPage();
    page.setDefaultTimeout(timeoutMs);

    const resp = await page.goto(targetUrl, { waitUntil: "domcontentloaded", timeout: timeoutMs });
    const status = resp ? resp.status() : 0;
    const headerEnvVersion = resp ? resp.headers()["x-workbench-env-version"] ?? null : null;
    const headerArtifactDigest = resp ? resp.headers()["x-workbench-artifact-digest"] ?? null : null;

    environmentFingerprint = {
      http_status: status,
      env_version_header: headerEnvVersion,
      artifact_digest_header: headerArtifactDigest,
      browser_version: browser.version(),
    };

    if (typeof assertion === "string" && assertion.startsWith("title_equals:")) {
      const expectedTitle = assertion.slice("title_equals:".length);
      const actualTitle = await page.title();
      if (actualTitle === expectedTitle) {
        outcome = "passed";
        verdictReason = `title matched '${expectedTitle}'`;
      } else {
        outcome = "failed";
        verdictReason = `title mismatch: expected '${expectedTitle}', got '${actualTitle}'`;
      }
    } else if (typeof assertion === "string" && assertion.startsWith("visible_text:")) {
      const expectedText = assertion.slice("visible_text:".length);
      const bodyText = await page.locator("body").innerText();
      if (bodyText.includes(expectedText)) {
        outcome = "passed";
        verdictReason = `visible text contained '${expectedText}'`;
      } else {
        outcome = "failed";
        verdictReason = `visible text did not contain '${expectedText}'`;
      }
    } else if (assertion === "status_ok") {
      if (status >= 200 && status < 400) {
        outcome = "passed";
        verdictReason = `status ok (${status})`;
      } else {
        outcome = "failed";
        verdictReason = `status check failed: expected 2xx/3xx, got ${status}`;
      }
    } else if (typeof assertion === "string" && assertion.startsWith("url_contains:")) {
      const expectedUrlPart = assertion.slice("url_contains:".length);
      const actualUrl = page.url();
      if (actualUrl.includes(expectedUrlPart)) {
        outcome = "passed";
        verdictReason = `url contained '${expectedUrlPart}'`;
      } else {
        outcome = "failed";
        verdictReason = `url mismatch: expected to contain '${expectedUrlPart}', got '${actualUrl}'`;
      }
    } else {
      outcome = "failed";
      verdictReason = `unsupported deterministic assertion '${assertion}'`;
    }

    if (screenshotPath) {
      fs.mkdirSync(path.dirname(screenshotPath), { recursive: true });
      await page.screenshot({ path: screenshotPath, type: "png", fullPage: false });
      capturedPath = screenshotPath;
    }

    await context.close();
  } catch (err) {
    outcome = "failed";
    verdictReason = `playwright execution error: ${err instanceof Error ? err.message : String(err)}`;
  } finally {
    await browser.close();
  }

  process.stdout.write(
    JSON.stringify({
      ok: outcome === "passed",
      outcome,
      verdict_reason: verdictReason,
      screenshot_path: capturedPath,
      environment_fingerprint: environmentFingerprint,
    }) + "\n"
  );
}

main().catch((err) => {
  process.stderr.write(`fatal: ${err instanceof Error ? err.stack : String(err)}\n`);
  process.exit(1);
});
