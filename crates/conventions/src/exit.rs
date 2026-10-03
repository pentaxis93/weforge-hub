//! How a program ends when no signal ends it.

use std::process::{ExitCode, Termination};

/// The three ordinary exits. No program exits with any other status of its
/// own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The program did what was asked: status 0.
    Done,
    /// The program failed: status 1.
    Failed,
    /// The invocation cannot be acted on as given: status 2.
    Usage,
}

impl Exit {
    /// The process exit status.
    #[must_use]
    pub const fn status(self) -> u8 {
        match self {
            Self::Done => 0,
            Self::Failed => 1,
            Self::Usage => 2,
        }
    }

    /// End the process with this status, without running destructors.
    pub fn exit(self) -> ! {
        std::process::exit(i32::from(self.status()))
    }
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit.status())
    }
}

/// Lets `main` return an [`Exit`].
impl Termination for Exit {
    fn report(self) -> ExitCode {
        self.into()
    }
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use super::Exit;

    #[test]
    fn the_three_exits_are_zero_one_and_two() {
        assert_eq!(
            [Exit::Done, Exit::Failed, Exit::Usage].map(Exit::status),
            [0, 1, 2]
        );
        assert_eq!(ExitCode::from(Exit::Usage), ExitCode::from(2));
    }
}
