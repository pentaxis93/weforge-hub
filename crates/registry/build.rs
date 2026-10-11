//! Records the commit this build comes from, for `registry --version`, the
//! listening event and `GET /registry/v1`.

fn main() {
    // The workspace members the registry builds from, and the workspace's
    // manifest and lockfile.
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
