# WeForge

WeForge runs services for software projects on [Radicle](https://radicle.dev),
a peer-to-peer, open-source forge built on Git. On Radicle a project is a Git
repository that also stores its issues, patches and reviews, each signed by the
key that made it. WeForge keeps registered repositories available and lets
anyone find and read them at [weforge.build](https://weforge.build). The
project stays in its own repository and keeps working without WeForge.

## Source

This repository's source is on Radicle, at `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`;
read it at
<https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr>.
GitHub holds a read-only mirror of its main branch and tags at
<https://github.com/pentaxis93/weforge-hub>. GitHub is not the forge this
repository is developed with: it takes no issues or pull requests. Propose a
change, or report a problem, with a patch or an issue on Radicle.

## How projects work

A participant is a Radicle identity: an Ed25519 key pair generated on the
participant's own machine and named by a DID such as `did:key:z6Mk…`. A key
does not reveal what holds it, and WeForge does not try to find out.

Every issue, patch, review and comment is signed by the key that made it, and
any Radicle node can verify the signature. WeForge has no accounts: the record
of what an identity has signed belongs to its key, so it stays verifiable if the
identity stops using WeForge.

The repository holds the collaboration. Code, issues, patches and reviews are
stored in it, so they move and replicate together. The repository's delegates,
the keys allowed to update it, decide its canonical state. Any Radicle node can
hold a copy of a public repository, and once signed data has reached another
node, no one can recall it, WeForge included.

## What WeForge runs

- **Seed.** `seed.weforge.build` is an always-on Radicle node that keeps
  registered repositories available while their contributors are offline.
- **Registry.** A repository's delegate registers it with WeForge, or removes
  it, by signing a one-time challenge. Removal deletes only WeForge's copy.
  Local copies and copies on other nodes are unaffected.
- **Explorer.** [weforge.build](https://weforge.build) is where you find
  repositories and read their code, issues, patches and reviews.
- **Statistics and API.** WeForge publishes public usage statistics at
  [weforge.build/stats.json](https://weforge.build/stats.json) and serves
  Radicle's read-only HTTP API at `seed.weforge.build/api/v1`.

The [Gazette](https://gazette.weforge.build) reports what is being built on
WeForge and how, for a reader who does not know the projects. It is itself a
project on WeForge.

## Start a project

The `weforge init` command adds a Git project to WeForge as a public Radicle
repository, with its files, history, branches and work in progress. Where
there is no Git repository it creates one and waits for the first commit.
On first use it installs Radicle, creates an identity and starts a local node
where they are missing. With `--json` it runs without prompts.

Install it with `curl -fsSL https://weforge.build/install.sh | sh`; the
client README's [Install section](crates/weforge/README.md#install) says what
the script checks and how to build from source. In a new directory, the first
run initializes Git and stops with `initial-commit-required`. Create a file
and commit it before continuing:

```sh
weforge init my-project
cd my-project
echo "# my-project" > README.md
git add README.md && git commit -m "First commit"
weforge init
```

In an existing Git project with a commit:

```sh
cd existing-project && weforge init
```

A coding tool can follow the setup instructions at
[weforge.build/agents.md](https://weforge.build/agents.md).

## This repository

This repository holds WeForge's software: the `weforge` command and the
programs that run the WeForge seed. They share one Cargo workspace and one
version, so a change that crosses them is one change, and one release tag names
the revision of them all. The seed's programs and the command each keep the
interface their [contracts](contracts/) define.

| Package | Purpose |
| --- | --- |
| [`weforge`](crates/weforge/) | The `weforge` command, which adds a project to WeForge through Git, Radicle and registration, and reports how WeForge sees it. |
| [`seed-radicle`](crates/seed-radicle/) | Shared library for reading Radicle storage and policies, running native actions, and checking storage safety. |
| [`registry-core`](crates/registry-core/) | The registry's domain library: the ledger and its migration, add and remove, entitlements and service nodes, reconciliation, and status verification. |
| [`registry`](crates/registry/) | The `registry` program: admin commands with JSON envelopes, and `registry serve`, the HTTPS interface for delegates' signed add and remove requests. |
| [`weforge-registry-api`](crates/registry-api/) | The registry API contract in Rust: its wire types, signed requests and evolution rules, shared by `registry serve` and the `weforge` client. |
| [`weforge-status-api`](crates/status-api/) | The service status document in Rust: what a WeForge service reports about a repository, written by the service and read by `weforge status`. |
| [`observatory`](crates/observatory/) | The `observatory` binary: publishes WeForge's public read models, starting with `stats.json`. |
| [`seed-httpd`](crates/seed-httpd/) | Native tests for radicle-httpd running as part of the seed node. |
| [`test-fixture`](crates/test-fixture/) | Fixtures shared by the native and HTTP test suites. |
| [`registry-testing`](crates/registry-testing/) | The registry's router serving a disposable site, for HTTP tests of the registry, the `weforge` command and `xtask`. |
| [`xtask`](xtask/) | The `weforge` command's macOS check through `cargo xtask check-macos`, the version check and the signed release tag through `cargo xtask check-versions` and `cargo xtask tag`, the read-only check of a deployed seed through `cargo xtask check-seed`, and the command's native registry suite against this tree's `registry` through `cargo xtask registry-native`. |

[`release/`](release/) holds the command's release build, its install script,
the registration of a release's archives in its Radicle release record, and
their tests.

To build or work on the command, start with its [README](crates/weforge/README.md).
The [release guide](docs/release.md) describes how the repository is released:
one version, one signed tag, and the command's archives published and recorded.
To run a seed like WeForge's, start with [the WeForge seed](docs/seed.md).
To publish a project's binaries on WeForge's releases service, read
[Publishing releases on WeForge](docs/releases.md).
[CONTRIBUTING.md](CONTRIBUTING.md) describes the checks every change passes and
how to submit a Radicle patch.
[`docs/adr/`](docs/adr/) records weforge's own architecture decisions.

License: [MIT](LICENSE).
