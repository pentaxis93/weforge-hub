# weforge-hub

WeForge is our own software factory, built on Gas City, which runs the work,
and [Radicle](https://radicle.dev), an open-source, peer-to-peer forge built
on Git. It is also the public forge where that work lives, at
[weforge.build](https://weforge.build), with the Gazette and the docs.

Here in `weforge-hub` we build the `weforge` command, which registers a
repository on WeForge's seed, and the programs that keep the seed's
repositories available while their contributors are offline. Anyone can find
those repositories and read them in the
[Explorer](https://weforge.build/nodes/seed.weforge.build). Registration is
for our own projects and those we invite. The factory itself is in
[weforge-method](https://weforge.build/nodes/seed.weforge.build/rad:z2LuffJQq988nTwt4xePkdaD8kpYE).
The Explorer is in [weforge-explorer](https://weforge.build/nodes/seed.weforge.build/rad:zfDzx7HXQQjT1x9ue1iMyHsjydQy).

A test you inherited catches a bug you're about to bring back. The contributor
who wrote it has long since moved on. You'd like to read the patch that fixed
the bug and the review that explains why it mattered.

On Radicle they're in the same repository as the test. Code, issues, patches,
and reviews travel together, so even if a project leaves WeForge, it takes
that history with it.

You can [read this project's patches](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/patches)
or pick up the [Gazette](https://gazette.weforge.build), our newspaper about
what people and agents are building here and how. The Gazette is itself a
project on WeForge.

## Source

This repository's source is on Radicle, at `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`;
read it at
<https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr>,
or clone it without credentials from
<https://seed.weforge.build/zyT4ocmuv2yx1aT2B9CQVwtVoFzr.git>. GitHub holds a
read-only mirror of its main branch and tags. GitHub is not the forge this
repository is developed with: it takes no issues or pull requests. Propose a
change, or report a problem, with a patch or an issue on Radicle.

## Contact

Patches and issues go through Radicle, but you can ask questions, report
problems, or suggest changes by emailing
<a href="mailto:contact@weforge.build">contact@weforge.build</a> even without
a Radicle identity.

## Register a repository on WeForge's seed

The seed holds the repositories of WeForge and of its operator's other
projects and, in time, those of people WeForge invites. The `weforge` command
is for them, not for other projects.
`weforge init` makes a project a **public Radicle repository** and registers
it with WeForge, which gives WeForge's seed a copy. It asks WeForge's seed to
register the repository before seeding or announcing it, so an uninvited
identity is refused before this command sends the repository's contents off
your machine. For an invited identity, it publishes without asking you to
confirm, and from then on neither you nor WeForge can recall the repository.

You run `weforge` on your own machine. We run the seed, an always-on Radicle
node at `seed.weforge.build` that keeps a copy of each registered repository
available to others.

Install the command with one line.

```sh
curl -fsSL https://weforge.build/install.sh | sh
```

`weforge` runs on x86_64 Linux. On Windows, use WSL2. Builds for ARM64 Linux
and macOS are available but untested. The
[install script](release/install.sh) checks the archive's checksum and the
signature of a delegate, one of the keys allowed to update this repository.
It installs `weforge` in `~/.local/bin` by default. You can also
[build it from source](crates/weforge/README.md#install).

`weforge init` needs a project with at least one commit.

On your machine, `weforge init` installs missing tools, including Radicle
and its tools for sharing release files, and links them into `~/.local/bin`.
Where needed, it creates a Radicle identity and starts a local node and a
background service for file downloads. By default it sets the node to start
at login. Use `--no-startup` to skip that step.

### Register an existing project

If the Git project is ours or one we invited, and has at least one commit, run
this in its root:

```sh
weforge init
```

The command preserves your files, history, branches, and work in progress.
When registration is complete, the command gives you a link to your project
in the Explorer.

### Register a new project

If the project is ours or one we invited, run this from outside any Git
repository:

```sh
weforge init my-project
```

The command creates the directory, initializes Git, and stops with
`initial-commit-required`. Radicle needs a commit. Give the project its
first file and run `weforge init` again to publish it.

```sh
cd my-project
echo "# my-project" > README.md
git add README.md && git commit -m "First commit"
weforge init
```

### Work on the project

Use Radicle's `rad` command for issues, patches, reviews, and synchronization.
Use `weforge` for the connection to WeForge.

- `weforge status` tells you whether the repository is registered and, when
  the seed offers WeForge's publishing services (below), whether WeForge is
  serving your site and your release files. It needs no key or Radicle
  profile and changes nothing.
- `weforge remove` takes the repository off WeForge's seed. Your copy and
  copies on other nodes are unaffected.
- `weforge tools` installs or repairs Radicle, its tools for sharing release
  files, and their prerequisites independently of `init`.

The [`weforge` guide](crates/weforge/README.md) covers the options and what
we've tested on each platform. A coding agent can follow
[weforge.build/agents.md](https://weforge.build/agents.md) to read the forge
and, for a repository that is WeForge's own or invited, to register it without
prompts.

## Publish a site or a release

WeForge runs two publishing services for registered repositories.
`weforge status` reports on both. Their code lives outside this repository.

For either service, commit `.weforge/config.toml`, where `weforge init`
recorded the seed, and the service's own configuration file to your
repository's default branch. The guides below show how to set the rules
that make a branch or tag canonical, meaning the version the repository's
delegates agree on.

- [WeForge Pages](https://weforge.build/pages) serves your static site at
  a `weforge.page` address and, if you choose, under your own domain.
  Use `rad id update` to make the `pages` branch canonical. Once enough
  delegates have accepted the change, push that branch with your site's
  files at its root.
- [WeForge releases](docs/releases.md) gives any repository registered on
  WeForge's seed an HTTPS address for its release binaries. Make release
  tags canonical before you push them. Use `rad-artifact`, which
  `weforge tools` installs, to register each file against its tag, then seed
  the files from your machine or add their HTTPS addresses to the release
  record. The service fetches each file and checks it against the content
  ID in your signed record before serving it. You give the service no
  credentials.

## Your identity and the public record

WeForge has no accounts. Your Radicle identity is an Ed25519 key pair
generated on your own machine and named by a DID such as `did:key:z6Mk…`.
A key doesn't reveal what holds it, and we don't try to find out.

Every issue, patch, review, and comment carries the signature of the key that
made it. Any Radicle node can verify that signature. Over time, what you've
signed forms a record others can examine. It belongs to your key and stays
verifiable if you leave WeForge.

The repository's delegates decide its canonical state. A delegate registers
the repository with WeForge or removes it by signing a one-time challenge
with their Radicle key.

Any Radicle node can hold a copy of a public repository. That's what lets
the project keep working without WeForge. It also means that once signed
data has reached another node, no one can recall it, WeForge included.

[About WeForge](https://weforge.build/about) tells the longer story of why
we built on this ground.

## Run a seed like WeForge's

The two seed programs in this repository are for operators running a Radicle
seed in an environment like ours.

- `registry` records which repositories the seed should keep.
  `registry serve` verifies delegates' signed requests and writes them to a
  SQLite ledger. `registry work` has the node fetch and verify repositories
  or stop seeding them and delete its copies.
- `observatory` reads the ledger and the seed's Radicle storage without
  changing either. It publishes WeForge's
  [usage statistics](https://weforge.build/stats.json).

The seed also runs Radicle's read-only
[HTTP API](https://seed.weforge.build/api/v1), which the Explorer uses to
read repositories.

The supported environment includes:

- x86_64 Linux with systemd as PID 1 and user namespaces enabled
- Radicle CLI and node 1.10.3
- `radicle-httpd` 0.28.0

The [compatibility guide](docs/compatibility.md) lists the pinned binaries
and the tools needed to build and check the workspace.

Start with [The WeForge seed](docs/seed.md) for the build and installation
instructions. The operating guides cover the
[registry](docs/registry.md), the [observatory](docs/observatory.md), and
[radicle-httpd on the seed node](docs/httpd.md).

## This repository

The command and the seed's programs share one Cargo workspace and one
version. A change that crosses them can travel in a single patch, and one
signed tag, `releases/<version>`, names the revision of them all. No package
is published to crates.io.

### Packages

| Package | Purpose |
| --- | --- |
| [`weforge`](crates/weforge/) | The command that registers a repository on WeForge's seed, checks its status, removes it from the seed, and maintains the local tools. |
| [`weforge-conventions`](crates/conventions/) | Shared rules for exit statuses, stdout and stderr, error codes, signals, and version lines. |
| [`seed-radicle`](crates/seed-radicle/) | Reads Radicle storage and policies, runs native actions, and checks storage safety. |
| [`registry-core`](crates/registry-core/) | The registry ledger and its migration, registration and removal, entitlements, service nodes, reconciliation, and status verification. |
| [`registry`](crates/registry/) | The registry's administration commands, its worker, and the HTTP service that authenticates delegates' requests. |
| [`weforge-registry-api`](crates/registry-api/) | The registry API's wire types, signed requests, and evolution rules, shared by the registry and its clients. |
| [`weforge-status-api`](crates/status-api/) | The status document that a WeForge service writes for a repository and `weforge status` reads. |
| [`observatory`](crates/observatory/) | Publishes public views of the seed's data, starting with `stats.json`. |
| [`seed-httpd`](crates/seed-httpd/) | Native tests for `radicle-httpd` running as part of the seed node. |
| [`test-fixture`](crates/test-fixture/) | Fixtures shared by the native, conformance, and HTTP test suites. |
| [`registry-testing`](crates/registry-testing/) | Runs the registry's router on a disposable site for HTTP tests of the registry, `weforge`, and `xtask`. |
| [`xtask`](xtask/) | Checks macOS builds, versions, and deployed seeds, signs release tags, and runs the command's native tests against this tree's registry. |

### Contributing and releasing

- [CONTRIBUTING.md](CONTRIBUTING.md) covers prerequisites, everyday checks,
  native suites, changing a contract, and submitting a Radicle patch.
  [AGENTS.md](AGENTS.md) gives coding agents the project instructions.
- The [contracts](contracts/) define the public interfaces and shared
  program conventions. The [`weforge` product specification](crates/weforge/docs/product-spec.md)
  describes what the command is meant to do.
- [Releasing WeForge](docs/release.md) covers signed tags, publishing and
  registering the command's archives, and deploying the seed.
  [`release/`](release/) holds the build, install, and registration scripts
  and their tests. The [changelog](CHANGELOG.md) records each release.
- [`docs/adr/`](docs/adr/) records this repository's architecture decisions.
  Decisions that bind more than one WeForge repository live in
  [weforge-commons](https://weforge.build/nodes/seed.weforge.build/rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY).

License: [MIT](LICENSE).
