import { createContext, useContext, type ReactNode } from "react";
import type { PlatformAdapter } from "./PlatformAdapter";

const PlatformContext = createContext<PlatformAdapter | null>(null);

export function PlatformProvider({
  adapter,
  children,
}: {
  adapter: PlatformAdapter;
  children: ReactNode;
}) {
  return <PlatformContext.Provider value={adapter}>{children}</PlatformContext.Provider>;
}

export function usePlatformAdapter(): PlatformAdapter {
  const ctx = useContext(PlatformContext);
  if (!ctx) {
    throw new Error("PlatformProvider must wrap Workbench UI");
  }
  return ctx;
}
