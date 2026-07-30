# Kernel release verification keys

[简体中文](README.zh-CN.md)

This directory contains public Minisign keys and signed, harmless test vectors
only. The matching public key is embedded in `config/kernel-contract.json` and
is used to verify metadata published by the protected `ds5bridge-kernel`
release workflow.

The production private key and its passphrase must never enter this repository,
a Decky package, a normal Linux package or an unprotected GitHub Actions
context. Rotation and compromise handling are documented in the kernel
repository's
[`docs/RELEASES.md`](https://github.com/ccc007ccc/ds5bridge-kernel/blob/main/docs/RELEASES.md).
