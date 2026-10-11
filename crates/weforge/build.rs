//! Records the commit this build comes from, for `weforge --version`.

fn main() {
    // The workspace members the command builds from, and the workspace's
    // manifest and lockfile.
    conventions::build::stamp(&[
        "../conventions",
        "../registry-api",
        "../../Cargo.toml",
        "../../Cargo.lock",
    ]);
}
