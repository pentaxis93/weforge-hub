//! Records the commit this build comes from, for `weforge --version`.

fn main() {
    // The workspace members the command builds from, and the workspace's
    // manifest and lockfile. `xtask`'s tests hold the list to Cargo's.
    conventions::build::stamp(&[
        "../conventions",
        "../registry-api",
        "../status-api",
        "../../Cargo.toml",
        "../../Cargo.lock",
    ]);
}
