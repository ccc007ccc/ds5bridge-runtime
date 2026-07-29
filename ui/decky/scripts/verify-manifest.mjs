import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const manifestPath = join(here, "..", "plugin.json");
const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));

if (manifest.api_version !== 1) {
  throw new Error("Decky plugin.json must declare api_version 1");
}
if (!Array.isArray(manifest.flags) || !manifest.flags.includes("root")) {
  throw new Error(
    "Decky plugin.json must retain the root flag for the root-only control socket and bootstrap",
  );
}

console.log("verified Decky API and privilege contract");
