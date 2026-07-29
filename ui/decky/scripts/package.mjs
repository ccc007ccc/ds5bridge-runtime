/**
 * Build the zip Decky installs.
 *
 * Only needed to ship. Day-to-day iteration happens on the desktop shell, which
 * reloads instantly; reinstalling a plugin to test a one-line change is the
 * thing that makes people stop improving a UI.
 */
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readdirSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import "./verify-manifest.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const name = "ds5bridge";
const staging = join(root, "build", name);

if (!existsSync(join(root, "dist", "index.js"))) {
  console.error("run the build first: nothing in dist/");
  process.exit(1);
}

rmSync(join(root, "build"), { recursive: true, force: true });
mkdirSync(staging, { recursive: true });

// Exactly what Decky loads, and nothing else: the bundle, the backend, the
// manifest. Sources are not shipped because the bundle already inlines them.
cpSync(join(root, "dist"), join(staging, "dist"), { recursive: true });
for (const file of ["main.py", "plugin.json", "package.json"]) {
  cpSync(join(root, file), join(staging, file));
}

function rejectKernelModules(directory) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const entryPath = join(directory, entry.name);
    if (entry.isDirectory()) {
      rejectKernelModules(entryPath);
    } else if (/\.ko(?:\.|$)/.test(entry.name)) {
      throw new Error(`Decky packages must never contain kernel modules: ${entryPath}`);
    }
  }
}

rejectKernelModules(staging);

execFileSync("zip", ["-qr", `../${name}.zip`, name], { cwd: join(root, "build") });
console.log(`built ${name}.zip`);
