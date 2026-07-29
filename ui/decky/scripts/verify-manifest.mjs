import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repository = join(here, "..", "..", "..");
const manifestPath = join(here, "..", "plugin.json");
const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));

if (manifest.api_version !== 1) {
  throw new Error("Decky plugin.json must declare api_version 1");
}
if (!Array.isArray(manifest.flags) || !manifest.flags.includes("root")) {
  throw new Error(
    "Decky plugin.json must retain the root flag for the fixed bootstrap and root fallback socket access",
  );
}

const service = readFileSync(
  join(repository, "packaging", "systemd", "ds5bridge.service"),
  "utf8",
);
const hook = readFileSync(
  join(
    repository,
    "packaging",
    "systemd",
    "bluetooth.service.d",
    "50-ds5bridge-hook.conf",
  ),
  "utf8",
);
const wireplumber = readFileSync(
  join(repository, "packaging", "wireplumber", "90-ds5bridge-usb-audio.conf"),
  "utf8",
);
for (const [name, contents] of [
  ["service", service],
  ["Bluetooth drop-in", hook],
  ["WirePlumber rule", wireplumber],
]) {
  if (!contents.startsWith("# DS5Bridge managed file v1\n")) {
    throw new Error(`${name} must retain the bootstrap ownership marker`);
  }
}
if (!service.includes("ExecStart=/var/lib/ds5bridge/current/bin/ds5bridged --quiet")) {
  throw new Error("systemd must execute the root-owned versioned daemon path");
}
for (const directive of [
  "UMask=0077",
  "RuntimeDirectory=ds5bridge",
  "RuntimeDirectoryMode=0755",
  "RuntimeDirectoryPreserve=yes",
]) {
  if (!service.includes(directive)) {
    throw new Error(`systemd service is missing the runtime safety directive ${directive}`);
  }
}
if (service.includes("homebrew") || hook.includes("homebrew")) {
  throw new Error("systemd must never execute or preload from the Decky plugin tree");
}
if (!hook.includes("LD_PRELOAD=/var/lib/ds5bridge/current/lib/libds5_uhid_hook.so")) {
  throw new Error("Bluetooth must preload the root-owned versioned hook path");
}

console.log("verified Decky API and privilege contract");
