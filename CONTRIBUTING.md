# Contributing

This repository holds the `weforge` command and the programs that run the
WeForge seed. Contributions to the seed should make it reliable to operate while
preserving the observable behavior in its contracts. Keep the registry library
usable by in-process callers.
Contributions to the command should serve the intent in its
[product specification](crates/weforge/docs/product-spec.md).

The decisions that bind more than one WeForge repository, this one included,
are recorded in WeForge Commons, a public Radicle repository
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`): clone it with `rad clone
rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY` or read it at
<https://weforge.build/nodes/seed.weforge.build/rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY>.
Anyone may propose a decision, or a change to one, there by opening an issue or
a patch.

## Prerequisites

- Rust 1.98.0 with rustfmt and clippy, selected by
  [`rust-toolchain.toml`](rust-toolchain.toml), and a native C build toolchain;
- Git and a POSIX `sh`;
- shellcheck and Podman for changes under `release/`;
- network access to `static.rust-lang.org` for the first run of
  `cargo xtask check-macos`, and a host `ar`, which a native C build toolchain
  provides;
- OpenSSH `ssh-keygen` for the registry's signature tests, the `weforge`
  command's identity tests and `cargo xtask check-versions`, which verifies a
  release tag's signature, plus `ssh-agent` and `ssh-add` for the command's
  tests and xtask's;
- the Radicle `rad` CLI, with the Radicle key loaded in `ssh-agent`, for
  `cargo xtask tag`;
- pseudo-terminals, which the `weforge` command's prompt tests open;
- Git, OpenSSH and the shell utilities, which the suites that keep an
  installed Radicle out find on `PATH` rather than assume at `/usr/bin` or
  `/bin`;
- util-linux `unshare` with unprivileged user namespaces, or root, for the
  registry's native suite, which mounts the seed profile read-only;
- the pinned Radicle 1.10.3 CLI and sibling `radicle-node` for native
  tests; and
- radicle-httpd 0.28.0 for HTTP acceptance.

The [compatibility guide](docs/compatibility.md) gives the supported
environment and the pinned Radicle and HTTPD archives, with how to verify
them. Use temporary, explicit profiles for tests and experiments, with each
ledger outside its profile. Never point a test at an operator's default
profile.

## Everyday checks

Run these commands from the repository root. Limit build concurrency on shared
hosts:

```sh
export CARGO_BUILD_JOBS=2
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo xtask check-versions
cargo xtask check-macos
```

A change under `release/` also passes the install script's checks and
`release/test-register`, in
[Changing the install script](docs/release.md#changing-the-install-script).

The default suite covers the seed's libraries, CLI envelopes, reconciliation
with a scripted node and storage checks, and the `weforge` command's
initialization, local environment, Radicle adapter and registry client against
fake native commands and the `registry` program's own router, which catches
drift between client and server. Native suites are marked ignored so this run
needs no live Radicle node.

`cargo xtask check-macos` type-checks and lints the `weforge` command, its
tests included, for macOS on Apple Silicon (`aarch64-apple-darwin`). The other
checks compile only for the host, so without it a change can break the
command's macOS code unnoticed. Run it for every change, not only for changes
to macOS code. It compiles the command and never runs it: the macOS support has
never been run or qualified on a Mac. The first run downloads Rust 1.98.0's
standard library for that target from `static.rust-lang.org`, checks it against
the SHA-256 pinned in [`xtask/src/macos.rs`](xtask/src/macos.rs) and keeps it in
`macos-sysroot/` under Cargo's target directory, where later runs reuse it.
The check's build for that target and the standard library add about 0.8 GB
to the target directory.
When `rust-toolchain.toml` moves to another Rust version, update the pinned
version, `rustc --version` line and SHA-256 together, taking the line from the
official release's `rustc --version` and the SHA-256 from the archive's
published `.sha256` file; `xtask`'s tests fail until the pin matches the
toolchain.

`cargo xtask check-versions` checks the version in the root `Cargo.toml`
against the `releases/*` tags and `rad/main`, which it needs fetched. A
released or candidate version must be tagged once it reaches `main`; a tagged
commit is the last at its version, so the first change after a release raises
the version; and a release tag's signature must verify against the allowed
signers in `release/install.sh` at the tag's commit. It also holds the registry API's v1
fixtures, `crates/registry-api/tests/v1/`, append-only. The
[release guide](docs/release.md#versions) gives the rules, and each failure
names its fix. Pass `--main <ref>` to check against another line.

When a change alters what the `weforge` command or the seed's `registry` or
`observatory` does, or the interface of a library another program builds on,
such as `weforge-registry-api` or `weforge-status-api`, add it to the root
[`CHANGELOG.md`](CHANGELOG.md), under its top heading. The repository has
[one version](docs/release.md#versions), and no package is published to
crates.io.

## Native suites

Select the pinned binaries explicitly. To run every ignored test of the seed's
packages:

```sh
WEFORGE_RAD_BIN=/opt/radicle/bin/rad \
WEFORGE_HTTPD_BIN=/opt/radicle-httpd/bin/radicle-httpd \
  cargo test --workspace --exclude weforge -- --ignored
```

Each variable names one executable file, and the programs released with it
are found beside it; the [conventions](contracts/conventions.md#test-environment-variables)
list them all. The suites create disposable profiles and loopback nodes. They exercise the
registry end to end against a read-only profile, the crate's reads of native
storage and policies, the `registry` program's lifecycle and identity
handling, and HTTPD serving what its node fetches. Missing or incompatible
binaries fail an explicitly selected test; they do not silently skip it.
`radicle-node` must be installed beside the selected `rad`.

The unfiltered `cargo test -- --ignored` also selects the `weforge` command's
native suites, which need their own prerequisites. Those suites and their
prerequisites are described in the command's
[testing guide](crates/weforge/docs/testing.md#native-suites). A release
passes the seed's native suites and the everyday checks before its merge, as
the [release procedure](docs/release.md#1-patch) describes.

## Contract-first changes

The [contracts](contracts/) define the seed services' public interfaces and
what a caller of the `weforge` command may rely on. The
[program conventions](contracts/conventions.md) are the rules every program
shares: exit statuses, what goes to stdout and stderr, the form of an error
code, what a signal does and the version line. A new binary states its mode
there, follows the rules through the `weforge-conventions` crate and gains a
conformance test (`tests/conformance.rs`) built on `test_fixture::conformance`.
It names its build in its version line: `conventions` is its build-dependency,
its `build.rs` calls `conventions::build::stamp` with the workspace members it
builds from and the workspace's `Cargo.toml` and `Cargo.lock`, its clap
command takes `version = conventions::version!().to_string()`, and the list of
stamping packages in `xtask/src/stamp.rs` names it.

For a service behavior change, update the relevant contract, add a focused test
derived from it, and make the implementation and guide agree. Verify that the
test detects the behavior it is meant to protect. Keep JSON envelopes and exit
statuses in the CLI; library operations return typed results and errors. Changes
to the shared Radicle boundary need native tests against the pinned CLI/node pair.

For a command behavior change, use the
[product specification](crates/weforge/docs/product-spec.md) to establish the
intended behavior, update the [client contract](contracts/weforge.md) when the
report, a code or an ending changes, and make the tests, implementation and
guide agree.

Do not weaken a security, framing, timeout, native-authorization, or
explicit-profile assertion to make a test pass. When the implementation and
contract disagree, identify the discrepancy before deciding which needs to
change.

## Reporting defects

Open a Radicle issue with `rad issue open`. Include the affected contract or
product specification section, exact tool and dependency versions, command,
exit status, stdout/stderr, and the smallest non-sensitive reproduction. Issues
are public, so remove keys, private repository IDs, profile contents, hostnames,
addresses, and service-account data before sharing logs.

## Radicle patch workflow

The repository is published as `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`:

```sh
rad clone rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
cd weforge
git switch -c contributor/topic
# Make the intended, tested change and commit it.
git push rad HEAD:refs/patches
```

Use commit subjects of the form `<area>: <imperative summary>`.

License: [MIT](LICENSE). Unless you state otherwise in writing, a contribution
you submit is offered under those same terms, and you confirm you hold the
rights to offer it.
