//! Records the commit this build comes from, for `observatory --version`.

fn main() {
    // The workspace members the observatory builds from, and the
    // workspace's manifest and lockfile.
    conventions::build::stamp(&[
        "../conventions",
        "../registry-core",
        "../seed-radicle",
        "../../Cargo.toml",
        "../../Cargo.lock",
    ]);
}
