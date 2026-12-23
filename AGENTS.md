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

## Branches

Kind: delivery. The canonical home is `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr` on
Radicle, as `seed.weforge.build` serves it. GitHub holds a read-only mirror of
`main` and the tags, which only the mirror writes.

A change lands by a patch to `main`, once the checks above pass and a model of
another family than its author's has reviewed it.

Work is saved once it is on `main` there, or in an open patch there that says
when it lands. A change still in work is on its branch there, owned by an open
bead of the city's that says what lands it. Push before you end, hand off, or
restart. A branch that `main` lacks and that no such patch or bead owns is
stranded, and is discarded only on the Mayor's recorded decision.

Only a tool writes `patches/<id>`: Radicle makes it for a patch's head. There
are no submodules. weforge-commons ADR 0054
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records the rule.
