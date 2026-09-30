# weforge-seed-tools

A Radicle seed node replicates the repositories it is told to. WeForge lets a
repository's delegates, the keys that may update it, opt it in or out
themselves: a delegate signs a one-time challenge with their Radicle key, the
registry records the request in its ledger, and a worker fetches and verifies
the repository, then seeds it. Removing a repository unseeds it and deletes its
storage.

`weforge-seed-tools` holds the software that runs this on the Radicle seed at
`seed.weforge.build`:

- the **registry**, which records which repositories belong to WeForge and has
  the seed carry out the result;
- the **observatory**, which publishes usage statistics computed from the
  registry and the seed's storage; and
- a read-only **status bridge**, which lets radicle-httpd request node status
  and configuration without access to the node's administrative socket.

It is written for operators of a seed like WeForge's. A repository is named by
its RID, its Radicle repository ID.

## Workspace

| Package | Purpose |
| --- | --- |
| [`weforge-seed-radicle`](crates/seed-radicle/) | Shared library for reading Radicle storage and policies, running native actions, and checking storage safety. |
| [`weforge-registry`](crates/registry/) | The registry's domain library: the ledger, add and remove, reconciliation, and status verification. |
| [`registry-cli`](crates/registry-cli/) | The `registry` program: admin commands with JSON envelopes, and `registry serve`, the HTTPS interface for delegates' signed add and remove requests. |
| [`weforge-observatory`](crates/observatory/) | The `observatory` binary: publishes WeForge's public read models, starting with `stats.json`. |
| [`status-bridge`](crates/status-bridge/) | The independently installable `radicle-status-bridge` binary. Its `status-bridge-test-probe` binary supports installation tests. |
| [`weforge-test-fixture`](crates/test-fixture/) | Unpublished fixtures shared by the native and HTTP test suites. |
| [`xtask`](xtask/) | Release qualification through `cargo xtask qualify`. |

The three operator tools have separate contracts and guides:

| Tool | Contract | Installation and operations |
| --- | --- | --- |
| Registry | [Registry contract](contracts/registry.md) and [Registry API contract](contracts/registry-api.md) | [Registry operations](docs/registry.md) |
| Observatory | [Observatory contract](contracts/observatory.md) | [Observatory operations](docs/observatory.md) |
| Read-only status bridge | [Bridge contract](contracts/node-status-bridge.md) | [Bridge installation](docs/status-bridge.md) |

## Quick start

With Rust 1.98.0 selected by [`rust-toolchain.toml`](rust-toolchain.toml), build
from the repository root:

```sh
export CARGO_BUILD_JOBS=2
cargo build --release
target/release/radicle-status-bridge --help
```

The build produces `target/release/registry`, `target/release/observatory`
and `target/release/radicle-status-bridge`. Install each under
`/usr/local/libexec/weforge-seed` using its matching guide. The registry
requires an explicit ledger outside a dedicated Radicle profile. `registry
serve` authenticates delegates' signed requests; the program's admin commands
do not authenticate their callers. Normal bridge operation requires a
connected UNIX socket on stdin, supplied by socket activation.

To run the registry, continue with [Install](docs/registry.md#install) in the
registry operations guide.

## Development and release state

Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and
`cargo test` for everyday development. Native and systemd integration tests are
ignored by default; a passing default suite does not qualify a release.
[CONTRIBUTING.md](CONTRIBUTING.md) explains how to select those tests and submit
a Radicle patch.

The release qualifier runs the complete suite and rejects failures, skipped or
filtered tests, version mismatches, and a dirty checkout:

```sh
sudo env WEFORGE_SEED_TOOLS_INSTALL_TEST=1 CARGO_NET_OFFLINE=true \
  CARGO_BUILD_JOBS=2 CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo xtask qualify \
  --rad-bin /opt/radicle/bin/rad \
  --httpd-bin /opt/radicle-httpd/bin/radicle-httpd
```

Run it only after preparing and installing the bridge in a clean, disposable
systemd VM as described in [Compatibility and release qualification](docs/compatibility.md).
Qualification applies to the clean Git tree and environment recorded in its
JSON evidence; a build alone makes no release claim.

The repository is published on Radicle as `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`.

License: [MIT](LICENSE).
