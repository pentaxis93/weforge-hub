# Releasing WeForge's programs

This guide is for whoever releases WeForge's programs: the `weforge`
command, published to [crates.io](https://crates.io), and the seed's
`registry` and `observatory`, deployed to the seed by WeForge Operations.
Every release follows one of the procedures below, and each makes a tag.

**The command has not been released.** The crates.io procedure has not
been run; two parts of it were rehearsed on 2026-10-03: the checks run from
a clean checkout under [Before any release](#before-any-release), and
[the clean build](#the-clean-build). The seed's programs are released by
their own procedure, and their tags and changelogs record each release.

## Three kinds of version

They are never conflated, and each has one owner.

| Kind | Example | Describes | Changes by |
| --- | --- | --- | --- |
| Release version | `registry 0.1.0-dev` | One package | [Versions](#versions), below |
| Wire contract | `weforge-registry-v1` | The registry's HTTP API | [Its evolution rule](../contracts/registry-api.md#evolution) |
| Data format version | `schema_version`, the ledger's `user_version` | One document or file | Its own contract |

A client and a seed never compare release versions; whether they fit is
decided by the wire contract both speak, which the seed names at
`GET /registry`. A release version is for people and operators.

A version names a release, not binary bytes. Builds of one revision for
different platforms, toolchains or flags differ, and an unchanged package
keeps its version on later commits. The release tag names the source
revision, and an artifact's checksum names one built binary; ops records
the tag, its commit and each checksum together.

## Versions

`weforge`, `weforge-conventions`, `weforge-registry-api`, `registry` and
`observatory` each have a release version and a `CHANGELOG.md`. The list is
`VERSIONED` in [`xtask/src/versions.rs`](../xtask/src/versions.rs). Every
other package of the workspace is never released, keeps `publish = false`,
and has no maintained version: a change in one of them is a change to each
versioned package built from it.

**Grammar.** A version is `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-dev.N`, with N a
positive integer without leading zeros. No other pre-release label, and no
`+` build metadata.

| Manifest | Meaning | Tag |
| --- | --- | --- |
| `0.2.0-dev` | Work toward 0.2.0, not released | none |
| `0.2.0-dev.1` | Development release 1 of 0.2.0 | `weforge-0.2.0-dev.1` |
| `0.2.0` | Release; the only kind the production seed runs | `weforge-0.2.0` |

`X.Y.Z-dev.N` and `X.Y.Z` are the released forms. Tagged builds sort in
the order they were cut: `0.2.0-dev.1 < 0.2.0-dev.2 < 0.2.0`. A `-dev`
build sits outside that order, and its commit identifies it.

**The rule.** A released version names one source revision, its tag's
commit. Once it is tagged, nothing the package is built from may change
while it keeps that version: its directory and those of the workspace
packages it builds from, its entries in `Cargo.lock`, the root
`Cargo.toml` (except the `[workspace.dependencies]` entries it does not
inherit), `.cargo/` and `rust-toolchain.toml`.

The seed's release build selects its two programs and nothing else,
`cargo build --release -p registry -p observatory`, and Cargo unifies the
features of a dependency across every package in one build. So for
`registry` and `observatory`, what a package is built from also includes
the tables that choose features (`dependencies`, `build-dependencies`,
their target-specific forms and `features`) of the other program and of
every workspace package either program builds from, and the
`[workspace.dependencies]` entries those tables inherit. No other member is
in that build, so a change to the manifest or sources of `xtask`, a test
crate or `seed-httpd` touches no release unless it moves a `Cargo.lock` entry
a program reaches. The build leaves out every package's
`dev-dependencies`, so a dependency only tests use belongs there: it then
chooses no feature for a program, though it still counts for its own
package through that package's manifest and `Cargo.lock` entry. An optional
dependency counts even when no build enables it. The packages published to crates.io,
`weforge` and its two libraries, are built alone, by `cargo install` or by
a dependent's build, and for them those tables do not count.

**Raising.** The first change to a package after its version was tagged
sets `-dev`: from `0.1.0` to `0.1.1-dev`, or to `0.2.0-dev` when the change
breaks the package's contract. A later breaking change raises it again,
from `0.1.1-dev` to `0.2.0-dev`. After `0.2.0-dev.1`, the next change
returns to `0.2.0-dev`. A package that does not change keeps its tagged
version, so a registry release does not force a new `weforge`. A raise
touches the manifest, the changelog's top heading and, through
`cargo build`, `Cargo.lock`; the checks name the exact version to set.

**Before 1.0,** a change that breaks the package's contract raises the
minor version, and any other change the patch version. The contracts are
[contracts/weforge.md](../contracts/weforge.md) for `weforge`,
[contracts/registry.md](../contracts/registry.md) and
[contracts/registry-api.md](../contracts/registry-api.md) for `registry`,
[contracts/observatory.md](../contracts/observatory.md) for `observatory`,
and the Rust interface for the two libraries, which follow Cargo's reading
of semantic versioning. A requirement on a library, in the root manifest's
`[workspace.dependencies]`, is exactly that library's version.

**Changelogs record releases, not development releases.** The top `## `
heading is the version without its suffix. The paragraph under it begins
"Not yet released." while the manifest says `-dev` or `-dev.N`, and begins
with the release date, such as `2026-10-12`, once it is bare. Entries
accumulate under that heading across development releases; a development
release appears only as its tag.

**The checks.** `cargo test` holds each manifest to the grammar and its
changelog, and each library requirement to the library's version, without
Git. `cargo xtask check-versions`, one of the
[everyday checks](../CONTRIBUTING.md#everyday-checks), reads the tags and
`rad/main`:

- an unreleased base is above every release and at least the highest
  development release's base;
- an untagged development release is above every tag and numbered one above
  the last of its base;
- an untagged release is above every tag;
- a tagged version's tag is annotated, on a commit carrying that version,
  the same in commit and kind locally and on `rad`, and nothing the package
  is built from has changed since; and
- a released version is tagged once it is on `main`: the check fails a
  released version without a tag when `main` has the commit that set that
  version, or `main`'s manifest carries it. Before the merge, such as in a
  release patch still under review, the version needs no tag yet. A clone that
  has not fetched the tags fails here, and the message says to fetch them.

The fixtures are compared where the checked-out branch left `main`. A branch
that does not contain `main` may meet tags and versions made since it left,
so its failures end by saying to rebase onto `main` and check again.

## Tags

A release tag is `<package>-<version>`, annotated with the message
`<package> <version>`, on the `main` commit the release is made from.
`cargo xtask tag` makes them:

```sh
cargo xtask tag [--commit <commit>] [--main <ref>]
```

`--main` names the main line, `rad/main` unless given, and the remote it
belongs to, `rad`, is where the command fetches tags and where it tells you
to push them. `--commit` defaults to the main line's head, and the commit
must be checked out, because the packages' inputs are read from the
checkout. The command fetches the remote's tags first, then refuses a
commit not on the main line or not checked out, uncommitted changes, remote
tags it cannot read, a local and a remote tag of one name that disagree on
commit or on kind (annotated or lightweight), and any version
`check-versions` would refuse. For each package whose version at that
commit is a released form, it keeps an existing tag that still holds, and
creates the missing one. It creates every tag or none, and never moves or
recreates one. It pushes nothing: it prints the `git push rad …` command
for every release tag of the versions at the commit that `rad` does not
have yet, including one an earlier release left on an earlier commit, so
running it again after a failed push names the whole push again.

A tag reaches other clones and the seed's HTTPS path only because the
repository's identity carries a canonical-refs rule, `xyz.radicle.crefs`,
for `refs/tags/*`. A tag pushed before that rule was accepted never becomes
canonical. Before tagging, run `rad sync --fetch` so that
`cargo xtask tag` sees every delegate's tags.

## A development release

Of any versioned package:

1. A patch sets `X.Y.Z-dev.N`, passes the checks and is merged.
2. With the merged `main` checked out (`git checkout --detach rad/main`),
   run `cargo xtask tag`, then the push it prints.
3. Whoever tests installs exactly that build, with no checkout:

   ```sh
   cargo install --locked --git https://seed.weforge.build/zyT4ocmuv2yx1aT2B9CQVwtVoFzr.git \
     --tag weforge-0.2.0-dev.1 weforge
   ```

   and `weforge --version` prints `weforge 0.2.0-dev.1 (<commit>)`.

Development releases of `registry` and `observatory` are never deployed to
production.

## A seed release

Of `registry` or `observatory`:

1. A patch sets each released program's `X.Y.Z` and dates its changelog
   entry.
2. Before the merge, its head passes the
   [everyday checks](../CONTRIBUTING.md#everyday-checks) and the seed's
   [native suites](../CONTRIBUTING.md#native-suites). A fix found there is
   a new commit in the patch, and the new head is checked again.
3. The checked head is fast-forwarded onto `main`. With it checked out,
   run `cargo xtask tag --commit <checked head>`, then the push it prints.
4. WeForge Operations pins each tag with its resolved commit and the
   checksum of each binary it builds, and deploys it.
5. Ops checks on the host that each deployed program's `--version` names
   the pinned version and commit. For an observatory release, it runs the
   deployed program once through its service and checks that the run
   exited 0 and published a valid stats file newer than the deployment.
   Then, from a Git clone of this repository at the pinned tag, it runs
   `cargo xtask check-seed` against production, with
   `--expect registry-X.Y.Z` when the registry was released. If any check
   fails, ops restores the previous pins, and the fix is a new version.

`cargo xtask check-seed` runs from a Git clone of this repository, such as
the one at the pinned tag: a source archive has no Git history for it to use.
It changes nothing on the seed. It reads the seed's discovery document, a
challenge, the registration of this repository and a shallow clone through
the public HTTPS path, and the stats document from `--stats <url>`,
`https://weforge.build/stats.json` by default, where production publishes it
and not at the seed's origin. `--expect registry-X.Y.Z` also reads the
release tags from the seed's public HTTPS clone URL, with plain `git` and no
Radicle tool. It writes them into the clone, under
`refs/remotes/xtask-check-seed/`, and
accepts the tag only if the seed has it, it is annotated and on a commit
carrying that version, and a local tag of that name, if the clone has one,
is annotated too and on the same commit. It then requires the discovery
document to name that version and commit. A tag becomes visible on the seed
only after the repository's canonical-refs rule for tags is accepted (see
[Tags](#tags)); until then `--expect` refuses it, even when the clone has
the tag itself, so a deployment cannot pass against a tag nobody else can
read.

## A command release

Of `weforge` and its libraries, to crates.io. These sections are the
procedure. As in a seed release, the merged release commit is tagged first,
and the upload is made from that tag.

A published version is permanent. It can be yanked, which stops new projects
selecting it, but it cannot be deleted or replaced. A mistake is repaired
only by a later version, so the release is made from a tree that has passed
every check below.

### What is published

Three packages, in this order, because a published crate may depend only on
published crates:

| Order | Package | Directory | What it is |
| --- | --- | --- | --- |
| 1 | `weforge-conventions` | `crates/conventions` | The conventions WeForge's programs share. |
| 2 | `weforge-registry-api` | `crates/registry-api` | The registry API contract in Rust. |
| 3 | `weforge` | `crates/weforge` | The command. |

Every other package of the workspace keeps `publish = false`. The list is
`PUBLISHED` in [`xtask/src/publish.rs`](../xtask/src/publish.rs), and a test
there fails when a manifest and the list disagree.

Each package carries its `src/`, its `README.md`, `CHANGELOG.md` and
`LICENSE`, and for the command its `assets/` and `build.rs`. Tests, test programs and the
command's `docs/` stay in the repository. `LICENSE` in each crate directory
is a symbolic link to the repository's [LICENSE](../LICENSE); Cargo packages
the text.

### The check

`cargo xtask check-publish` answers whether the publish would succeed from
this tree. It uploads nothing and needs no crates.io account.

```sh
cargo xtask check-publish
```

It checks that each published package allows publication and has a
description, licence, repository link and README; that its file list is what
[What is published](#what-is-published) says; and, through Cargo's publish
dry run, that the packages can be assembled and every dependency resolves.
Cargo's lines `warning: ignoring test …` and `warning: ignoring example …`
are expected: they name the targets left out of the package. So is
`warning: aborting upload due to dry run`.

| Form | What it adds | Needs |
| --- | --- | --- |
| `cargo xtask check-publish` | The everyday form. Takes about ten seconds. | Network access to `index.crates.io`. |
| `cargo xtask check-publish --offline` | Packages without Cargo's dry run, from Cargo's local copy of the index. | No network. The dependencies must already be in Cargo's cache, as they are after any build. |
| `cargo xtask check-publish --build` | Also builds each package from its packaged files, which catches a source file that reaches outside its crate, and checks that the packaged `weforge --version` names the commit Cargo recorded in the package. | The network, about three minutes at two build jobs from an empty target directory without debug information and longer with it, and about 0.8 GB there without debug information or 2 GB with it. |

Without network access the everyday form fails after three attempts with
`failed to update registry crates-io`. The `--build` form writes the command
it built to `debug/weforge` in the target directory, replacing the one an
ordinary build wrote there, after removing that file so that only the
packaged build can satisfy the check.

### Before the first release

Once, the owner:

1. signs in to [crates.io](https://crates.io) with a GitHub account;
2. verifies an email address in the account settings, which crates.io
   requires before a first publish;
3. creates an API token there; and
4. gives it to Cargo on the machine that will publish:

   ```sh
   cargo login
   ```

   Cargo asks for the token and stores it in `~/.cargo/credentials.toml`.
   No other host needs it.

Check that the three names are still free. All three were on 2026-10-03. If
`weforge` has been taken, the package takes another name and the command
stays `weforge`.

### Before any release

1. The production seed runs a full release that serves the wire contract the
   command speaks, which `cargo xtask check-seed` confirms, and carries this
   repository, so the links on crates.io resolve.
2. The command has been qualified against the live seed at the tree being
   released.
3. The versions and changelogs are set, the
   [launch passages](#launch-passages) carry their launch text, and the
   change is merged to `main`.
4. The merged commit is tagged and the tags are pushed, so that
   `cargo xtask check-versions` accepts a released version on `main`.
   Fetch the merged `main`, check it out, and tag it:

   ```sh
   git fetch rad
   git checkout --detach rad/main
   cargo xtask tag
   ```

   then run the `git push rad …` command it prints. It tags each package
   whose version is a released form without a tag, so a later release tags
   only the crates whose version changed. A tag records the commit the
   release is made from, not a finished upload.
5. From a clean checkout of that tagged commit, the everyday checks and the
   build form of the publish check pass:

   ```sh
   export CARGO_BUILD_JOBS=2
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   cargo xtask check-versions
   cargo xtask check-macos
   cargo xtask check-publish --build
   ```

### The release

1. From the tagged commit, publish the three packages in order. Cargo
   returns from each command once the package has appeared in the index. If
   it reports that it timed out waiting, wait until `cargo search` shows the
   package before running the next command.

   ```sh
   cargo publish -p weforge-conventions
   cargo publish -p weforge-registry-api
   cargo publish -p weforge
   ```

   `cargo publish` refuses a tree with uncommitted changes. Do not pass
   `--allow-dirty`.

   These three commands are the first release. A later release publishes
   only the crates whose version changed, in the same order.

2. On a machine that is not the build host, install the command from
   crates.io and run it:

   ```sh
   cargo install --locked weforge
   weforge --version
   ```

   It prints `weforge <version> (<commit>)`, where `<commit>` is the
   tagged commit, without `-dirty`.

### Launch passages

Until the upload, the documents say that the command has not been released.
These passages change in the release's own patch, before the upload:

| File | Passage | Launch text |
| --- | --- | --- |
| [`crates/weforge/README.md`](../crates/weforge/README.md) | The Install section's first paragraph and its command, down to "installs it as `~/.cargo/bin/weforge`". | The command below, then "Cargo builds the command and installs it as `~/.cargo/bin/weforge`." The prerequisites and the `--locked` paragraph stay. |
| [`crates/weforge/README.md`](../crates/weforge/README.md) | "The command has not been released." under "What has been verified". | Remove it, and bring the paragraph's account of the live run up to date. |
| [`crates/conventions/README.md`](../crates/conventions/README.md) | "It has not been released yet: version 0.1.0 is not on crates.io." | Remove it. |
| [`crates/registry-api/README.md`](../crates/registry-api/README.md) | "It has not been released yet: version 0.1.0 is not on crates.io." | Remove it. |
| Each crate's `CHANGELOG.md` | "Not yet released." under 0.1.0. | The release date. |
| [`README.md`](../README.md) | "Until the command's first release, build it from this repository …" and "The command has not yet been released." | "Install it with `cargo install --locked weforge`. The client README's Install section lists what the build needs.", keeping the link to that section, and remove the second sentence. |
| [`AGENTS.md`](../AGENTS.md) | "…which has not yet been run." | The date of the first release. |
| This guide | "The command has not been released." and the rest of its paragraph about the crates.io procedure. | The command's first release, with its date. |

The Install section's launch command:

```sh
cargo install --locked weforge
```

If a release is abandoned after its patch is merged, revert the launch
passages in a patch of their own, so that `main` does not describe a release
that did not happen. If a library was uploaded before the release was
abandoned, that crate is released: keep the launch text in its README and
changelog, and have this guide's opening say which versions are published
and that the command is not.

### When a release fails part way

Each upload is independent and permanent. If the first or second succeeds
and a later one fails, the libraries are published without the command,
which is harmless: nobody depends on them yet. The tags are already made and
stay where they are, because a tag records the commit the release is made
from, not a finished upload. Fix the cause, check out the tagged commit and
resume at the crate that failed, from the same tag. Do not publish an already
published version again; Cargo refuses it.

If the fix changes a crate that was already published, that crate needs a
new version, and so does the command's dependency on it. That is a new
release, with its own patch and tag.

### Yanking

Yanking a version stops new projects selecting it. Projects that already
have it in a lockfile keep working, and `cargo install --locked weforge`
installs the newest version that is not yanked. Publish the replacement
first, then yank:

```sh
cargo yank --version 0.1.0 weforge
```

`cargo yank --version 0.1.0 --undo weforge` reverses it. Yanking deletes
nothing: a secret published by mistake stays public and must be revoked.

### The clean build

The nearest rehearsal of `cargo install` that is possible before the upload
is to build the packages on a machine that has only what the client README's
Install section lists. On 2026-10-03 the build form of the check passed that
way in new Fedora 44 and Debian 12 VMs, and the `weforge` it built answered
`--version` and `--help`:

| Distribution | Installed beside Rust 1.98.0 |
| --- | --- |
| Fedora 44 | `gcc` |
| Debian 12 | `gcc`, `libc6-dev` |

The command's C dependencies (libgit2, zlib, liblzma, SQLite and ring's
cryptography) are compiled from sources their crates carry, so the build
needs a C compiler and no library packages, `make`, CMake or `git`. The
binary links only the C library and GCC's runtime library, `libgcc_s`.

Repeat the run when a dependency with C code is added or the list of
supported distributions changes. It does not exercise the download from
crates.io, which first happens at the release.

## Field tests

Field tests are occasional runs by hand, on a machine or account set aside
for them and never on the owner's working node, to see what using
`weforge` is like. They are not a release gate.
