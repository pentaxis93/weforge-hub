//! The registry program's library: its audit line, its translation of the
//! registry's results into the registry API, and its HTTP interface, shared
//! by the program and its tests.

pub mod audit;
pub mod http;
#[cfg(test)]
mod keys;
pub mod translate;
