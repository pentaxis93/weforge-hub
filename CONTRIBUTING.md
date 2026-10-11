# Contributing

This repository holds the `weforge` command and the programs that run the
WeForge seed. Contributions to the seed should make it reliable to operate while
preserving the observable behavior in its contracts. Keep the registry library
usable by in-process callers.
Contributions to the command should serve the intent in its
[product specification](crates/weforge/docs/product-spec.md).

## Prerequisites

- Rust 1.98.0 with rustfmt and clippy, selected by
  [`rust-toolchain.toml`](rust-toolchain.toml), and a native C build toolchain;
- Git and a POSIX `sh`;
- network access to `static.rust-lang.org` for the first run of
  `cargo xtask check-macos`, and a host `ar`, which a native C build toolchain
  provides;
- network access to `index.crates.io` for `cargo xtask check-publish`, or its
  `--offline` form;
- OpenSSH `ssh-keygen` for the registry's signature tests and the `weforge`
  command's identity tests, plus `ssh-agent` for the command's tests;
- pseudo-terminals, which the `weforge` command's prompt tests open;
- util-linux `unshare` with unprivileged user namespaces, or root, for the
  registry's native suite, which mounts the seed profile read-only;
- the pinned Radicle 1.10.3 CLI and sibling `radicle-node` for native tests;
- radicle-httpd 0.28.0 for HTTP acceptance; and
- a disposable x86_64 Linux VM with systemd as PID 1, root access, and
  util-linux `runuser` and `nsenter` for installation tests.

[Compatibility and release qualification](docs/compatibility.md) gives the
verified archive prerequisites and the supported VM matrix. Use temporary,
explicit profiles for tests and experiments, with each ledger outside its
profile. Never point a test at an operator's default profile.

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
cargo xtask check-publish
```

The default suite covers the seed's libraries, CLI envelopes, reconciliation
with a scripted node, storage checks and qualification helpers, and the
`weforge` command's initialization, local environment, Radicle adapter and
registry client against fake native commands and the `registry` program's own
router, which catches drift between client and server. Native
and installation suites are marked ignored so this run needs no live Radicle
node or systemd installation.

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

`cargo xtask check-versions` checks each versioned package's version
against its release tags and `rad/main`, which it needs fetched: a
released version must be tagged once it reaches `main`, and a tagged
package must not change while it keeps that version. It also holds the
registry API's v1 fixtures, `crates/registry-api/tests/v1/`, append-only.
The [release guide](docs/release.md#versions) gives the rules, and each
failure names its fix. Pass `--main <ref>` to check against another line.

`cargo xtask check-publish` answers whether `cargo publish` would succeed for
the three packages this repository publishes to crates.io:
`weforge-conventions`, `weforge-registry-api` and `weforge`. It uploads
nothing. It checks each package's metadata and file list, then runs Cargo's
publish dry run, which reads the crates.io index. Where there is no network,
`cargo xtask check-publish --offline` works from Cargo's local copy of the
index. It makes every check but one: it does not resolve the dependencies
against the live crates.io index. A published package holds its `src/`,
`README.md`, `CHANGELOG.md` and `LICENSE`, and the command's `assets/` and
`build.rs`; a new file elsewhere in one of those crates must stay out of its
manifest's `include` list. The [release guide](docs/release.md) describes the
check's `--build` form, the version policy and the release procedure. When a
change alters what a versioned package does (the three published crates,
`registry` or `observatory`), add it to that package's `CHANGELOG.md`, under
its top heading.

## Native suites

Select the pinned binaries explicitly. To run every ignored test of the seed's
packages except the separate installation test:

```sh
WEFORGE_RAD_BIN=/opt/radicle/bin/rad \
WEFORGE_HTTPD_BIN=/opt/radicle-httpd/bin/radicle-httpd \
  cargo test --workspace --exclude weforge \
  -- --ignored --skip documented_installation_runs_httpd_as_part_of_the_node
```

Each variable names one executable file, and the programs released with it
are found beside it; the [conventions](contracts/conventions.md#test-environment-variables)
list them all. The suites create disposable profiles and loopback nodes. They exercise the
registry end to end against a read-only profile, the crate's reads of native
storage and policies, the `registry` program's lifecycle and identity
handling, and HTTPD serving what its node fetches. Missing or incompatible
binaries fail an explicitly selected test; they do not silently skip it.
`radicle-node` must be installed beside the selected `rad`.

The unfiltered `cargo test -- --ignored` also selects the systemd installation
test, which requires its prepared VM and opt-in environment below, and the
`weforge` command's native suites, which need their own prerequisites. Those
suites and their prerequisites are described in the command's
[testing guide](crates/weforge/docs/testing.md#native-suites). Neither native
development tests nor the default suite establish release qualification.

## Installation test and qualification

The installation test checks the example node and HTTPD services on the host
it runs on, and adds and removes a repository there. Run it only as root in a
disposable systemd VM without outbound network access. Follow the
[HTTPD installation guide](docs/httpd.md), including its check that the test
fails before installation and passes afterwards:

```sh
sudo env WEFORGE_INSTALL_TEST=1 \
  CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 \
  CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo test --locked --offline -p seed-httpd --test installation \
  -- --ignored --exact documented_installation_runs_httpd_as_part_of_the_node
```

Before release, prepare each VM in the
[qualification matrix](docs/compatibility.md#release-qualification), build the
release, install the node and HTTPD as documented, and run the seed's complete
suite through the qualifier from the clean checkout:

```sh
sudo env WEFORGE_INSTALL_TEST=1 CARGO_NET_OFFLINE=true \
  CARGO_BUILD_JOBS=2 CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo xtask qualify \
  --rad-bin /opt/radicle/bin/rad \
  --httpd-bin /opt/radicle-httpd/bin/radicle-httpd
```

The JSON result must contain `"ok": true` and `"skipped": 0`. Qualification
builds the release from the clean tree, then records the tree ID, test totals,
toolchain and host versions, supplied native binaries, the release binaries'
digests, and the installed node and HTTPD units, which must share the node's
`User=`, `Group=` and `RAD_HOME`. A failure, ignored or filtered
test, version mismatch, or dirty tree disqualifies that run. Preserve the output
with the release evidence for that tree and VM.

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
