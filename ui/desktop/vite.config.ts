import { resolve } from "node:path";

import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
  resolve: {
    // Sources rather than build output, so `pnpm dev` hot-reloads a change in
    // a shared component without rebuilding anything. This is the workflow the
    // project exists to protect.
    alias: {
      "@ds5bridge/core": resolve(import.meta.dirname, "../core/src/index.ts"),
      "@ds5bridge/components": resolve(import.meta.dirname, "../components/src/index.ts"),
    },
  },
  // Tauri serves this in a native window, so there is no base path and no
  // reason to hash anything for a CDN.
  build: { target: "es2022", outDir: "dist", emptyOutDir: true },
  clearScreen: false,
  server: { port: 5183, strictPort: true },
});
