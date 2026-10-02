//! `cargo xtask check-macos`: type-checks and lints the `weforge` client for
//! macOS on Apple Silicon, which the everyday checks never compile.
//!
//! The toolchain may be installed without `rustup`, so the command provides
//! the target's standard library itself: it downloads the pinned archive,
//! checks its SHA-256 and unpacks it into a sysroot under the workspace's
//! target directory, where later runs find it. A stub stands in for Apple's C
//! compiler, because a type check never links and the objects of the C
//! dependencies only need to exist.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest as _, Sha256};

const TARGET: &str = "aarch64-apple-darwin";

/// The standard library for `TARGET`, pinned with the toolchain in
/// `rust-toolchain.toml`. A unit test fails when the two differ.
struct RustStd {
    version: &'static str,
    /// The `rustc --version` line of the release that built the library.
    /// rustc loads only crates built by a compiler with the same version
    /// string, which a distribution's build extends with its own description.
    rustc: &'static str,
    sha256: &'static str,
}

const RUST_STD: RustStd = RustStd {
    version: "1.98.0",
    rustc: "rustc 1.98.0 (88d9e12ae 2026-08-18)",
    sha256: "48c05269ed36fb5f0a8438065156891fe59fcb868d90cfed9b7209540d54b2ce",
};

/// Stands in for Apple's C compiler. cc-rs passes the output path as `-o PATH`,
/// or as `-FoPATH` once it takes the stub for MSVC, which it does when the
/// stub prints nothing for its compiler-family probe.
const CC_STUB: &str = r#"#!/bin/sh
# Written by `cargo xtask check-macos`. A type check never links, so each
# object the C build asks for only has to exist: create it empty.
out=
while [ "$#" -gt 0 ]; do
  case $1 in
    -o) out=${2-} ;;
    -Fo?*) out=${1#-Fo} ;;
  esac
  shift
done
if [ -n "$out" ]; then
  : > "$out" || exit 1
fi
exit 0
"#;

/// Runs the check with the arguments after `check-macos`, printing Cargo's
/// output and exiting with its status.
pub(crate) fn check(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match run(arguments) {
        Ok(status) => exit_code(status),
        Err(error) => {
            eprintln!("macOS check failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(mut arguments: impl Iterator<Item = OsString>) -> Result<ExitStatus, String> {
    if let Some(argument) = arguments.next() {
        return Err(format!(
            "unexpected argument {}; usage: cargo xtask check-macos",
            argument.to_string_lossy()
        ));
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())?;
    require_toolchain(&super::first_version_line("rustc")?)?;
    let sysroot = sysroot_path(&target_directory(root)?);
    if sysroot.is_dir() {
        eprintln!("Using the macOS standard library at {}", sysroot.display());
    } else {
        let url = format!("https://static.rust-lang.org/dist/{}", archive_name());
        install(&sysroot, &download(&url)?, RUST_STD.sha256)?;
    }
    write_stub(&sysroot.join("cc"))?;
    // The encoded form keeps a sysroot path with spaces as one flag. With
    // `--target`, Cargo gives it to the Apple units only, not to the build
    // scripts and procedural macros, which still build for this host.
    let mut rustflags = OsString::from("--sysroot=");
    rustflags.push(&sysroot);
    Command::new(super::cargo())
        .args([
            "clippy",
            "-p",
            "weforge",
            "--all-targets",
            "--target",
            TARGET,
        ])
        .args(["--", "-D", "warnings"])
        .current_dir(root)
        .env("CC_aarch64_apple_darwin", sysroot.join("cc"))
        .env("AR_aarch64_apple_darwin", "ar")
        .env("CARGO_ENCODED_RUSTFLAGS", rustflags)
        .status()
        .map_err(|error| format!("cannot run cargo clippy: {error}"))
}

fn exit_code(status: ExitStatus) -> ExitCode {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

fn require_toolchain(rustc: &str) -> Result<(), String> {
    if rustc == RUST_STD.rustc {
        Ok(())
    } else {
        Err(format!(
            "the pinned macOS standard library needs {:?}, but rustc reported {rustc:?}",
            RUST_STD.rustc
        ))
    }
}

fn archive_name() -> String {
    format!("rust-std-{}-{TARGET}.tar.xz", RUST_STD.version)
}

fn target_directory(root: &Path) -> Result<PathBuf, String> {
    let output = super::command_output(
        Command::new(super::cargo())
            .args(["metadata", "--format-version", "1", "--no-deps"])
            .current_dir(root),
        Duration::from_mins(1),
    )?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let metadata: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("cannot parse cargo metadata: {error}"))?;
    metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata reported no target directory".to_owned())
}

fn sysroot_path(target_directory: &Path) -> PathBuf {
    target_directory
        .join("macos-sysroot")
        .join(RUST_STD.version)
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    eprintln!("Downloading {url}");
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .timeout(Duration::from_mins(10))
        .build()
        .map_err(|error| format!("cannot start an HTTPS client: {error}"))?;
    let response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("cannot download {url}: {}", with_sources(&error)))?;
    let bytes = response
        .bytes()
        .map_err(|error| format!("cannot download {url}: {}", with_sources(&error)))?;
    Ok(bytes.to_vec())
}

/// Formats `error` followed by its sources, which reqwest leaves out of its
/// own message.
fn with_sources(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// Installs the standard library in `archive` as the sysroot at `sysroot`.
/// The sysroot appears only once every step has succeeded, so a failure leaves nothing a later run would reuse.
/// When a concurrent run installs it first, its sysroot is kept: both were
/// unpacked from the same pinned archive.
fn install(sysroot: &Path, archive: &[u8], sha256: &str) -> Result<(), String> {
    let parent = sysroot
        .parent()
        .ok_or_else(|| format!("sysroot {} has no parent", sysroot.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    let staging = parent.join(format!(".staging-{}", std::process::id()));
    let result =
        stage(&staging, archive, sha256).and_then(|staged| match fs::rename(&staged, sysroot) {
            Err(_) if sysroot.is_dir() => Ok(()),
            moved => moved.map_err(|error| {
                format!(
                    "cannot move the sysroot into {}: {error}",
                    sysroot.display()
                )
            }),
        });
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Verifies and unpacks `archive` under `staging`, returning the staged
/// sysroot.
fn stage(staging: &Path, archive: &[u8], sha256: &str) -> Result<PathBuf, String> {
    let actual = format!("{:x}", Sha256::digest(archive));
    if actual != sha256 {
        return Err(format!(
            "{} has SHA-256 {actual}, but {sha256} is pinned",
            archive_name()
        ));
    }
    let _ = fs::remove_dir_all(staging);
    let unpacked = staging.join("archive");
    tar::Archive::new(xz2::read::XzDecoder::new(archive))
        .unpack(&unpacked)
        .map_err(|error| format!("cannot unpack {}: {error}", archive_name()))?;
    let sysroot = staging.join("sysroot");
    let rustlib = sysroot.join("lib").join("rustlib");
    fs::create_dir_all(&rustlib)
        .map_err(|error| format!("cannot create {}: {error}", rustlib.display()))?;
    let library = unpacked
        .join(format!("rust-std-{}-{TARGET}", RUST_STD.version))
        .join(format!("rust-std-{TARGET}"))
        .join("lib")
        .join("rustlib")
        .join(TARGET);
    fs::rename(&library, rustlib.join(TARGET)).map_err(|error| {
        format!(
            "{} has no lib/rustlib/{TARGET} where expected: {error}",
            archive_name()
        )
    })?;
    Ok(sysroot)
}

/// Writes the C compiler stub at `path`, replacing the one an earlier run
/// wrote so that a change to the stub takes effect. The stub is renamed into
/// place, which leaves a concurrent run's copy intact while it executes.
fn write_stub(path: &Path) -> Result<(), String> {
    let mut written = path.as_os_str().to_owned();
    written.push(format!(".{}", std::process::id()));
    let written = PathBuf::from(written);
    fs::write(&written, CC_STUB)
        .and_then(|()| fs::set_permissions(&written, fs::Permissions::from_mode(0o755)))
        .and_then(|()| fs::rename(&written, path))
        .map_err(|error| {
            let _ = fs::remove_file(&written);
            format!(
                "cannot write the C compiler stub {}: {error}",
                path.display()
            )
        })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use sha2::{Digest as _, Sha256};

    use super::{RUST_STD, TARGET, download, install, require_toolchain, write_stub};

    #[test]
    fn pinned_standard_library_follows_the_toolchain() {
        let toolchain = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../rust-toolchain.toml"),
        )
        .unwrap();
        let channel = toolchain
            .lines()
            .find_map(|line| line.trim().strip_prefix("channel = "))
            .unwrap()
            .trim_matches('"');
        let update = "rust-toolchain.toml moved: update RUST_STD's version, rustc and sha256 \
                      in xtask/src/macos.rs";
        assert_eq!(channel, RUST_STD.version, "{update}");
        assert!(
            RUST_STD
                .rustc
                .starts_with(&format!("rustc {} (", RUST_STD.version)),
            "{update}"
        );
    }

    #[test]
    fn check_refuses_another_toolchain() {
        assert!(require_toolchain("rustc 1.98.0 (88d9e12ae 2026-08-18)").is_ok());
        assert!(require_toolchain("rustc 1.99.0 (0123456789 2026-09-29)").is_err());
        assert!(require_toolchain("rustc 1.98.01 (0123456789 2026-08-18)").is_err());
        assert!(
            require_toolchain("rustc 1.98.0 (88d9e12ae 2026-08-18) (Fedora 1.98.0-1.fc44)")
                .is_err()
        );
    }

    #[test]
    fn failed_download_names_its_cause() {
        let error = download("https://127.0.0.1:9/rust-std.tar.xz").unwrap_err();
        assert!(
            error.starts_with("cannot download https://127.0.0.1:9/rust-std.tar.xz: "),
            "{error}"
        );
        assert!(error.contains("(Connect)"), "{error}");
    }

    #[test]
    fn verified_archive_becomes_a_sysroot() {
        let directory = temporary("install");
        let sysroot = directory.join(RUST_STD.version);
        let archive = archive(&format!(
            "rust-std-{}-{TARGET}/rust-std-{TARGET}/lib/rustlib/{TARGET}/lib/libcore.rlib",
            RUST_STD.version
        ));
        install(&sysroot, &archive, &digest(&archive)).unwrap();
        assert_eq!(
            fs::read(sysroot.join(format!("lib/rustlib/{TARGET}/lib/libcore.rlib"))).unwrap(),
            b"rlib"
        );
        assert_eq!(entries(&directory), [RUST_STD.version]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn install_keeps_a_sysroot_a_concurrent_run_installed() {
        let directory = temporary("concurrent");
        let sysroot = directory.join(RUST_STD.version);
        fs::create_dir_all(sysroot.join("lib")).unwrap();
        let archive = archive(&format!(
            "rust-std-{}-{TARGET}/rust-std-{TARGET}/lib/rustlib/{TARGET}/lib/libcore.rlib",
            RUST_STD.version
        ));
        install(&sysroot, &archive, &digest(&archive)).unwrap();
        assert_eq!(entries(&directory), [RUST_STD.version]);
        assert_eq!(entries(&sysroot), ["lib"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn failed_install_leaves_no_sysroot() {
        let directory = temporary("rejected");
        let sysroot = directory.join(RUST_STD.version);
        let good = archive(&format!(
            "rust-std-{}-{TARGET}/rust-std-{TARGET}/lib/rustlib/{TARGET}/lib/libcore.rlib",
            RUST_STD.version
        ));
        let wrong_layout = archive("rust-std/lib/libcore.rlib");
        let not_xz = b"not an xz archive".to_vec();
        let cases = [
            (&good, "0".repeat(64), "SHA-256"),
            (&not_xz, digest(&not_xz), "cannot unpack"),
            (&wrong_layout, digest(&wrong_layout), "no lib/rustlib"),
        ];
        for (archive, sha256, reason) in cases {
            let error = install(&sysroot, archive, &sha256).unwrap_err();
            assert!(error.contains(reason), "{error}");
            assert!(entries(&directory).is_empty(), "{:?}", entries(&directory));
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn stub_creates_an_empty_object_at_its_output_argument() {
        let directory = temporary("stub");
        fs::create_dir_all(&directory).unwrap();
        let stub = directory.join("cc");
        fs::write(&stub, "#!/bin/sh\nexit 1\n").unwrap();
        write_stub(&stub).unwrap();
        assert_eq!(entries(&directory), ["cc"]);
        let object = directory.join("separate.o");
        let joined = directory.join("joined.o");
        let mut joined_argument = std::ffi::OsString::from("-Fo");
        joined_argument.push(&joined);
        for arguments in [
            vec![
                "-c".into(),
                "input.c".into(),
                "-o".into(),
                object.clone().into_os_string(),
            ],
            vec!["-c".into(), joined_argument, "input.c".into()],
            vec!["-E".into(), "detect.c".into()],
        ] {
            let status = run_stub(&stub, &arguments).unwrap();
            assert!(status.success(), "{arguments:?}");
        }
        assert_eq!(fs::read(&object).unwrap(), b"");
        assert_eq!(fs::read(&joined).unwrap(), b"");
        fs::remove_dir_all(directory).unwrap();
    }

    fn run_stub(
        stub: &Path,
        arguments: &[std::ffi::OsString],
    ) -> std::io::Result<std::process::ExitStatus> {
        for attempt in 0..5 {
            match Command::new(stub).args(arguments).status() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 4 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result,
            }
        }
        unreachable!("the final attempt returns its result")
    }

    fn archive(path: &str) -> Vec<u8> {
        let mut builder = tar::Builder::new(xz2::write::XzEncoder::new(Vec::new(), 6));
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, path, &b"rlib"[..])
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap()
    }

    fn digest(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn entries(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    fn temporary(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("xtask-macos-{label}-{}", std::process::id()))
    }
}
