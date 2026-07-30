# Kernel backend consumer contract

This file defines bundle validation details. The complete install/update
lifecycle, privilege boundary, distribution providers and current correction
status are authoritative in [`DELIVERY_ARCHITECTURE.md`](DELIVERY_ARCHITECTURE.md).

## Boundary

The separate `ds5bridge-kernel` repository owns module source, exact-kernel
target locks, builders, qualification and `.ko` releases. This repository owns
the consumer: Decky/Linux packaging, release verification, cache state and the
userspace bridge. Main-repository packages never contain a kernel-object matrix.

The checked-in schema-2 contract is `config/kernel-contract.json`; its JSON
Schema is beside it. The Rust implementation is `ds5-kernel-manager`. The
minimum product bundle stage is 8, so the current Stage 7 bundle remains a
development backend and cannot be mistaken for a complete native-USB product.
Component stage metadata remains independent: the controller is Stage 7 and the
new UAC function is Stage 0 until its own acceptance closes.

## Validation order

A downloader/loader must call the existing validators in this order:

```text
read architecture + complete uname -r
  -> verify stable-index Minisign signature with an embedded trusted key
  -> parse index schema and require channel=stable
  -> select exactly architecture + complete uname -r
  -> reject duplicate or revoked target entries
  -> download manifest + signature named by the signed index
  -> verify manifest SHA-256, then its Minisign signature
  -> bind the index entry to the exact signed manifest SHA-256
  -> validate bundle stage, descriptor revision, module set and load order
  -> validate each module role, ABI, dependency set, filename and full vermagic
  -> verify each compressed artifact size and SHA-256
  -> decompress both into a private staging directory and verify size/SHA-256
  -> inspect both modules independently before either privileged load
  -> fsync and atomically publish the complete pair by manifest SHA-256
  -> on every later process start, revalidate the receipt, hashes and .modinfo
```

Asset values are safe single names, not arbitrary URLs. The known release
repository comes from the embedded contract. Remote manifests must come from a
clean source revision. An explicit local build may record dirty source, but it
still must match the accepted ABI, minimum stage and exact running kernel.

Artifact preparation accepts only owner-private mode-`0700` source/output
directories and regular, single-link, non-writable-by-others compressed files
opened with `O_NOFOLLOW`. Each module is capped at 16 MiB compressed and 64 MiB
uncompressed; the pair is capped at 128 MiB. The zstd stream is written to a
new mode-`0600` file while enforcing the declared size and SHA-256. Its ELF
`.modinfo` must then independently match name, version, ABI, implementation
stage, complete vermagic, dependency set and any declared upstream commit.
Failure of either module removes every output from that preparation attempt.

The completed pair is published with `RENAME_NOREPLACE` into a directory named
by the exact manifest SHA-256. An existing content address is validated and
reused only when its strict schema-1 receipt equals the requested bundle; it is
never overwritten. The receipt records signed-release or explicit-local-build
origin, architecture, complete kernel release, consumer revisions and both
module records. A cache directory may contain only that mode-`0600` receipt and
the declared mode-`0600` modules. Missing or extra entries, links, wrong owner
or mode, a changed byte, a different current target, unknown JSON and stale
contract/ABI data all fail closed before a path can reach the loader. Incomplete
`.incoming-*` directories are not valid cache entries.

Unknown schemas, keys and ABIs fail closed. Matching a version prefix or using
`--force-vermagic` is never a fallback.

## Attempt state

The manager state will live below `/var/lib/ds5bridge/kernel/state/`, outside the
immutable SteamOS image. `ds5-kernel-manager` already provides an atomic,
mode-`0600` schema-5 state write, an exclusive read-modify-write lock and these
transitions:

```text
candidate installed and explicitly selected
  -> persist selected {target, manifest_sha256, origin}
  -> persist pending {boot_id, kernel_release, manifest_sha256}
  -> privileged load + native-backend health check
       success: move pending to last_known_good and loaded_attempt
       failure after complete cleanup: move manifest hash to quarantine
       cleanup failure: retain pending and require recovery

next boot
  -> pending from another boot means the prior attempt did not complete
  -> quarantine that exact hash and do not retry it automatically
  -> clear stale loaded_attempt ownership but retain last_known_good
```

A selected candidate is an exact immutable cache entry, not a health claim. It
may be a newly installed update while an older last-known-good bundle remains
loaded. Startup policy considers only the exact compatible last-known-good;
manual and controller-event jobs may try the explicit selection. No policy
enumerates cache directories or chooses a file by timestamp.

A pending attempt from the current boot is not silently replaced. The process
must determine whether the complete bundle is healthy and explicitly complete
or fail the attempt. Quarantine is keyed by the exact manifest SHA-256. Because
that signed manifest contains both module hashes, changing either module creates
a distinct candidate while the failed pair remains blocked.

Restart recovery is read-only until a lifecycle job takes an explicit action.
It accepts only the current boot and complete kernel release from schema-5
ownership, then revalidates the corresponding content-addressed cache entry.
It never adopts a module merely because a sysfs name, ABI or version resembles
the contract.

Every mutation uses `update_state`, which holds `.state.json.lock` from the
initial read through the durable atomic rename. Locking only the final write is
insufficient: two package frontends could otherwise validate the same old state
and silently discard one another's pending attempt, quarantine or index
checkpoint. State schema 5 separately records explicit selection, current-boot
module ownership and historical last-known-good status; earlier state schemas
are rejected rather than guessed or partially migrated.

## Current closed gates

The schema-2 bundle verifier, exact-target selector, bounded dual-hash zstd
preparation, independent ELF `.modinfo` checks, immutable content-addressed
cache, bounded fixed-origin HTTPS acquisition and schema-5 state machine are
implemented and unit tested. The schema-5 state machine prevents overlapping
load attempts and retains exact ownership across a daemon restart.
The acquisition orchestrator now accepts a verified stable-index checkpoint,
classifies the complete running target as exact/missing/revoked, validates the
index-bound manifest, downloads into a private per-attempt directory, atomically
publishes or revalidates the immutable cache entry, rechecks the accepted index
immediately before selection and persists only that exact signed candidate.
Interrupted downloads, concurrent newer indexes, unexpected staging entries,
unsafe directory modes, pending transactions and existing-cache tampering all
fail closed without broad recursive cleanup.

Policy-isolated resolvers now reopen only the selected or last-known-good
content address requested by their caller; they bind the complete target,
manifest hash and, for an explicit selection, its signed-release or local-build
origin. Neither resolver enumerates the cache or falls back to the other record.
The recorded-load transaction hashes that entry before taking the long state
lock, then reauthorizes the same source, target, hash and origin under the lock
before writing pending state or touching the kernel. A prior-boot pending record
is durably quarantined during this locked step; a stale frontend request cannot
load bytes replaced by a newer selection.
Schema-1 single-module metadata cannot be
reinterpreted as a bundle. A transaction-wide state lock now covers pending,
contract-order insertion, injected health qualification, reverse non-forced
rollback and explicit unload. Its failure tests retain pending/ownership on any
incomplete cleanup and never remove host dependencies. The Linux adapter uses a
fixed root-owned dependency loader, bounded execution, same-descriptor hash
verification, `finit_module` without bypass flags and non-blocking
`delete_module` without force. Serialized lifecycle jobs now connect this
adapter to exact selected/LKG cache resolvers, the shared control protocol and
the native readiness probe. Release refresh and exact prebuilt installation use
that same lifecycle operation boundary. A freshly accepted revocation blocks a
matching selected or last-known-good hash from every new load; an active session
is not forcibly removed. Bridge startup and module mutation share the same
operation lock, so an unload cannot pass a concurrently starting USB/audio
session. Unload first quiesces the supervisor and is permitted only for exact
current-boot manager ownership. The daemon retains a typed job result for every
frontend reconnect during its lifetime; durable pending/ownership state remains
the cross-restart recovery authority.

The native health adapter shares the daemon's runtime probe and requires exact
candidate ABI/version values, the project UDC and UAC class, and a character
device whose major/minor matches sysfs. Prebuilt remote-install orchestration is
implemented. The embedded `release-2026-07` public key is tied to a checked-in
signed test vector, and the protected kernel workflow has published the
immutable schema-2 `kernel-stable-index-0001` release. Its artifact list is
empty, so refresh can authenticate production metadata but cannot select or
install the current Stage 7 development bundle. Local-build orchestration,
schema-aware purge and ordinary package construction now exist; fresh-host
exact-kernel acceptance and non-SteamOS runtime qualification remain.

The remaining gates open only after the Stage 8 composite has a stable health
contract. Loading is post-boot and non-critical; failure leaves the bridge
unavailable with a clear error and never creates an older userspace device.
