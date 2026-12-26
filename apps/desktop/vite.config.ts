import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 5174,
    strictPort: true,
    proxy: {
      "/api": {
        target: process.env.VITE_API_ORIGIN ?? "http://127.0.0.1:18080",
        changeOrigin: true,
      },
      "/healthz": {
        target: process.env.VITE_API_ORIGIN ?? "http://127.0.0.1:18080",
        changeOrigin: true,
      },
      "/readyz": {
        target: process.env.VITE_API_ORIGIN ?? "http://127.0.0.1:18080",
        changeOrigin: true,
      },
    },
  },
});
