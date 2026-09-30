# Contributing

Contributions should make the seed reliable to operate while preserving the
observable behavior in its contracts. Keep the registry library usable by
in-process callers and the status bridge independently installable.

## Prerequisites

- Rust 1.98.0 with rustfmt and clippy, selected by
  [`rust-toolchain.toml`](rust-toolchain.toml), and a native C build toolchain;
- Git;
- OpenSSH `ssh-keygen` for the registry's signature tests;
- util-linux `unshare` with unprivileged user namespaces, or root, for the
  registry's native suite, which mounts the seed profile read-only;
- the pinned Radicle 1.10.3 CLI and sibling `radicle-node` for native tests;
- radicle-httpd 0.28.0 for HTTP acceptance; and
- a disposable x86_64 Linux VM with systemd as PID 1, root access, util-linux
  `runuser`, and ACL tools for installation tests.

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
```

The default suite covers the libraries, CLI envelopes, reconciliation with a
scripted node, storage checks, bridge framing, and qualification helpers.
Native and installation suites are marked ignored so this run needs no live
Radicle node or systemd installation.

## Native suites

Select the pinned binaries explicitly. To run every ignored test except the
separate installation test:

```sh
WEFORGE_RAD_BIN=/opt/radicle/bin/rad \
WEFORGE_HTTPD_BIN=/opt/radicle-httpd/bin/radicle-httpd \
  cargo test -- --ignored --skip documented_installation_boundary
```

The suites create disposable profiles and loopback nodes. They exercise the
registry end to end against a read-only profile, the crate's reads of native
storage and policies, the `registry` program's lifecycle and identity
handling, and HTTPD's node outage and recovery. Missing or incompatible binaries fail an
explicitly selected test; they do not silently skip it. `radicle-node` must be
installed beside the selected `rad`.

The unfiltered `cargo test -- --ignored` also selects the systemd installation
test and therefore requires its prepared VM and opt-in environment below.
Neither native development tests nor the default suite establish release
qualification.

## Installation test and qualification

The installation test changes the example services and their state. Run it only
as root in a disposable systemd VM without outbound network access. Follow the
[bridge installation guide](docs/status-bridge.md), including its check that
the test fails before installation and passes afterwards:

```sh
sudo env WEFORGE_SEED_TOOLS_INSTALL_TEST=1 \
  CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 \
  CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo test --locked --offline -p status-bridge --test installation \
  -- --ignored --exact documented_installation_boundary
```

Before release, prepare each VM in the
[qualification matrix](docs/compatibility.md#release-qualification), build the
release, install the documented bridge, and run the complete suite through the
qualifier from the clean checkout:

```sh
sudo env WEFORGE_SEED_TOOLS_INSTALL_TEST=1 CARGO_NET_OFFLINE=true \
  CARGO_BUILD_JOBS=2 CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo xtask qualify \
  --rad-bin /opt/radicle/bin/rad \
  --httpd-bin /opt/radicle-httpd/bin/radicle-httpd
```

The JSON result must contain `"ok": true` and `"skipped": 0`. Qualification
builds the release from the clean tree, then records the tree ID, test totals,
toolchain and host versions, supplied native binaries, the release binaries'
digests, and the installed service boundary. A failure, ignored or filtered
test, version mismatch, or dirty tree disqualifies that run. Preserve the output
with the release evidence for that tree and VM.

## Contract-first changes

The [contracts](contracts/) define the public interfaces. For a behavior
change, update the relevant contract, add a focused test derived from it, and
make the implementation and guide agree. Verify that the test detects the
behavior it is meant to protect. Keep JSON envelopes and exit statuses in the
CLI; library operations return typed results and errors. Changes to the shared
Radicle boundary need native tests against the pinned CLI/node pair.

Do not weaken a security, framing, timeout, native-authorization, or
explicit-profile assertion to make a test pass. When the implementation and
contract disagree, identify the discrepancy before deciding which needs to
change.

## Reporting defects

Open a Radicle issue with `rad issue open`. Include the affected contract
section, exact tool and dependency versions, command, exit status,
stdout/stderr, and the smallest non-sensitive reproduction. Issues are public,
so remove keys, private repository IDs, profile contents, hostnames, addresses,
and service-account data before sharing logs.

## Radicle patch workflow

The repository is published as `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`:

```sh
rad clone rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
cd weforge-seed-tools
git switch -c contributor/topic
# Make the contract-derived, tested change and commit it.
git push rad HEAD:refs/patches
```

Use commit subjects of the form `<area>: <imperative summary>`.

License: [MIT](LICENSE). Unless you state otherwise in writing, a contribution
you submit is offered under those same terms, and you confirm you hold the
rights to offer it.
