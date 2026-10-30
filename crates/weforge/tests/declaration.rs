#![allow(clippy::unwrap_used)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use weforge::declaration::{Ensured, Reason, ensure};

const HOST: &str = "seed.example";
const TEMPLATE: &str = "[forge]\nseed = \"seed.example\"\n";

fn config(root: &Path) -> std::path::PathBuf {
    root.join(".weforge/config.toml")
}

#[test]
fn a_missing_directory_and_file_are_written() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(ensure(root.path(), HOST), Ok(Ensured::Wrote));
    assert_eq!(fs::read_to_string(config(root.path())).unwrap(), TEMPLATE);
}

#[test]
fn a_missing_file_is_written_beside_other_files() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".weforge")).unwrap();
    fs::write(root.path().join(".weforge/pages.toml"), "enabled = true\n").unwrap();
    assert_eq!(ensure(root.path(), HOST), Ok(Ensured::Wrote));
    assert_eq!(fs::read_to_string(config(root.path())).unwrap(), TEMPLATE);
    assert_eq!(
        fs::read_to_string(root.path().join(".weforge/pages.toml")).unwrap(),
        "enabled = true\n"
    );
}

#[test]
fn a_matching_file_is_kept_byte_for_byte() {
    let root = tempfile::tempdir().unwrap();
    let text = "# ours\n[forge]\nseed = \"Seed.Example.\"\nlater = 1\n[x]\ny = 2\n";
    fs::create_dir(root.path().join(".weforge")).unwrap();
    fs::write(config(root.path()), text).unwrap();
    assert_eq!(ensure(root.path(), HOST), Ok(Ensured::Kept));
    assert_eq!(fs::read_to_string(config(root.path())).unwrap(), text);
}

#[test]
fn another_seed_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let text = "[forge]\nseed = \"seed.other\"\n";
    fs::create_dir(root.path().join(".weforge")).unwrap();
    fs::write(config(root.path()), text).unwrap();
    assert_eq!(
        ensure(root.path(), HOST),
        Err(Reason::OtherSeed("seed.other".into()))
    );
    assert_eq!(fs::read_to_string(config(root.path())).unwrap(), text);
}

#[test]
fn a_directory_at_the_path_is_kept() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(config(root.path())).unwrap();
    assert_eq!(ensure(root.path(), HOST), Err(Reason::NotAFile));
    assert!(config(root.path()).is_dir());
}

#[test]
fn a_symbolic_link_at_the_path_is_kept() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".weforge")).unwrap();
    fs::write(root.path().join("elsewhere.toml"), TEMPLATE).unwrap();
    symlink("../elsewhere.toml", config(root.path())).unwrap();
    assert_eq!(ensure(root.path(), HOST), Err(Reason::NotAFile));
    assert_eq!(
        fs::read_link(config(root.path())).unwrap(),
        Path::new("../elsewhere.toml")
    );
    assert_eq!(
        fs::read_to_string(root.path().join("elsewhere.toml")).unwrap(),
        TEMPLATE
    );
}

#[test]
fn a_dangling_symbolic_link_at_the_path_is_kept() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".weforge")).unwrap();
    symlink("../missing.toml", config(root.path())).unwrap();
    assert_eq!(ensure(root.path(), HOST), Err(Reason::NotAFile));
    assert!(!root.path().join("missing.toml").exists());
}

#[test]
fn a_file_at_weforge_is_kept() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join(".weforge"), "x").unwrap();
    assert_eq!(
        ensure(root.path(), HOST),
        Err(Reason::DirectoryNotADirectory)
    );
    assert_eq!(
        fs::read_to_string(root.path().join(".weforge")).unwrap(),
        "x"
    );
}

#[test]
fn a_symbolic_link_at_weforge_is_kept() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), root.path().join(".weforge")).unwrap();
    assert_eq!(
        ensure(root.path(), HOST),
        Err(Reason::DirectoryNotADirectory)
    );
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn an_unreadable_file_is_an_io_conflict() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join(".weforge")).unwrap();
    fs::write(config(root.path()), TEMPLATE).unwrap();
    fs::set_permissions(config(root.path()), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(config(root.path())).is_ok() {
        // Mode bits deny nothing to root.
        return;
    }
    let result = ensure(root.path(), HOST);
    assert!(
        matches!(&result, Err(Reason::Io(message)) if message.starts_with("cannot be read: ")),
        "{result:?}"
    );
    let metadata = fs::metadata(config(root.path())).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o777, 0o000);
    fs::set_permissions(config(root.path()), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(fs::read_to_string(config(root.path())).unwrap(), TEMPLATE);
}

#[test]
fn a_root_that_cannot_be_written_is_an_io_conflict() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o555)).unwrap();
    if fs::create_dir(root.path().join("probe")).is_ok() {
        // Mode bits deny nothing to root.
        return;
    }
    let result = ensure(root.path(), HOST);
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(&result, Err(Reason::Io(message)) if message.starts_with("cannot be written: ")),
        "{result:?}"
    );
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}
