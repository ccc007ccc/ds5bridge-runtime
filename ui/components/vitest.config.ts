import { resolve } from "node:path";

import { defineConfig } from "vitest/config";

export default defineConfig({
  resolve: {
    // Straight to the source: a test must not need a build step, and a change
    // in core has to be visible here without one.
    alias: { "@ds5bridge/core": resolve(import.meta.dirname, "../core/src/index.ts") },
  },
  test: {
    // A DOM is needed only here; core is deliberately testable without one.
    environment: "jsdom",
    globals: false,
  },
});
