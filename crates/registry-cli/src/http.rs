//! The registry's public HTTPS interface, which `registry serve` runs: a
//! repository's delegate registers it with `WeForge` or removes it, proving
//! who they are with an SSHSIG signature from their Radicle key.

pub mod api;
pub mod auth;
pub mod challenge;
pub mod message;
mod node;
pub mod serve;

#[cfg(test)]
mod testing;
