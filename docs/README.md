# Documentation

[简体中文](README.zh-CN.md)

These files are the canonical DS5Bridge documentation. Historical designs and
per-module notes live in Git history; current behavior should be described
here, not in a second competing document.

| Document | Purpose |
| --- | --- |
| [Product contract](SPEC.md) | Required behavior, safety properties and completion criteria |
| [Architecture](ARCHITECTURE.md) | Repository, process, data, trust and ownership boundaries |
| [Bluetooth protocol](PROTOCOL.md) | Private report framing, pacing, CRC and audio transport |
| [Native USB baseline](NATIVE_USB_BASELINE.md) | Measured wired DualSense identity and descriptors |
| [Installation](INSTALLATION.md) | Decky and ordinary Linux install, startup, remove and purge |
| [SteamOS Decky UI](UI_DESIGN.md) | Page ownership, operation semantics, module lifecycle and progress |
| [Development](DEVELOPMENT.md) | SteamOS-safe build, test and diagnostic workflow |
| [SteamOS fast local build](STEAMOS_LOCAL_BUILD.md) | One-click builder, headers, cache and future-provider contract |
| [Stage 7 SteamOS qualification](STAGE7_TESTING.zh-CN.md) | Step-by-step hardware test checklist and expected evidence (Chinese) |
| [Releases](RELEASES.md) | Download names, checksums, provenance and release scope |
| [Roadmap](ROADMAP.md) | Verified state and remaining acceptance gates |

Kernel-module implementation, current-kernel local-build plans, exact-target
qualification and optional metadata-signing operations are documented in the
separate
[`ds5bridge-kernel`](https://github.com/ccc007ccc/ds5bridge-kernel)
repository.
