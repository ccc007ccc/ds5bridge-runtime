import { existsSync } from "node:fs";
import { dirname, resolve } from "node:path";

import deckyPlugin from "@decky/rollup";

/**
 * Resolve the `.js` specifiers in our own sources back to the `.ts` files.
 *
 * The workspace imports siblings as `./thing.js`, which is what TypeScript
 * emits and what Node would need at runtime. Vite maps those back to the
 * sources on its own; Rollup does not, and without this the Decky bundle fails
 * on the first cross-file import inside `@ds5bridge/components`.
 *
 * Done here rather than by dropping the extensions from the sources, because
 * the extensions are correct: they keep the packages resolvable by anything
 * that is not a bundler.
 */
const typescriptSources = {
  name: "ds5bridge-typescript-sources",
  resolveId(source, importer) {
    if (!importer || !source.startsWith(".") || !source.endsWith(".js")) {
      return null;
    }
    const withoutExtension = resolve(dirname(importer), source.slice(0, -3));
    for (const extension of [".ts", ".tsx"]) {
      if (existsSync(withoutExtension + extension)) {
        return withoutExtension + extension;
      }
    }
    return null;
  },
};

// The Decky bundle is built only when shipping. Day-to-day iteration happens on
// the desktop shell, which reloads instantly; reinstalling a plugin to test a
// one-line change is the thing that makes people stop improving a UI.
const config = deckyPlugin({});

for (const entry of Array.isArray(config) ? config : [config]) {
  entry.plugins = [typescriptSources, ...(entry.plugins ?? [])];
}

export default config;
