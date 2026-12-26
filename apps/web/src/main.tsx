import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { PlatformProvider, WorkbenchApp } from "@ai-workbench/workbench-ui";
import { createWebPlatformAdapter } from "./webPlatformAdapter";
import "./styles.css";

const adapter = createWebPlatformAdapter("");
const rootEl = document.getElementById("root");
if (!rootEl) {
  throw new Error("Root element #root not found");
}

createRoot(rootEl).render(
  <StrictMode>
    <PlatformProvider adapter={adapter}>
      <WorkbenchApp />
    </PlatformProvider>
  </StrictMode>,
);
