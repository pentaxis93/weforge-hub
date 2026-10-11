//! Records the commit this build comes from, for `registry --version`, the
//! listening event and the discovery document, `GET /registry`.

fn main() {
    // The workspace members the registry builds from, and the workspace's
    // manifest and lockfile. `xtask`'s tests hold the list to Cargo's.
    conventions::build::stamp(&[
        "../conventions",
        "../registry-api",
        "../registry-core",
        "../seed-radicle",
        "../test-fixture",
        "../../Cargo.toml",
        "../../Cargo.lock",
    ]);
}
