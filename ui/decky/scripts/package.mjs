/**
 * Build the zip Decky installs.
 *
 * Only needed to ship. Day-to-day iteration happens on the desktop shell, which
 * reloads instantly; reinstalling a plugin to test a one-line change is the
 * thing that makes people stop improving a UI.
 */
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync,
  cpSync,
  existsSync,
  lstatSync,
  mkdtempSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import "./verify-manifest.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const root = join(here, "..");
const repository = join(root, "..", "..");
const name = "ds5bridge";
const staging = join(root, "build", name);
const payload = join(staging, "payload");
// The pinned Decky Loader recursively normalizes every installed plugin entry to
// 0755. Keep the staged payload in that exact form so the production reader is
// tested against what it will really see. The manifest mode remains the final
// mode restored below /var/lib/ds5bridge, not the plugin-tree source mode.
const loaderPayloadMode = 0o755;
const releaseDirectory = resolve(
  process.env.DS5BRIDGE_RELEASE_DIR ?? join(repository, "target", "release"),
);

if (!existsSync(join(root, "dist", "index.js"))) {
  console.error("run the build first: nothing in dist/");
  process.exit(1);
}

rmSync(join(root, "build"), { recursive: true, force: true });
rmSync(join(root, `${name}.zip`), { force: true });
mkdirSync(staging, { recursive: true });

// Exactly what Decky loads, and nothing else: the bundle, the backend entry
// point, its package under Loader's supported py_modules path, and manifests.
// Decky deliberately does not put the plugin root on sys.path.
cpSync(join(root, "dist"), join(staging, "dist"), { recursive: true });
const backendPackage = join(staging, "py_modules", "ds5bridge_backend");
mkdirSync(backendPackage, { recursive: true });
for (const file of ["__init__.py", "bootstrap.py", "purge.py", "uninstall.py"]) {
  cpSync(join(root, "py_modules", "ds5bridge_backend", file), join(backendPackage, file));
}
for (const file of ["main.py", "plugin.json", "package.json"]) {
  cpSync(join(root, file), join(staging, file));
}

const payloadFiles = [
  {
    path: "bin/ds5bridged",
    source: join(releaseDirectory, "ds5bridged"),
    mode: 0o755,
    maximumSize: 64 * 1024 * 1024,
    elf: true,
  },
  {
    path: "lib/libds5_uhid_hook.so",
    source: join(releaseDirectory, "libds5_uhid_hook.so"),
    mode: 0o644,
    maximumSize: 16 * 1024 * 1024,
    elf: true,
  },
  {
    path: "systemd/ds5bridge.service",
    source: join(repository, "packaging", "systemd", "ds5bridge.service"),
    mode: 0o644,
    maximumSize: 256 * 1024,
  },
  {
    path: "systemd/bluetooth.service.d/50-ds5bridge-hook.conf",
    source: join(
      repository,
      "packaging",
      "systemd",
      "bluetooth.service.d",
      "50-ds5bridge-hook.conf",
    ),
    mode: 0o644,
    maximumSize: 256 * 1024,
  },
  {
    path: "wireplumber/90-ds5bridge-usb-audio.conf",
    source: join(
      repository,
      "packaging",
      "wireplumber",
      "90-ds5bridge-usb-audio.conf",
    ),
    mode: 0o644,
    maximumSize: 256 * 1024,
  },
].sort((left, right) => (left.path < right.path ? -1 : left.path > right.path ? 1 : 0));

const architecture = process.arch === "x64" ? "x86_64" : process.arch;
if (architecture !== "x86_64") {
  throw new Error(`the SteamOS Decky package currently supports x86_64, not ${architecture}`);
}

function validateSource(file) {
  if (!existsSync(file.source)) {
    throw new Error(`missing release payload ${file.source}; build the Rust workspace first`);
  }
  const metadata = lstatSync(file.source);
  // Cargo hard-links top-level release outputs to target/release/deps. The
  // staged copy below is still a fresh single-link file, which is what the
  // runtime bootstrap requires.
  if (!metadata.isFile() || metadata.isSymbolicLink()) {
    throw new Error(`payload source must be one regular file: ${file.source}`);
  }
  if (metadata.size <= 0 || metadata.size > file.maximumSize) {
    throw new Error(`payload source has an unsafe size: ${file.source}`);
  }
  const contents = readFileSync(file.source);
  if (file.elf) {
    if (
      contents.length < 20 ||
      contents.subarray(0, 4).toString("hex") !== "7f454c46" ||
      contents[4] !== 2 ||
      contents[5] !== 1 ||
      contents.readUInt16LE(18) !== 62
    ) {
      throw new Error(`payload source is not an x86_64 ELF64 file: ${file.source}`);
    }
  } else if (!contents.subarray(0, 28).toString("utf8").startsWith("# DS5Bridge managed file v1\n")) {
    throw new Error(`managed payload source lacks its marker: ${file.source}`);
  }
  return contents;
}

mkdirSync(payload, { recursive: true, mode: 0o755 });
const manifestFiles = payloadFiles.map((file) => {
  const contents = validateSource(file);
  const destination = join(payload, file.path);
  mkdirSync(dirname(destination), { recursive: true, mode: 0o755 });
  cpSync(file.source, destination);
  chmodSync(destination, loaderPayloadMode);
  return {
    path: file.path,
    size: contents.length,
    sha256: createHash("sha256").update(contents).digest("hex"),
    mode: file.mode.toString(8).padStart(4, "0"),
  };
});

for (const directory of [payload, ...payloadFiles.map((file) => dirname(join(payload, file.path)))]) {
  chmodSync(directory, 0o755);
}

const metadata = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));
const releaseHash = createHash("sha256");
for (const value of ["ds5bridge-decky-payload-v1", metadata.version, architecture]) {
  releaseHash.update(value, "utf8");
  releaseHash.update("\0");
}
for (const file of manifestFiles) {
  for (const value of [file.path, file.mode, String(file.size), file.sha256]) {
    releaseHash.update(value, "ascii");
    releaseHash.update("\0");
  }
}
const manifest = {
  schema: 1,
  product: "ds5bridge",
  version: metadata.version,
  architecture,
  release_id: releaseHash.digest("hex"),
  files: manifestFiles,
};
writeFileSync(join(payload, "manifest.json"), `${JSON.stringify(manifest, null, 2)}\n`, {
  mode: loaderPayloadMode,
});
chmodSync(join(payload, "manifest.json"), loaderPayloadMode);

function auditPackage(directory) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const entryPath = join(directory, entry.name);
    if (entry.isSymbolicLink()) {
      throw new Error(`Decky packages must never contain symlinks: ${entryPath}`);
    } else if (entry.name === "__pycache__" || entry.name.endsWith(".pyc")) {
      throw new Error(`Decky packages must never contain Python caches: ${entryPath}`);
    } else if (entry.isDirectory()) {
      auditPackage(entryPath);
    } else if (/\.ko(?:\.|$)/.test(entry.name)) {
      throw new Error(`Decky packages must never contain kernel modules: ${entryPath}`);
    } else if (!entry.isFile()) {
      throw new Error(`Decky packages must contain only directories and files: ${entryPath}`);
    }
  }
}

function verifyPayload(directory) {
  execFileSync("python3", ["-I", "-B", join(here, "verify-payload.py"), directory], {
    stdio: "inherit",
  });
}

auditPackage(staging);
verifyPayload(staging);
auditPackage(staging);

execFileSync("zip", ["-qr", `../${name}.zip`, name], { cwd: join(root, "build") });
const archive = join(root, `${name}.zip`);
const extracted = mkdtempSync(join(tmpdir(), "ds5bridge-package-"));
try {
  // Verify the bytes Decky will actually receive, not only the staging tree.
  // System unzip also exercises the Unix mode records consumed by Loader.
  execFileSync("unzip", ["-q", archive, "-d", extracted], { stdio: "inherit" });
  const entries = readdirSync(extracted, { withFileTypes: true });
  if (
    entries.length !== 1 ||
    entries[0]?.name !== name ||
    !entries[0].isDirectory() ||
    entries[0].isSymbolicLink()
  ) {
    throw new Error("Decky archive must contain exactly one ds5bridge directory");
  }
  const extractedPlugin = join(extracted, name);
  auditPackage(extractedPlugin);
  verifyPayload(extractedPlugin);
  auditPackage(extractedPlugin);
} finally {
  rmSync(extracted, { recursive: true, force: true });
}
console.log(`built ${name}.zip (${manifest.release_id})`);
