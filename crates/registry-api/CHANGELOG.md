# Changelog

Changes to the `weforge-registry-api` crate, newest first. The crate follows
Cargo's reading of semantic versioning: before 1.0, a change that breaks a
dependant raises the minor version. The crate's version describes its Rust
interface, not the wire contract, which is `weforge-registry-v1` and evolves
by its own rule.

## 0.1.0

Not yet released. Speaks `weforge-registry-v1`.

- The constants and paths of `/registry/v1`.
- `signed_text`, `sign` and `verify`: the text a client signs and its SSHSIG
  signature.
- `Authorization`: the `WeForge-SSHSIG` header.
- The reply bodies, which a server writes exactly and a client reads
  tolerantly.
- `ErrorCode`, the closed set a server emits, and `ReceivedCode`, which keeps
  a code the client does not know.
- `CONTRACT`, `DISCOVERY_PATH` and `Discovery`: the discovery document,
  `GET /registry`, which names the service, its build and every wire
  contract it serves. It replaces `Service`, the reply to `GET /registry/v1`,
  which was never released.
