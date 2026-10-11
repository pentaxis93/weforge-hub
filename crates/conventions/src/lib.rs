//! The conventions `WeForge`'s programs share, from `contracts/conventions.md`:
//! how a program ends, what it writes where, the form of an error code, what
//! a signal does and how a program names its version.
//!
//! The crate does not own `main`. Each program calls the parts its mode
//! needs: a command installs an [`Ending`] and a service observes a [`Stop`].

pub mod build;
pub mod code;
pub mod exit;
pub mod output;
pub mod signal;
mod version;

pub use exit::Exit;
pub use signal::{Ending, Stop};
pub use version::Version;
