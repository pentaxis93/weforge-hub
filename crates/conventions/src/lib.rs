//! The conventions `WeForge`'s programs share, from `contracts/conventions.md`:
//! how a program ends, what it writes where, the form of an error code and
//! what a signal does.
//!
//! The crate does not own `main`. Each program calls the parts its mode
//! needs: a command installs an [`Ending`], a service observes a [`Stop`],
//! and a responder uses neither.

pub mod code;
pub mod exit;
pub mod output;
pub mod signal;

pub use exit::Exit;
pub use signal::{Ending, Stop};
