# Changelog

Changes to the `weforge-status-api` crate, newest first. The crate follows
Cargo's reading of semantic versioning: before 1.0, a change that breaks a
dependant raises the minor version. The crate's version describes its Rust
interface, not the document's shape, which `schema_version` versions under
the [service status contract](../../contracts/service-status.md).

## 0.1.0

Not yet released.

- `Document`, `Name`, `Kind` and `State`: the service status document at
  `schema_version` 1, written in UTC to the second and read tolerantly.
- `Document::file_name`: `<rid>.json`, the repository ID in full.
- `rfc3339`: the document's time format, for `#[serde(with = …)]`.
