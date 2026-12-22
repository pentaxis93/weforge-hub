# Project instructions

The [contracts](contracts/) define the services' public interfaces, and the
[product specification](crates/weforge/docs/product-spec.md) governs the
`weforge` client's product intent. [CONTRIBUTING.md](CONTRIBUTING.md) gives the
prerequisites, the rules for changing a contract and the native suites.

Decisions that bind more than one WeForge repository are recorded in weforge-commons (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`), a public repository; a feature that touches such a decision cites the record there or proposes one.

Checks, from the repository root:

    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo xtask check-versions
    cargo xtask check-macos

On shared hosts, set `CARGO_BUILD_JOBS=2` to limit build concurrency.

Delivery: none from this repository. A feature is done once its patch is merged
to `main`; command changes reach users with the next final release, made by
the [release procedure](docs/release.md#the-release-procedure). A release is
tagged, its `weforge` archives are built and signed, and they are registered in
its Radicle release record, here; weforge-infra
(`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`) publishes them on weforge.build, and the
seed at `seed.weforge.build` takes a revision when weforge-infra pins it, as
[Deploying the seed](docs/release.md#deploying-the-seed) describes.
