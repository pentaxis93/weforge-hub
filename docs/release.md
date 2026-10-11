# Releasing the `weforge` command

This guide is for whoever publishes the `weforge` command to
[crates.io](https://crates.io), the Rust community's package registry. Once
it is there, anyone with a Rust toolchain installs it with
`cargo install --locked weforge`.

**Nothing has been published yet.** The procedure below has not been run. It
waits for WeForge to open to the public. Two parts of it were rehearsed on
2026-10-03: the checks of step 4 under
[Before any release](#before-any-release), and
[the clean build](#the-clean-build). The account, the seed's revision, the
qualification against the live seed, the launch text, the upload, the
install from crates.io and the tags were not.

A published version is permanent. It can be yanked, which stops new projects
selecting it, but it cannot be deleted or replaced. A mistake is repaired
only by a later version, so the release is made from a tree that has passed
every check below.

## What is published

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

## Versions

Each crate is versioned on its own, from 0.1.0. A crate's version changes
when that crate changes.

- **The libraries follow Cargo's reading of semantic versioning.** Before
  1.0, a change that breaks a dependant raises the minor version (0.1 to
  0.2), and a compatible change raises the patch version (0.1.0 to 0.1.1).
  Cargo assumes this when it selects versions, so any other practice breaks
  dependants silently.
- **The command's version describes the command.** A change that breaks the
  [client contract](../contracts/weforge.md) raises the minor version before
  1.0.
- **A crate's version is independent of the others'.** The command's
  dependency on each library names the version it needs, in
  `[workspace.dependencies]` of the root [`Cargo.toml`](../Cargo.toml). When
  a library's version changes, change it there too.
- **The registry API crate's version is not the wire version.** The wire
  contract is `weforge-registry-v1` and evolves by the rule in the
  [registry API contract](../contracts/registry-api.md#evolution). The
  crate's version describes its Rust interface, and a new crate version may
  speak the same wire contract.
- **Old versions are not maintained.** A fix is a new version. A version
  with a serious defect is yanked once its replacement is published.

To change a version, edit `version` in the crate's `Cargo.toml`, add an entry
at the top of its `CHANGELOG.md`, and run `cargo build` so that `Cargo.lock`
follows.

## The check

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

## Before the first release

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

## Before any release

1. The seed runs a revision that serves the contract the command speaks, and
   carries this repository, so the links on crates.io resolve.
2. The command has been qualified against the live seed at the tree being
   released.
3. The versions and changelogs are set, the
   [launch passages](#launch-passages) carry their launch text, and the
   change is merged to `main`.
4. From a clean checkout of that `main`, the everyday checks and the build
   form of the publish check pass:

   ```sh
   export CARGO_BUILD_JOBS=2
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo test
   cargo xtask check-macos
   cargo xtask check-publish --build
   ```

## The release

1. Publish the three packages in order. Cargo returns from each command once
   the package has appeared in the index. If it reports that it timed out
   waiting, wait until `cargo search` shows the package before running the
   next command.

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
   released commit, without `-dirty`.

3. Tag the released commit with each crate's name and version, and push the
   tags:

   ```sh
   git tag weforge-conventions-0.1.0
   git tag weforge-registry-api-0.1.0
   git tag weforge-0.1.0
   git push rad weforge-conventions-0.1.0 weforge-registry-api-0.1.0 weforge-0.1.0
   ```

   A later release tags only the crates it published.

## Launch passages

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
| This guide | "Nothing has been published yet" and its paragraph. | The versions published and their dates. |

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

## When a release fails part way

Each upload is independent and permanent. If the first or second succeeds
and a later one fails, the libraries are published without the command,
which is harmless: nobody depends on them yet. Fix the cause and resume at
the crate that failed. Do not publish an already published version again;
Cargo refuses it.

If the fix changes a crate that was already published, that crate needs a
new version, and so does the command's dependency on it.

## Yanking

Yanking a version stops new projects selecting it. Projects that already
have it in a lockfile keep working, and `cargo install --locked weforge`
installs the newest version that is not yanked. Publish the replacement
first, then yank:

```sh
cargo yank --version 0.1.0 weforge
```

`cargo yank --version 0.1.0 --undo weforge` reverses it. Yanking deletes
nothing: a secret published by mistake stays public and must be revoked.

## The clean build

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
