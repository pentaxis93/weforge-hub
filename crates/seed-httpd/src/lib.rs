//! Tests for radicle-httpd as a service of the seed node.
//!
//! The seed runs Radicle's own read-only HTTP API, radicle-httpd, as part of
//! its node: with the node's identity and profile, so it reads everything the
//! node stores. This package holds no code. Its native suite runs HTTPD on a
//! node's profile while the node fetches; its installation suite checks the
//! example units in `examples/systemd` on a disposable systemd host. See
//! `docs/httpd.md`.
