# Kernel backend consumer contract

## Boundary

The separate `ds5bridge-kernel` repository owns module source, exact-kernel
target locks, builders, qualification and `.ko` releases. This repository owns
the consumer: Decky/Linux packaging, release verification, cache state and the
userspace bridge. Main-repository packages never contain a kernel-object matrix.

The checked-in contract is `config/kernel-contract.json`; its JSON Schema is
beside it. The Rust implementation is `ds5-kernel-manager`. The minimum product
stage is currently 8, so the qualified Stage 7 transport module remains a
development backend and cannot be mistaken for a complete native-USB product.

## Validation order

A future downloader/loader must call the existing validators in this order:

```text
read architecture + complete uname -r
  -> verify stable-index Minisign signature with an embedded trusted key
  -> parse index schema and require channel=stable
  -> select exactly architecture + complete uname -r
  -> reject duplicate or revoked target entries
  -> download manifest + signature named by the signed index
  -> verify manifest SHA-256, then its Minisign signature
  -> validate module name, ABI, stage, exact target and full vermagic prefix
  -> verify compressed artifact SHA-256
  -> decompress into a private cache and verify uncompressed SHA-256
  -> inspect module metadata independently before any privileged load
```

Asset values are safe single names, not arbitrary URLs. The known release
repository comes from the embedded contract. Remote manifests must come from a
clean source revision. An explicit local build may record dirty source, but it
still must match the accepted ABI, minimum stage and exact running kernel.

Unknown schemas, keys and ABIs fail closed. Matching a version prefix or using
`--force-vermagic` is never a fallback.

## Attempt state

The manager state will live below `/var/lib/ds5bridge/kernel/state/`, outside the
immutable SteamOS image. `ds5-kernel-manager` already provides an atomic,
mode-`0600` state write and these transitions:

```text
candidate selected
  -> persist pending {boot_id, kernel_release, artifact_sha256}
  -> privileged load + native-backend health check
       success: move pending to last_known_good
       failure: move artifact hash to quarantine

next boot
  -> pending from another boot means the prior attempt did not complete
  -> quarantine that exact hash and do not retry it automatically
```

A pending attempt from the current boot is not silently replaced. The process
must determine whether the module is healthy and explicitly complete or fail the
attempt. Quarantine is keyed by artifact SHA-256, so a newly qualified artifact
for the same kernel is a distinct candidate while the failed bytes remain
blocked.

## Current closed gates

The verifier, exact-target selector, streamed SHA-256 checks and state machine
are implemented and unit tested. Network fetching, production public keys,
decompression, independent `modinfo` inspection, `finit_module`, health checks
and package/service integration are intentionally absent. With no trusted key in
the embedded contract, remote module loading is impossible rather than
implicitly insecure.

Those gates are implemented only after the Stage 8 composite has a stable health
contract. Loading is post-boot and non-critical; failure always returns to the
existing userspace backend.
