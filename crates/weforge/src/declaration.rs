//! `.weforge/config.toml`, the repository-wide declaration that names the
//! seed a repository belongs to. A `WeForge` service is on for a repository
//! when this file names the service's seed and the service's own file in
//! `.weforge/` holds `enabled = true`, both read at the canonical default
//! head. The rule is recorded in weforge-commons
//! (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) by
//! `docs/adr/0009-a-repository-turns-a-weforge-service-on-in-its-weforge-directory.md`
//! and `docs/adr/0010-a-service-file-carries-an-enabled-switch.md`.
//!
//! `init` writes the file on a delegate's run and keeps whatever is already
//! at its path: a matching file byte for byte, and anything else with a
//! warning that names the reason.

use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::Path,
};

/// The file's path, relative to the worktree root.
pub const PATH: &str = ".weforge/config.toml";

/// Why `init` kept what it found at [`PATH`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// `[forge] seed` names this host.
    OtherSeed(String),
    InvalidToml,
    /// `[forge] seed` is absent, or is not a non-empty string.
    NoSeed,
    NotAFile,
    DirectoryNotADirectory,
    /// `cannot be read: …` or `cannot be written: …`.
    Io(String),
}

impl Reason {
    #[must_use]
    pub fn text(&self) -> String {
        match self {
            Self::OtherSeed(seed) => format!("names seed {seed}"),
            Self::InvalidToml => "is not valid TOML".into(),
            Self::NoSeed => "has no [forge] seed".into(),
            Self::NotAFile => "is not a regular file".into(),
            Self::DirectoryNotADirectory => ".weforge is not a directory".into(),
            Self::Io(message) => message.clone(),
        }
    }
}

/// The warning a `ready` report carries when `init` kept what it found.
#[must_use]
pub fn warning(reason: &Reason) -> String {
    format!("{PATH}: {}; left unchanged", reason.text())
}

/// Whether two seeds name the same host, compared as `WeForge`'s services
/// compare them: surrounding whitespace trimmed, ASCII case-insensitive, with
/// one trailing dot ignored.
#[must_use]
pub fn same_host(a: &str, b: &str) -> bool {
    fn bare(host: &str) -> &str {
        let host = host.trim();
        host.strip_suffix('.').unwrap_or(host)
    }
    bare(a).eq_ignore_ascii_case(bare(b))
}

/// Whether `text` declares `host` as the repository's seed. Only
/// `forge.seed` is read; other keys and tables belong to later records.
///
/// # Errors
///
/// The reason the text does not declare `host`.
pub fn classify(text: &[u8], host: &str) -> Result<(), Reason> {
    let table: toml::Table = std::str::from_utf8(text)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(Reason::InvalidToml)?;
    let seed = table
        .get("forge")
        .and_then(toml::Value::as_table)
        .and_then(|forge| forge.get("seed"))
        .and_then(toml::Value::as_str)
        .map(str::trim)
        .filter(|seed| !seed.is_empty())
        .ok_or(Reason::NoSeed)?;
    if same_host(seed, host) {
        Ok(())
    } else {
        Err(Reason::OtherSeed(seed.to_owned()))
    }
}

/// What [`ensure`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ensured {
    Wrote,
    Kept,
}

/// Write `[forge] seed = "<host>"` at [`PATH`] under `root` when nothing is
/// there, and keep a file that already declares `host`. `.weforge` is used
/// only when it is a directory, and the file is opened only when it is a
/// regular file, so a symbolic link or a special file is kept unopened.
/// `host` is a registry host, which is already lowercase ASCII letters,
/// digits, hyphens and dots, so it needs no escaping in a TOML string.
///
/// # Errors
///
/// The reason `init` kept what it found. A file or link already at the path
/// is never changed; a `.weforge` directory this call created stays when the
/// write then fails, and a rerun writes into it.
pub fn ensure(root: &Path, host: &str) -> Result<Ensured, Reason> {
    let directory = root.join(".weforge");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(Reason::DirectoryNotADirectory),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            fs::create_dir(&directory).map_err(|error| written(&error))?;
        }
        Err(error) => return Err(read(&error)),
    }
    let path = root.join(PATH);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(format!("[forge]\nseed = \"{host}\"\n").as_bytes()) {
                drop(file);
                let _ = fs::remove_file(&path);
                return Err(written(&error));
            }
            Ok(Ensured::Wrote)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            let metadata = fs::symlink_metadata(&path).map_err(|error| read(&error))?;
            if !metadata.is_file() {
                return Err(Reason::NotAFile);
            }
            let text = fs::read(&path).map_err(|error| read(&error))?;
            classify(&text, host).map(|()| Ensured::Kept)
        }
        Err(error) => Err(written(&error)),
    }
}

fn read(error: &std::io::Error) -> Reason {
    Reason::Io(format!("cannot be read: {error}"))
}

fn written(error: &std::io::Error) -> Reason {
    Reason::Io(format!("cannot be written: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_written_template_matches() {
        assert_eq!(
            classify(b"[forge]\nseed = \"seed.example\"\n", "seed.example"),
            Ok(())
        );
    }

    #[test]
    fn a_seed_differing_in_case_and_trailing_dot_matches() {
        assert_eq!(
            classify(b"[forge]\nseed = \"Seed.Example.\"\n", "seed.example"),
            Ok(())
        );
    }

    #[test]
    fn other_tables_and_forge_keys_are_ignored() {
        assert_eq!(
            classify(
                b"# ours\n[forge]\nseed = \"seed.example\"\nlater = 1\n[other]\nx = true\n",
                "seed.example"
            ),
            Ok(())
        );
    }

    #[test]
    fn another_seed_is_named() {
        assert_eq!(
            classify(b"[forge]\nseed = \"seed.other\"\n", "seed.example"),
            Err(Reason::OtherSeed("seed.other".into()))
        );
    }

    #[test]
    fn another_seed_is_named_without_surrounding_whitespace() {
        assert_eq!(
            classify(b"[forge]\nseed = \" seed.other \"\n", "seed.example"),
            Err(Reason::OtherSeed("seed.other".into()))
        );
    }

    #[test]
    fn unparseable_text_is_not_valid_toml() {
        assert_eq!(
            classify(b"[forge\n", "seed.example"),
            Err(Reason::InvalidToml)
        );
    }

    #[test]
    fn non_utf8_text_is_not_valid_toml() {
        assert_eq!(
            classify(b"\xff\xfe", "seed.example"),
            Err(Reason::InvalidToml)
        );
    }

    #[test]
    fn an_empty_file_has_no_seed() {
        assert_eq!(classify(b"", "seed.example"), Err(Reason::NoSeed));
    }

    #[test]
    fn a_non_string_or_empty_seed_has_no_seed() {
        for text in [
            "[forge]\nseed = 123\n",
            "[forge]\nseed = true\n",
            "[forge]\nseed = \"\"\n",
            "[forge]\nseed = \"   \"\n",
            "forge = 1\n",
            "[forge]\n",
        ] {
            assert_eq!(
                classify(text.as_bytes(), "seed.example"),
                Err(Reason::NoSeed),
                "{text}"
            );
        }
    }

    #[test]
    fn a_seed_with_surrounding_whitespace_matches() {
        assert_eq!(
            classify(b"[forge]\nseed = \" seed.example \"\n", "seed.example"),
            Ok(())
        );
        assert!(same_host("\tSeed.Example. ", "seed.example"));
    }

    #[test]
    fn same_host_ignores_case_and_one_trailing_dot() {
        assert!(same_host("Seed.Example.", "seed.example"));
        assert!(!same_host("seed.example..", "seed.example"));
        assert!(!same_host("seed.example", "seed.other"));
    }

    #[test]
    fn the_warning_has_its_fixed_form() {
        assert_eq!(
            warning(&Reason::NotAFile),
            ".weforge/config.toml: is not a regular file; left unchanged"
        );
    }
}
