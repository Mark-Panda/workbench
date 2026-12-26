import "./styles.css";
import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { PlatformProvider, WorkbenchApp } from "@ai-workbench/workbench-ui";
import { createTauriPlatformAdapter } from "./tauriPlatformAdapter";

const adapter = createTauriPlatformAdapter();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <PlatformProvider adapter={adapter}>
      <WorkbenchApp />
    </PlatformProvider>
  </StrictMode>,
);
