//! A program's version: its package's version and the commit its build
//! came from, as the build script's [`stamp`](crate::build::stamp)
//! recorded them.

use std::fmt;

/// A program's version, which [`version!`](crate::version) reads in the
/// program's own package.
///
/// It displays as the version line without the program's name, which is
/// the string clap prints after the name: `0.1.0 (<commit>)`,
/// `0.1.0 (<commit>-dirty)`, or `0.1.0` when the build knows no commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    number: &'static str,
    commit: &'static str,
    dirty: bool,
}

impl Version {
    /// The version from a build's stamp. [`version!`](crate::version) calls
    /// this; a program does not.
    #[doc(hidden)]
    #[must_use]
    pub fn from_stamp(version: &'static str, commit: &'static str, dirty: &'static str) -> Self {
        Self {
            number: version,
            commit,
            dirty: dirty == "true",
        }
    }

    /// The package version, such as `0.1.0`.
    #[must_use]
    pub fn version(&self) -> &'static str {
        self.number
    }

    /// The commit's 40 hexadecimal digits, followed by `-dirty` when the
    /// build's tree had uncommitted changes to tracked files; `None` when
    /// the build knows no commit.
    #[must_use]
    pub fn commit(&self) -> Option<String> {
        if self.commit.is_empty() {
            return None;
        }
        Some(if self.dirty {
            format!("{}-dirty", self.commit)
        } else {
            self.commit.to_owned()
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.commit() {
            Some(commit) => write!(formatter, "{} ({commit})", self.number),
            None => formatter.write_str(self.number),
        }
    }
}

/// The calling package's [`Version`]: its `CARGO_PKG_VERSION` and the
/// commit its build script recorded. It is a macro because only an
/// expansion in the calling package reads that package's variables. The
/// package's `build.rs` must call [`build::stamp`](crate::build::stamp).
#[macro_export]
macro_rules! version {
    () => {
        $crate::Version::from_stamp(
            ::core::env!("CARGO_PKG_VERSION"),
            ::core::env!("WEFORGE_COMMIT"),
            ::core::env!("WEFORGE_DIRTY"),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::Version;

    const COMMIT: &str = "1b7605c69ec770223971786978f7e85225016da1";

    #[test]
    fn the_line_names_the_commit_and_whether_the_tree_was_dirty() {
        for (commit, dirty, line, member) in [
            (
                COMMIT,
                "false",
                format!("registry 0.1.0 ({COMMIT})"),
                Some(COMMIT.to_owned()),
            ),
            (
                COMMIT,
                "true",
                format!("registry 0.1.0 ({COMMIT}-dirty)"),
                Some(format!("{COMMIT}-dirty")),
            ),
            ("", "false", "registry 0.1.0".to_owned(), None),
        ] {
            let version = Version::from_stamp("0.1.0", commit, dirty);
            assert_eq!(format!("registry {version}"), line);
            assert_eq!(version.commit(), member);
            assert_eq!(version.version(), "0.1.0");
        }
    }
}
