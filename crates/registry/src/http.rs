//! The registry's public HTTPS interface, which `registry serve` runs: a
//! repository's delegate registers it with `WeForge` or removes it, proving
//! who they are with an SSHSIG signature from their Radicle key. The
//! protocol itself is the `registry-api` crate's.

pub mod api;
pub mod challenge;
pub mod serve;
