//! The observatory: `WeForge`'s public read models, computed from the registry
//! and the seed's Radicle storage and published as static files, one per
//! view.

use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use thiserror::Error;
use weforge_seed_radicle::Rid;

pub mod stats;

#[derive(Debug, Error)]
pub enum Error {
    #[error("cannot read the registered repositories: {0}")]
    Registry(#[from] weforge_registry::Error),
    #[error("cannot read registered repository {rid}: {source}")]
    Repository {
        rid: Rid,
        #[source]
        source: weforge_seed_radicle::Error,
    },
    #[error("cannot write {}: {source}", path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("cannot format the published file: {0}")]
    Format(String),
}

/// Replace `output` with `document` by writing a temporary file beside it
/// and renaming it into place, so a reader sees the old or the new file,
/// never a partial one.
///
/// # Errors
///
/// Returns [`Error::Write`] when `output`'s directory is missing or the file
/// cannot be written or renamed; the temporary file is removed and `output`
/// is unchanged.
pub fn publish(document: &str, output: &Path) -> Result<(), Error> {
    let failed = |source| Error::Write {
        path: output.to_owned(),
        source,
    };
    let name = output
        .file_name()
        .ok_or_else(|| failed(io::Error::new(io::ErrorKind::InvalidInput, "names no file")))?;
    let temporary = output.with_file_name(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .and_then(|mut file| {
            file.write_all(document.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temporary, output));
    if let Err(source) = written {
        let _ = fs::remove_file(&temporary);
        return Err(failed(source));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::Path;

    use weforge_test_fixture::TempDir;

    use super::{Error, publish};

    fn entries(directory: &Path) -> Vec<String> {
        let mut names = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        names
    }

    #[test]
    fn publish_replaces_the_output_by_rename() {
        let root = TempDir::new();
        let output = root.0.join("stats.json");
        fs::write(&output, "old\n").unwrap();
        fs::hard_link(&output, root.0.join("reader")).unwrap();

        publish("new\n", &output).unwrap();

        assert_eq!(fs::read_to_string(&output).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(root.0.join("reader")).unwrap(), "old\n");
        assert_eq!(entries(&root.0), ["reader", "stats.json"]);
    }

    #[test]
    fn publish_into_a_missing_directory_fails_and_writes_nothing() {
        let root = TempDir::new();
        let output = root.0.join("missing").join("stats.json");

        assert!(matches!(
            publish("new\n", &output),
            Err(Error::Write { .. })
        ));
        assert!(entries(&root.0).is_empty());
    }
}
