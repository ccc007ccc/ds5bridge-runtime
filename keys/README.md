# Kernel release verification keys

This directory will contain public verification keys only. No production key is
trusted yet, so `config/kernel-contract.json` intentionally has an empty
`trusted_public_keys` array and the module manager rejects every remote release.

The first key is added only together with the protected signing workflow in
`ds5bridge-kernel`, a signed test vector and a reviewed key-rotation/revocation
procedure. A private key must never enter this repository, a Decky package, a
normal Linux package or an unprotected GitHub Actions context.
