# Releasing WeForge

This guide is for whoever releases this repository. The repository has one
version, and one release is one signed tag, `releases/<version>`, on a
`main` commit. Every release builds, signs and publishes the `weforge`
command's archives on weforge.build, whether or not the command changed, and
registers them in a Radicle release record against the tag. weforge.build
counts those records as the repository's releases. The seed's `registry` and
`observatory` are built from the same tag by ops, who operate weforge.build
and the seed from weforge-infra, when they deploy it.

## Three kinds of version

They are never conflated, and each has one owner.

| Kind | Example | Describes | Changes by |
| --- | --- | --- | --- |
| Release version | `weforge 0.2.0-dev` | The repository | [Versions](#versions), below |
| Wire contract | `weforge-registry-v1` | The registry's HTTP API | [Its evolution rule](../contracts/registry-api.md#evolution) |
| Data format version | `schema_version`, the ledger's `user_version` | One document or file | Its own contract |

A client and a seed never compare release versions; whether they fit is
decided by the wire contract both speak, which the seed names at
`GET /registry`. A release version is for people and operators.

A version names a release, not binary bytes. Builds of one revision for
different platforms, toolchains or flags differ. The release tag names the
source revision, and an archive's checksum, or its content identifier (CID)
in the release record, names one built file; ops records the tag, its commit
and each checksum together.

## Versions

The root `Cargo.toml` carries the version in `[workspace.package]`, and every
member of the workspace inherits it with `version.workspace = true`. Each
program reports it with the commit it was built from, such as
`weforge 0.2.0 (<commit>)`, and the registry's discovery document names it.
One [`CHANGELOG.md`](../CHANGELOG.md), at the root, records what each release
changed. No package is published to crates.io: every member carries
`publish = false`, and a member depends on another by path, without a version
requirement.

**Grammar.** A version is `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`, with N a
positive integer without leading zeros. No other pre-release label, and no
`+` build metadata.

| Manifest | Meaning | Tag |
| --- | --- | --- |
| `0.2.0-dev` | Work toward 0.2.0, not released | none |
| `0.2.0-rc.1` | [Release candidate](#release-candidates) 1 of 0.2.0 | `releases/0.2.0-rc.1` |
| `0.2.0` | Release 0.2.0 | `releases/0.2.0` |

`X.Y.Z-rc.N` and `X.Y.Z` are the released forms, and each gets a tag. They
sort in the order they are cut: `0.2.0-dev < 0.2.0-rc.1 < 0.2.0-rc.2 <
0.2.0`. A `-dev` build is never tagged, and its commit identifies it.

**A tagged commit is the last at its version.** A released version names one
source revision, its tag's commit, so the repository does not change while it
keeps that version: the first change after a release raises the version.

**Raising.** Before 1.0, a change that breaks any contract under
[`contracts/`](../contracts/) raises the minor version, and any other change
the patch version. The first change after `0.2.0` sets `0.2.1-dev`, or
`0.3.0-dev` when it breaks a contract; a later breaking change raises
`0.2.1-dev` to `0.3.0-dev`. After `0.2.0-rc.1`, the next change returns to
`0.2.0-dev`. A raise touches the manifest, the changelog's top heading and,
through `cargo build`, `Cargo.lock`; the checks name the exact version to
set.

**The changelog records releases.** Its top `## ` heading is the version
without its suffix. The paragraph under it begins "Not yet released." while
the manifest says `-dev` or `-rc.N`, and begins with the release date, such as
`2026-10-28`, once the version is bare. Entries accumulate under that heading
across candidates; a candidate appears only as its tag.

**The checks.** `cargo test` holds the manifests to these rules without Git:

- the version follows the grammar, every member inherits it and is
  unpublished, a dependency on a member names no version, and the changelog's
  top heading and its first line agree with the version.

`cargo xtask check-versions`, one of the
[everyday checks](../CONTRIBUTING.md#everyday-checks), reads the release tags,
local and fetched from `rad`, and `rad/main`:

- a `-dev` version's base is above every final release and at least the base of
  the highest release candidate, so `0.2.0-dev` is the working state after
  `releases/0.2.0-rc.1`;
- an untagged release candidate is above every tag and numbered one above the
  last candidate of its base, and an untagged release is above every tag;
- a tagged version's tag is annotated, on a commit carrying that version, the
  same in commit and kind locally and on `rad`, and the checkout matches that
  commit in every tracked file: a commit after the tag must have raised the
  version;
- a tagged version's tag carries an SSH signature by a key between the
  `# BEGIN allowed signers` and `# END allowed signers` lines of
  [`release/install.sh`](../release/install.sh) at the tag's commit, the keys
  that sign releases.
  The check runs `git verify-tag` with that block as Git's allowed signers
  file, so a signature by any key in the block passes, and a signature by
  another key, a GPG or X.509 signature, or none fails; and
- a released or candidate version is tagged once it is on `main`: the check
  fails a released form without a tag when `main` has the commit that set
  that version, or `main`'s manifest carries it. Before the merge, such as in
  a release patch still under review, the version needs no tag yet. A clone
  that has not fetched the tags fails here, and the message says to fetch
  them.

These rules read `releases/*` tags only. The seven package tags made before
the repository had one version, such as `weforge-0.1.0` and `registry-0.1.1`,
are outside them: the checks neither read nor verify them, and nothing moves
them.

The checks compare against `main` where the checked-out branch left it. A
branch that does not contain `main` may meet tags and versions made since it
left, so its failures end by saying to rebase onto `main` and check again.

## Tags

A release tag is `releases/<version>`, annotated with the message
`Release <version>` and signed with the Radicle key of the delegate who tags,
on the `main` commit that carries that version. `cargo xtask tag` makes it:

```sh
cargo xtask tag [--commit <commit>] [--main <ref>]
```

`--main` names the main line, `rad/main` unless given, and the remote it
belongs to, `rad`, is where the command fetches tags and where it tells you
to push. `--commit` defaults to the main line's head, and the commit must be
checked out.

Git signs the tag, and Git signs with whatever key it is configured with, so
before tagging the command checks that the key is the one the release checks
accept. It refuses unless:

- `gpg.format` is `ssh`;
- `user.signingKey` is `key::` followed by the key `rad self --ssh-key`
  prints, your Radicle key; and
- that key is between the allowed signers lines of `release/install.sh`.

Set the first two once, in the checkout:

```sh
git config gpg.format ssh
git config user.signingKey "key::$(rad self --ssh-key)"
```

With a literal key, Git signs through `ssh-agent`, so the Radicle key must be
in the agent, as `rad auth` puts it.

The command fetches the remote's tags first. It then refuses uncommitted
changes to tracked files, a commit not on the main line or not checked out,
remote tags it cannot read, a local and a remote tag of one name that
disagree on commit or on kind (annotated or lightweight), a version at the
commit that is not a released form, and any version `check-versions` would
refuse. When the version already has a tag that still holds, it keeps it;
otherwise it creates the one tag. It never moves or recreates a tag. It
pushes nothing: it prints `git push rad releases/<version>` while `rad` does
not have the tag, so running it again after a failed push prints the push
again.

A tag reaches other clones and the seed's HTTPS path because the repository's
identity carries a canonical-refs rule, `xyz.radicle.crefs`, for
`refs/tags/*`, which accepts a tag pushed by any one delegate. A tag pushed
before that rule was accepted never becomes canonical. Before tagging, run
`rad sync --fetch` so that `cargo xtask tag` sees every delegate's tags.

## Release candidates

A release candidate, `X.Y.Z-rc.N`, is a release. It is tagged
`releases/X.Y.Z-rc.N`, built and signed, published under its version,
registered in its own release record and counted by weforge.build. It differs
from a final release in one way: it does not move `latest`, so the install
script does not install it unless asked by name. A tester runs the
candidate's own install script, which accepts its version:

```sh
curl -fsSL https://weforge.build/releases/weforge/0.2.0-rc.1/install.sh | WEFORGE_VERSION=0.2.0-rc.1 sh
```

The script at `https://weforge.build/install.sh` is the latest final
release's, and 0.1.0's accepts no candidate version.

Ops may deploy a candidate to the production seed to try it on a small scale
before the final release, and checks that deployment with
`cargo xtask check-seed --expect releases/X.Y.Z-rc.N`, as
[Deploying the seed](#deploying-the-seed) describes.

After a candidate, the next change returns to `X.Y.Z-dev`, and the final
release `X.Y.Z` is a later commit with its own tag. A cycle with two
candidates therefore adds three records, and three to the site's count.

## The release procedure

A release, final or candidate, runs these steps in order:

1. [Patch](#1-patch) the version and changelog, and pass the checks.
2. [Merge](#2-merge) the checked head onto `main`.
3. [Tag and push](#3-tag-and-push) the merged commit.
4. [Build](#4-build) and sign the archives from the tag.
5. [Qualify](#5-qualify) the build by installing it as a user would.
6. [Hand off](#6-hand-off) the files to weforge-infra.
7. [Publish](#7-publish): ops serves them on weforge.build.
8. [Register](#8-register) the published archives in the release record.
9. [Verify](#9-verify) that the record has reached the network.

The build, qualification and registration run on the build host, which holds
a delegate's Radicle key, babbie's. The key never leaves it.

### 1. Patch

A patch sets the version to `X.Y.Z-rc.N` or `X.Y.Z` in the root `Cargo.toml`.
For a final release it replaces "Not yet released." under the changelog's top
heading with the release date; a candidate keeps "Not yet released.". Run
`cargo build` so that `Cargo.lock` follows.

Before the merge, the patch's head passes the
[everyday checks](../CONTRIBUTING.md#everyday-checks) and the seed's
[native suites](../CONTRIBUTING.md#native-suites), and the production seed
serves the wire contract the command speaks, which `cargo xtask check-seed`
confirms. A fix found there is a new commit in the patch, and the new head is
checked again.

### 2. Merge

The checked head is fast-forwarded onto `main`, so the commit that is tagged
is the commit that was checked.

### 3. Tag and push

With [signing configured](#tags), tag the merged commit:

```sh
rad sync --fetch
git fetch rad
git checkout --detach rad/main
cargo xtask tag
```

then run the `git push rad releases/<version>` it prints. From a clean
checkout of the tag, the everyday checks pass.

### 4. Build

The release is four archives of the `weforge` command, one per target:

| Target | Platform | Tested |
| --- | --- | --- |
| `x86_64-unknown-linux-musl` | Linux on x86_64, and Windows through WSL2 | Yes |
| `aarch64-unknown-linux-musl` | Linux on ARM64 | No, unless the build host has emulation; the install script warns |
| `x86_64-apple-darwin` | macOS on Intel | No |
| `aarch64-apple-darwin` | macOS on Apple Silicon | No |

For each target, `weforge-<version>-<target>.tar.gz` holds
`weforge-<version>-<target>/weforge` and `LICENSE`, with its SHA-256 checksum
in `.tar.gz.sha256` and a signature in `.tar.gz.sig`. The release also
carries `install.sh` with its `.sha256` and `.sig`. Each signature is made by
`ssh-keygen -Y sign -n file` with a delegate's key, and the install script
accepts a signature by any key between its allowed signers lines: those of
the delegates babbie, mani and oreb. When the delegates change, a patch of its
own changes those lines before the next release.

When the build has changed since the last release, rehearse it first, from
any clean commit:

```sh
release/build --rehearse
```

The rehearsal signs with a throwaway key and writes to
`release/artifacts/rehearsal-<version>/`. Never publish it.

Then, with the tag checked out (`git checkout releases/<version>`), on the
build host, load the Radicle key into `ssh-agent` first if it has a
passphrase, or expect one prompt per file:

```sh
release/build
```

It refuses unless `HEAD` is the annotated tag `releases/<version>` of the
version in the root `Cargo.toml`. It builds the four targets with
`cargo zigbuild` in a container, from a Git archive of the tag, with
`SOURCE_DATE_EPOCH` set from the tagged commit and the commit recorded for
`weforge --version`. It packs the archives, writes their checksums, signs
every file with the machine's Radicle key, and checks every signature against
`install.sh`'s allowed signers. The files are in
`release/artifacts/<version>/`. Podman must see the checkout at the same path;
on the WeForge build host, set `PODMAN='ssh babbie-host podman'`.

### 5. Qualify

Before handing anything over, install the built archives the way a user
will, in a clean container, and run the command against the live seed.
`weforge init` registers a throwaway repository there, and `weforge remove`
takes it off again:

```sh
version=0.2.0-rc.1 # example: set version to the release being qualified
q=$PWD/target/qualify
rm -rf "$q" && mkdir -p "$q/$version"
cp release/artifacts/$version/* "$q/$version/"
echo "$version" >"$q/latest"
cat >"$q/qualify.sh" <<EOF
set -eu
apt-get update && apt-get install -y --no-install-recommends ca-certificates curl git openssh-client
WEFORGE_DOWNLOAD_URL=file://$q sh $q/$version/install.sh
export PATH=\$HOME/.local/bin:\$PATH
weforge --version
git config --global user.name qualify
git config --global user.email qualify@weforge.build
git init -q /root/qualify && cd /root/qualify
echo "# qualify" >README.md && git add README.md && git commit -qm "First commit"
weforge init --alias qualify --no-startup --json
weforge remove --yes --json
EOF
${PODMAN:-podman} run --rm -v "$q:$q:Z" docker.io/library/debian:12 sh "$q/qualify.sh"
```

`weforge --version` must print `weforge <version> (<tag commit>)`, and both
JSON reports must succeed. On ARM64 the same run needs emulation on the build
host (`podman run --arch arm64`); say in the hand-off issue whether it ran.
The macOS archives are built and signed but not run.

### 6. Hand off

weforge.build and the seed are operated from weforge-infra
(`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`), where the seed's pins have lived since
2026-10-22. Open an issue there naming the version, whether it is a candidate,
its tag and commit, and every file's checksum:

```sh
(cd release/artifacts/$version && sha256sum -- *)
```

The procedure from here on needs a change to weforge-infra: its publisher
accepting `X.Y.Z-rc.N`, its records naming the tag `releases/<version>`, the
seed pinned by that tag, and `cargo xtask check-seed --expect
releases/<version>` run after each deployment. That change is requested and
must land before the first candidate, `releases/0.2.0-rc.1`, is published.

Requested in weforge-infra issue `b2e159ce60d72fb6da0cf810d5aaf3d4f0b833ef`
(`rad issue show b2e159ce60d72fb6da0cf810d5aaf3d4f0b833ef --repo
rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`).

### 7. Publish

Ops records the checksums, copies the directory to the host and publishes it
under `/releases/weforge/<version>/`. weforge.build serves:

| Path | Content |
| --- | --- |
| `/install.sh` | The latest final release's install script |
| `/releases/weforge/latest` | The latest final release's version, on one line |
| `/releases/weforge/<version>/<file>` | Every file of each release, candidates included |

For a final release, ops also writes its version to `/releases/weforge/latest`
and serves its `install.sh` at `/install.sh`. A candidate changes neither.
After a final release's publication, on a clean machine,

```sh
curl -fsSL https://weforge.build/install.sh | sh
```

installs it, and `weforge init` runs through.

### 8. Register

Once ops confirms publication, register the archives in the release record,
on the build host, with the tag checked out. The script needs the pinned
`rad-artifact` 0.20.0, as [the testing guide](../crates/weforge/docs/testing.md)
states, and relies on its `cid` subcommand:

```sh
release/register
```

It refuses unless `HEAD` is the annotated tag `releases/<version>` and
`release/artifacts/<version>/` holds exactly the four archives. It then
downloads each archive from weforge.build and compares the bytes with the
local file, and computes each archive's CID with `rad-artifact cid`. Only when
all four match does it register anything: for each archive,
`rad-artifact register` with `--revision releases/<version>` and the file's
name, whose first call creates the record linked to the canonical tag, then
`rad-artifact location add` with that CID and the archive's weforge.build URL.
It prints the record with `rad-artifact show releases/<version> --pretty`.
A location is announced only once it serves the registered bytes, and ops's
confirmation is checked rather than trusted.

Re-running is safe: the download check runs again, and both `rad-artifact`
commands are idempotent per author. `WEFORGE_RAD_ARTIFACT_BIN` names the
`rad-artifact` to run, and `WEFORGE_DOWNLOAD_URL` where the releases are
published, `https://weforge.build/releases/weforge` by default.

Only the archives are registered, not their `.sha256` and `.sig` files and
not `install.sh`. A CID is itself a content hash, and the checksums and
signatures exist for the install script's own check, which reads them from
weforge.build; radicle-artifact registers its own releases the same way.

The record is signed by the key that registers it. `rad-artifact` announces
it to the network; if the node was offline, run `rad sync` once it is up.

### 9. Verify

The release is done when the record is visible beyond the build host: on
another node, after

```sh
rad sync --fetch rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
```

has fetched the repository,

```sh
rad-artifact show releases/<version> --repo rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
```

lists the four archives with their weforge.build locations, or the seed's
next stats run counts the record. The observatory counts every
`dev.radicle.artifact` object once per repository, with or without a tag or
artifacts. That is not the same count as `rad-artifact stats`, which hides a
release that has no artifacts.

## Deploying the seed

Ops decides when the seed runs a release, final or candidate; nothing obliges
the seed to run every release. To deploy one, ops builds `registry` and
`observatory` with Nix from a source archive of the tag, passing its commit
as `WEFORGE_COMMIT`, pins `releases/<version>` with that commit and the
checksum of each binary it builds, and deploys them.

On the host, ops checks that each deployed program's `--version` names the
pinned version and commit. It runs the deployed observatory once through its
service and checks that the run exited 0 and published a valid stats file
newer than the deployment. Then, from a Git clone of this repository at the
pinned tag, it runs:

```sh
cargo xtask check-seed --expect releases/<version>
```

If any check fails, ops restores the previous pins, and the fix is a new
version. Pinning by the release tag and running `check-seed` are part of the
weforge-infra change requested in [Hand off](#6-hand-off).

`cargo xtask check-seed` runs from a Git clone of this repository, such as
the one at the pinned tag: a source archive has no Git history for it to use.
It changes nothing on the seed. It reads the seed's discovery document, a
challenge, the registration of this repository and a shallow clone through
the public HTTPS path, and the stats document from `--stats <url>`,
`https://weforge.build/stats.json` by default, where production publishes it
and not at the seed's origin. `--expect releases/<version>` also reads the
release tags from the seed's public HTTPS clone URL, with plain `git` and no
Radicle tool. It writes them into the clone, under
`refs/remotes/xtask-check-seed/`, and accepts the tag only if the seed has
it, it is annotated and on a commit carrying that version, and a local tag of
that name, if the clone has one, is annotated too and on the same commit. It
then requires the discovery document to name that version and commit. A tag
becomes visible on the seed only once it is canonical (see [Tags](#tags));
until then `--expect` refuses it, even when the clone has the tag itself, so a
deployment cannot pass against a tag nobody else can read.

## Changing the install script

`release/install.sh` is POSIX `sh`, as are the build and registration
scripts beside it. A change to any of them passes `shellcheck`, and
`release/test-install` and `release/test-register` on this machine, and the
install script's tests in each supported distribution:

```sh
shellcheck release/install.sh release/test-install release/build \
  release/register release/test-register
release/test-install
release/test-register
for image in docker.io/library/debian:12 docker.io/library/ubuntu:22.04 \
  docker.io/library/ubuntu:24.04 registry.fedoraproject.org/fedora:44 \
  docker.io/library/alpine:3.22; do
  release/test-install --image "$image" || { echo "STOP: release/test-install failed in $image" >&2; break; }
done
```

Do not continue after a `STOP:` line.

The image runs need Podman and network access. Where Podman runs on another
machine that shares this checkout's path, as on the WeForge build host, set
`PODMAN='ssh babbie-host podman'` and point `TMPDIR` at a directory under the
checkout, such as `target/test-install`.

weforge.build serves the latest final release's script, so a change reaches users
with the next final release.

## Backfill

The repository made three releases before it had one version, under package
tags, and none has a release record. Three records are to be created for
them, once, on the build host, so that weforge.build counts three before the
first release under this procedure. The backfill is pending: no record below
exists yet.

| Release | Commit | Record |
| --- | --- | --- |
| Seed release of 2026-10-12 | `164f260b` | `rad-artifact create 164f260b39c2dddf73fb1634a538b95a7b4c664d --repo rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr --no-input --json`, against the commit, no tag, no artifacts |
| Command release of 2026-10-13 | `5a457e1e` | The four archives of 0.1.0, still in `release/artifacts/weforge-0.1.0/` on the build host, checked byte for byte against the copies weforge.build serves, then registered against the commit with their weforge.build URLs |
| Seed release of 2026-10-14 | `64849807` | `rad-artifact create 64849807f8913c91a32d1e3c1fdd6cf0a5121594 --repo rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr --no-input --json`, against the commit, no tag, no artifacts |

Each record is made against its release's commit, not a package tag. A
release then had a tag per package: two on each seed release's commit
(`registry-0.1.0` and `observatory-0.1.0`, then `registry-0.1.1` and
`observatory-0.1.1`) and three on the command release's (`weforge-0.1.0`,
`weforge-conventions-0.1.0` and `weforge-registry-api-0.1.0`). A release
record describes the repository's release, which has one record per commit
and no version, so no package's tag is chosen over the others'. Such a record
carries its creator's trust only, not a canonical tag's; its creator is a
delegate, and `rad-artifact show` shows a delegate's records by default. The
observatory counts it like any other record. `--repo` names the repository,
so each command runs from any directory, and `--json` prints the new record's
id and commit.

The 0.1.0 archives are registered as `release/register` registers a release,
against the commit and from the old directory, which the script does not
read. First check that weforge.build serves each archive's bytes:

```sh
cd release/artifacts/weforge-0.1.0
url=https://weforge.build/releases/weforge/0.1.0
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
  x86_64-apple-darwin aarch64-apple-darwin; do
  name=weforge-0.1.0-$target.tar.gz
  curl -fsSL "$url/$name" | cmp - "$name" || { echo "STOP: $url/$name differs from $name" >&2; break; }
done
```

Do not continue after a `STOP:` line. Then register each archive and its
location, taking the CID from `rad-artifact cid`. The block stands alone, so
it runs in a fresh shell:

```sh
cd release/artifacts/weforge-0.1.0
url=https://weforge.build/releases/weforge/0.1.0
rid=rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
commit=5a457e1e6b045322aeafa5d614a85d6dc770e916
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
  x86_64-apple-darwin aarch64-apple-darwin; do
  name=weforge-0.1.0-$target.tar.gz
  cid=$(rad-artifact cid "$name") &&
    rad-artifact register "$name" --repo "$rid" --revision "$commit" \
      --name "$name" --json --no-input &&
    rad-artifact location add --repo "$rid" --cid "$cid" \
      --revision "$commit" "$url/$name" ||
    { echo "STOP: registering $name failed" >&2; break; }
done
rad-artifact show "$commit" --repo "$rid" --pretty
```

Seed release of 2026-10-12. Record: `<object id>`, created `<date>`

Command release of 2026-10-13. Record: `<object id>`, created `<date>`

Seed release of 2026-10-14. Record: `<object id>`, created `<date>`

## Field tests

Field tests are occasional runs by hand, on a machine or account set aside
for them and never on the owner's working node, to see what using
`weforge` is like. They are not a release gate.
