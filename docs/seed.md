# The WeForge seed

A Radicle seed node replicates the repositories it is told to. WeForge lets a
repository's delegates, the keys that may update it, opt it in or out
themselves: a delegate signs a one-time challenge with their Radicle key, the
registry records the request in its ledger, and a worker fetches and verifies
the repository, then seeds it. Removing a repository unseeds it and deletes its
storage.

This repository holds the software that runs this on the Radicle seed at
`seed.weforge.build`:

- the **registry**, which records which repositories belong to WeForge and has
  the seed carry out the result; and
- the **observatory**, which publishes usage statistics computed from the
  registry and the seed's storage.

The seed also serves Radicle's read-only HTTP API, radicle-httpd, as part of
the seed node. HTTPD is Radicle's; this repository documents how the seed runs
it and tests HTTPD serving from the node's profile.

This guide is written for operators of a seed like WeForge's. A repository is
named by its RID, its Radicle repository ID.

## Contracts and guides

Each program has a contract, which defines its interface, and a guide to
installing and operating it. The packages that build them are listed in the
[repository README](../README.md#this-repository).

| Tool | Contract | Installation and operations |
| --- | --- | --- |
| Registry | [Registry contract](../contracts/registry.md) and [Registry API contract](../contracts/registry-api.md) | [Registry operations](registry.md) |
| Observatory | [Observatory contract](../contracts/observatory.md) | [Observatory operations](observatory.md) |
| radicle-httpd | None: HTTPD is Radicle's | [HTTPD on the seed node](httpd.md) |

## Quick start

With Rust 1.98.0 selected by [`rust-toolchain.toml`](../rust-toolchain.toml), build
from the repository root:

```sh
export CARGO_BUILD_JOBS=2
cargo build --release -p registry -p observatory
```

Build exactly these two packages. Cargo unifies the features of a dependency
across every package in one build, so a wider selection, such as the whole
workspace, can build these programs with features this selection does not
choose, and so build different binaries. The build produces
`target/release/registry` and `target/release/observatory`.
Each program names the commit it was built from:
`target/release/registry --version` prints `registry <version> (<commit>)`,
with `-dirty` when the checkout had uncommitted changes to tracked files.
A build from a source without `.git`, such as a Git archive or a Nix
source, names no commit unless `WEFORGE_COMMIT` gives it the full 40-digit
commit ID of that source. The variable takes precedence over Git even in a
checkout, and the build records it as given, without `-dirty`, so set it only
for a source without `.git`:

```sh
WEFORGE_COMMIT=<commit> cargo build --release -p registry -p observatory
```

Install each under `/usr/local/libexec/weforge-seed` using its matching guide.
The registry requires an explicit ledger outside a dedicated Radicle profile.
`registry serve` authenticates delegates' signed requests; the program's admin
commands do not authenticate their callers.

To run the registry, continue with [Install](registry.md#install) in the
registry operations guide.

## Development and release state

Run the [everyday checks](../CONTRIBUTING.md#everyday-checks) for every change.
The native tests are ignored by default; the
[native suites](../CONTRIBUTING.md#native-suites) run them against the pinned
Radicle binaries. [CONTRIBUTING.md](../CONTRIBUTING.md) also explains how to
submit a Radicle patch.

A release passes the everyday checks and the native suites before its merge.
It is then tagged. WeForge's seed runs a release once weforge-infra
(`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`) pins and deploys it.
[Deploying the seed](release.md#deploying-the-seed) describes the deployment
going forward: the seed pinned by the release tag `releases/<version>` and
checked with `cargo xtask check-seed`. Both wait on the change to weforge-infra
requested in [Hand off](release.md#6-hand-off).
