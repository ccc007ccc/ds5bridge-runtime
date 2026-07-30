# Kernel release verification keys

This directory contains public Minisign keys and signed, harmless test vectors
only. The matching public key is embedded in `config/kernel-contract.json` and
is used to verify metadata published by the protected `ds5bridge-kernel`
release workflow.

The production private key and its passphrase must never enter this repository,
a Decky package, a normal Linux package or an unprotected GitHub Actions
context. Rotation and compromise handling are governed by the release
operations procedure in `ds5bridge-kernel`.
