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
  -> decompress both into a private cache and verify size and SHA-256 again
  -> inspect both modules independently before either privileged load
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

Unknown schemas, keys and ABIs fail closed. Matching a version prefix or using
`--force-vermagic` is never a fallback.

## Attempt state

The manager state will live below `/var/lib/ds5bridge/kernel/state/`, outside the
immutable SteamOS image. `ds5-kernel-manager` already provides an atomic,
mode-`0600` schema-3 state write, an exclusive read-modify-write lock and these
transitions:

```text
candidate selected
  -> persist pending {boot_id, kernel_release, manifest_sha256}
  -> privileged load + native-backend health check
       success: move pending to last_known_good
       failure: move manifest hash to quarantine

next boot
  -> pending from another boot means the prior attempt did not complete
  -> quarantine that exact hash and do not retry it automatically
```

A pending attempt from the current boot is not silently replaced. The process
must determine whether the complete bundle is healthy and explicitly complete
or fail the attempt. Quarantine is keyed by the exact manifest SHA-256. Because
that signed manifest contains both module hashes, changing either module creates
a distinct candidate while the failed pair remains blocked.

Every mutation uses `update_state`, which holds `.state.json.lock` from the
initial read through the durable atomic rename. Locking only the final write is
insufficient: two package frontends could otherwise validate the same old state
and silently discard one another's pending attempt, quarantine or index
checkpoint. State schema 3 adds the accepted signed-index checkpoint; earlier
state schemas are rejected rather than guessed or partially migrated.

## Current closed gates

The schema-2 bundle verifier, exact-target selector, bounded dual-hash zstd
preparation, independent ELF `.modinfo` checks and schema-3 state machine are
implemented and unit tested. Schema-1 single-module metadata cannot be
reinterpreted as a bundle. Atomic cache publication, network fetching,
production public keys, `finit_module`, health checks and package/service
integration are intentionally absent. With no trusted key in the embedded
contract, remote module loading is impossible rather than implicitly insecure.

The remaining gates open only after the Stage 8 composite has a stable health
contract. Loading is post-boot and non-critical; failure leaves the bridge
unavailable with a clear error and never creates an older userspace device.
