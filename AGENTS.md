# Project instructions

The [contracts](contracts/) define the public interfaces, and
[CONTRIBUTING.md](CONTRIBUTING.md) gives the prerequisites, the rules for
changing a contract and the native and installation suites.

Checks, from the repository root:

    export CARGO_BUILD_JOBS=2
    cargo fmt --check
    cargo clippy --all-targets -- -D warnings
    cargo test

Delivery: none from this repository. A change is done once its patch is merged
to `main`. The seed at `seed.weforge.build` takes a revision when WeForge
Operations (`rad:z3ndq6bqb61mu7hUwfwFjZDZNJEJb`) pins it, after the
[release qualification](docs/compatibility.md#release-qualification).
