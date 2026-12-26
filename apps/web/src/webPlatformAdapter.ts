import type { PlatformAdapter } from "@ai-workbench/workbench-ui";

/**
 * 远端 Web 壳层适配器（04 专册 §2.2 & frontend.md 规范）。
 * 访问令牌仅驻留页面内存，严禁写入 localStorage / sessionStorage；刷新依赖 HttpOnly Cookie。
 */
export function createWebPlatformAdapter(apiBaseUrl = ""): PlatformAdapter {
  let memoryAccessToken: string | null = null;

  return {
    runtimeType: "web",
    supportsLocalEdge: false,
    apiBaseUrl,
    auth: {
      async getAccessToken() {
        return memoryAccessToken;
      },
      async setAccessToken(token: string | null) {
        memoryAccessToken = token;
      },
    },
    system: {
      async notify() {
        // 首期 Web 端以页内状态提示为主
      },
    },
  };
}
