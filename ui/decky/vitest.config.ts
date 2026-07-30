import { resolve } from "node:path";

import { defineConfig } from "vitest/config";

export default defineConfig({
  resolve: {
    alias: {
      "@ds5bridge/components": resolve(import.meta.dirname, "../components/src/index.ts"),
      "@ds5bridge/core": resolve(import.meta.dirname, "../core/src/index.ts"),
    },
  },
  test: {
    environment: "jsdom",
  },
});
