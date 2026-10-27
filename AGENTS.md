# Project instructions

The [contracts](contracts/) define the services' public interfaces, and the
[product specification](crates/weforge/docs/product-spec.md) governs the
`weforge` client's product intent. [CONTRIBUTING.md](CONTRIBUTING.md) gives the
prerequisites, the rules for changing a contract and the native suites.

Decisions that bind more than one WeForge repository are recorded in weforge-ecosystem (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`), a private repository; a change that touches such a decision cites the record there or proposes one.

Checks, from the repository root:

    export CARGO_BUILD_JOBS=2
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo xtask check-versions
    cargo xtask check-macos
    cargo xtask check-publish

Delivery: none from this repository. A change is done once its patch is merged
to `main`; command changes reach users with the next command release. The seed
at `seed.weforge.build` takes a revision when WeForge Operations
(`rad:z3ndq6bqb61mu7hUwfwFjZDZNJEJb`) pins its release tag, by the
[seed-release procedure](docs/release.md#a-seed-release). The `weforge` command
is built and signed here and published on weforge.build by WeForge Operations,
by the [command-release procedure](docs/release.md#a-command-release),
first run on 2026-10-13.
