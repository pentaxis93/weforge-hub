# Releases the Radicle way

Date: 2026-10-26.

Slug: radicle-releases
Issue: 6f98ec79df6b0d1090f72baffd9f03f86988d380, the change's home issue,
which asks for the crates.io machinery's retirement. Its part in
weforge-infra (`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`) is issue
b2e159ce60d72fb6da0cf810d5aaf3d4f0b833ef.

## Intent

WeForge's site counts releases by reading Radicle release records, the
collaborative objects of type `dev.radicle.artifact`, from the seed's
storage. The repository has made three releases and holds no such record,
so the site shows zero. The release procedure should produce the record
Radicle reads, and the count on weforge.build should be the number of
releases made.

Finding out why no record existed showed a second problem. The repository
versions five packages separately and tags each one, so one release put two
or three tags on one commit. Radicle, and the literature behind it, release
a repository: one version, one signed tag, one record, and the programs are
what the release builds. This design adopts that model in full. The release
record is a consequence of it, not a patch on the old procedure.

## What was learned

The procedure here is learned from Radicle's two release procedures and
checked against the literature, not invented. The sources, with the depth
read:

- **Heartwood** (the Radicle stack: `rad`, `radicle-node`,
  `git-remote-rad`), `RELEASE.md`, `VERSIONING.md`, `build/tag`,
  `build/version`, `build/build`, `build.rs`, read in full on the GitHub
  mirror of `rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5`. One version for the whole
  repository, from an annotated tag `releases/X.Y.Z` signed with the
  Radicle key. The binaries report the tag's version through
  `git describe`. A release candidate `X.Y.Z-rc.N` is tagged and packaged
  first. Every binary is built from the tag in a container, reproducibly,
  checksummed, signed with `ssh-keygen -Y sign` by the Radicle key, and
  uploaded under `releases/<version>/` with a `latest` pointer written for a
  final release. Its Rust crates keep separate crates.io versions. It does
  not yet register release records.
- **radicle-artifact** (the tool that makes the records), `RELEASE.md`,
  `release.toml`, `Cargo.toml`, `Makefile`, `CHANGELOG.md`, read in full on
  the GitHub mirror of `rad:z4VYyJ9KuwMNkXGQnmKuGPGKw3inv`. All crates share
  one version through `[workspace.package]`; "independent per-crate releases
  are not supported". One signed tag `releases/X.Y.Z`. Both binaries are
  built every release, named `<binary>_<version>_<target>`, uploaded under
  `releases/radicle-artifact/<version>/`, `latest` last. After the upload,
  so that the announced URLs resolve, each binary is registered with
  `rad-artifact register <file> --revision releases/X.Y.Z --name <name>
  --json`, whose first call creates the release record, and each file's URL
  is added with `rad-artifact location add --cid <cid> --revision
  releases/X.Y.Z <url>`. Both are idempotent per author. A record is a
  commit plus an optional annotated tag, identified by an object id; a
  record linked to a canonical tag inherits the tag's multi-delegate trust;
  the tag must be pushed and canonical before registering against it.
- **Zero Trust Networks**, 9781492096597,
  `zerotrustnetworks2ndedition.epub`, sha256 `705bf405`,
  `OEBPS/ch07.html#decoupling_release_and_artifact_version`, "Decoupling
  Release and Artifact Versions", read in full. Build artifacts are
  immutable, write once; the public version is "a separate choice for the
  project"; the distribution system maps release versions to artifact
  identities. The release record has this shape: files by content hash,
  the version carried by the tag.
- **Building Microservices**, 9781492034025,
  `buildingmicroservices2ndedition.epub`, sha256 `b5de62e5`,
  `OEBPS/ch07.html#idm45699528416944`, "Pattern: Monorepo", read in full.
  One repository lets a change land atomically across the programs it
  builds; atomic commit is not atomic deploy. A release of the repository
  does not oblige the seed to deploy in lockstep with users installing the
  command.
- **Software Supply Chain Security**, 9781098133702, ch09 "Build
  Management, DevSecOps, and Release Management", read in full. Assessment
  level only; not adequate for this question. The library has no release
  engineering text: searched release, versioning, monorepo, semantic
  versioning, tagging across cards and tables of contents.

## Goals

- One version for the repository, in the workspace manifest and inherited
  by every crate, with one changelog.
- One release is one signed annotated tag `releases/X.Y.Z` on one `main`
  commit, and every program reports that version and commit.
- Every release builds, signs and publishes everything the repository
  ships to users, the `weforge` command archives, whether or not the
  command changed.
- After publication, each published archive is registered in the release
  record against the tag, with its weforge.build URL as a location. That
  record is what the site counts.
- The three releases already made get their records, so the count is
  three before the next release and rises by one per release after.
- The checks hold the repository to the new rules as firmly as they held
  the old ones.

## Non-goals

- Seeding artifact bytes over Radicle's artifact network, attestation by
  other delegates, and redaction. The record carries weforge.build URLs;
  the artifact daemon the client starts is unaffected.
- Registering the seed's own binaries. Ops builds registry and observatory
  with Nix from the tag and never publishes them as files, so a release
  record names the tag and the command's files.
- Changing what the site shows or how the observatory counts. The contract
  already counts release records once per repository.
- Changing how ops deploy from weforge-infra, beyond the tag name their
  procedure records and the `--expect` argument they pass.

## Anti-goals

- A record per package tag, giving seven for the past and several per
  release ahead. That keeps the per-package model the count exposed as
  wrong.
- Moving, deleting or re-pointing any existing tag. They are canonical and
  pinned by ops.
- A version line, discovery document or tag name whose form departs from
  what the ecosystem's tools and WeForge's own contracts already read.

## Constraints

- The seed is built in weforge-infra with Nix from a source archive of
  the tag, with no Git history, and the commit is passed in as
  `WEFORGE_COMMIT`. The version must therefore come from the manifest, not
  from `git describe`.
- Tags become canonical through the identity's `xyz.radicle.crefs` rule for
  `refs/tags/*`, which this repository already has. `refs/tags/releases/…`
  falls under it: Radicle 0.25.1's matcher treats a trailing `*` as a prefix
  across path components. A record must be registered against a tag after the tag
  is pushed and canonical.
- Release records are signed by the key that makes them. Registration runs
  where a delegate key is, the build host (babbie), as signing does today.
- The version line contract in `contracts/conventions.md` names the release
  grammar. Changing the grammar is a contract change and follows
  CONTRIBUTING's rules for one.
- weforge-infra pins the seed by commit and version string, reading
  nothing from the crate manifests, and runs
  `cargo xtask check-seed --expect <tag>` with the tag name. Its procedure
  and the `--expect` argument read the new tag name; that change is
  requested of weforge-infra. The derivation keeps working.
- Retiring the crates.io machinery is already requested by weforge issue
  `6f98ec79df6b0d1090f72baffd9f03f86988d380`.

## Approaches

Three were considered.

1. **Register a record per package tag, keeping per-package versions.**
   Smallest change: a registration step after each release, one record per
   tag. Dropped: it entrenches the per-package model, puts several records
   on one commit, and the count stays a count of tags, not releases.
2. **Version from the tag, heartwood's way.** The tag is the only place the
   version lives; binaries get it from `git describe`. No version patch per
   release. Dropped for this repository: the seed's Nix build has no Git
   history, so the version would be passed in by hand there; and the
   checks that hold manifests to changelogs lose their subject and are
   rewritten around tags. Heartwood needs this only because it publishes
   its crates separately on crates.io, which WeForge does not.
3. **Version in the workspace manifest, radicle-artifact's way.** One
   version in the root manifest, inherited by every crate; a release patch
   sets it and dates the changelog; the merged commit gets the signed tag;
   binaries report the manifest version and the commit as they do now;
   after publication, files are registered against the tag. **Chosen.** It
   is the same model as heartwood's, it matches how this repository already
   releases, it leaves the seed's build alone, and it is the procedure of
   the project that makes the records.

## The design

### Versions

- The root `Cargo.toml` carries `[workspace.package] version`, and every
  member, released or not, inherits it with `version.workspace = true`.
  One version, one `CHANGELOG.md` at the repository root. The five crate
  changelogs are retired. Their released entries move to the root
  changelog, below the `0.2.0` heading, under headings of the form
  `## registry 0.1.1`, one per package version, each with its release
  date, in release order, introduced by one line saying that before 0.2.0
  the packages were versioned separately. Two packages released on one
  commit keep two headings; nothing is merged or renumbered.
- **Grammar:** `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`, with N a positive
  integer without leading zeros. `-dev` is unreleased work toward `X.Y.Z`
  and is never tagged. `-rc.N` is release candidate N of `X.Y.Z`, tagged,
  built, published and registered, replacing today's `-dev.N`. Ordering:
  `0.2.0-dev < 0.2.0-rc.1 < 0.2.0-rc.2 < 0.2.0`.
- **A release candidate is a release.** It gets a tag, archives, a record,
  and the site counts it, and ops may deploy it to the production seed:
  heartwood cuts a candidate first and upgrades its own seed node with it
  to test on a small scale before the final release, and radicle-artifact
  records candidates. Today's rule that development releases never run in
  production goes with the `-dev.N` form; `check-seed --expect` accepts a
  candidate tag. What a candidate does not do is move `latest`, so no user
  installs it unasked. My call, from the two procedures. A cycle with two
  candidates therefore adds three to the site's count. That is what the
  count means: records, the same number `rad-artifact stats` reports for
  the repository. A record carries no version, so hiding candidates would
  mean the observatory parsing tag names, a rule of our own that the tool
  does not share. If the site should one day show final releases only,
  that is a change to the observatory's contract, not to this procedure.
- **Raising:** the first change after a tag sets `-dev` on the next patch
  version, or the next minor version when the change breaks any contract
  under `contracts/`. Before 1.0 a contract break raises the minor version
  and any other change the patch version, as today, now for the repository
  as a whole. After `0.2.0-rc.1`, the next change returns to `0.2.0-dev`.
- **The first version under this design is `0.2.0-dev`.** My call: it is
  above every package version tagged so far (the highest is 0.1.1, and
  `main` now carries `weforge 0.1.1-dev`), and the meaning of the number
  changes with this design, which the minor raise marks.
- The `[workspace.dependencies]` entries for the two libraries become path
  dependencies without a version requirement, since nothing resolves them
  from a registry.
- **crates.io machinery retires in this work**, as the open issue asks:
  `publish = false` on every member through the workspace, `check-publish`
  and its xtask module removed, the crate READMEs' publication passages
  rewritten. My call to include it: per-crate versions existed for crates.io
  and `publish = true` with lockstep versions would force the libraries'
  requirements to be rewritten every release for no consumer.
- The version line keeps its form: `weforge 0.2.0 (<commit>)`. The
  discovery document's `version` becomes the repository version. The
  conventions contract's reference to the grammar is updated to the new
  grammar, as a contract change.

### Tags

- A release tag is `releases/<version>`, annotated, with the message
  `Release <version>`, signed with the Radicle key of whoever tags, on the
  `main` commit that carries that version. My call on signing: heartwood
  signs its tags and checks that the Git signing key is the Radicle key;
  today's tags are annotated and unsigned. `cargo xtask tag` keeps its
  behaviour of fetching the remote's tags, refusing a commit off the main
  line or not checked out, refusing uncommitted changes or disagreeing
  tags, creating the one missing tag, and printing the push. It now makes
  one tag, checks that the tag's commit carries the version it names, and
  before tagging checks the signing configuration as heartwood's tag
  script does: `gpg.format` is `ssh`, `user.signingKey` is
  `key::` followed by the key `rad self --ssh-key` prints, and that key is
  in the install script's allowed-signers block. Git alone would sign with
  any configured key, and a tag signed with the wrong one is found only by
  the checks after it exists.
- Existing tags stay untouched.

### Checks

`cargo xtask check-versions` and the manifest tests keep their shape with
one subject:

- the manifest version follows the grammar, every member inherits it, and
  the root changelog's top heading is the version's base, "Not yet
  released." under it while the version is `-dev` or `-rc.N`, a date once
  it is bare;
- an unreleased `-dev` version's base is above every final release tag
  and at least the base of the highest candidate tag, so `0.2.0-dev` is
  the working state after `releases/0.2.0-rc.1`, as `-dev` after `-dev.N`
  is today;
- an untagged `-rc.N` is above every tag and numbered one above the last
  candidate of its base;
- a tagged version's tag is annotated, on a commit carrying that version,
  the same in commit and kind locally and on `rad`, and that commit is the
  last change to the repository while it keeps that version: any later
  commit on `main` must have raised the version to `-dev`;
- a tagged version's tag carries an SSH signature that verifies against a
  key between the `# BEGIN allowed signers` and `# END allowed signers`
  lines of `release/install.sh`, the repository's existing statement of
  who signs its releases. Git signs tags in the `git` namespace, and the
  block names every key under the one principal `weforge`, so the check
  extracts the block to a file and runs `git verify-tag` with
  `gpg.ssh.allowedSignersFile` pointing at it, which is `ssh-keygen -Y
  verify -n git -I weforge` over the tag's payload. A signature by any
  other key, a GPG signature, or none fails the check. My call: presence
  alone would accept any key, and the install script's block is already
  maintained when the delegates change;
- a released or candidate version is tagged once it is on `main`.

These rules read `releases/*` tags only. The seven package tags made
before this design (`weforge-0.1.0`, `registry-0.1.1` and the others) are
outside them: the checks neither read nor verify them, and nothing moves
them.

The input tracking that decided which paths a package was built from
(`xtask/src/inputs.rs` and the feature-table rules in the guide) has no
subject once the repository is the unit, and is removed with the rules.

### Build and publish

- `release/build` builds the four targets from the tag as it does, with the
  tag name `releases/<version>` and the output directory
  `release/artifacts/<version>/`. The archive names stay
  `weforge-<version>-<target>.tar.gz` with their `.sha256` and `.sig`, and
  `install.sh` with its `.sha256` and `.sig`. The rehearsal form stays.
- Qualification and the hand-off to ops in weforge-infra stay as the guide
  has them: ops publishes the directory under
  `/releases/weforge/<version>/` and, for a final release, writes
  `/releases/weforge/latest`. A release candidate is published under its
  version and does not move `latest`.
- Every release builds and publishes the command archives, as both Radicle
  projects build every binary every release. A release whose changes were
  seed-only still ships them; the changelog says what changed.

### Register

- A new POSIX `sh` script, `release/register`, run on the build host with
  the tag checked out after ops confirms publication. For each of the four
  archives `weforge-<version>-<target>.tar.gz` in
  `release/artifacts/<version>/`, it takes the CID from `rad-artifact cid
  <file>`, runs `rad-artifact register <file> --revision releases/<version>
  --name <file name> --json --no-input`, and runs `rad-artifact location add --cid
  <cid> --revision releases/<version>
  https://weforge.build/releases/weforge/<version>/<file name>`. The first
  registration creates the record linked to the canonical tag. It then runs
  `rad-artifact show releases/<version> --pretty` and prints it. Re-running
  is safe; both commands are idempotent per author.
- Before registering anything, the script fetches each archive's URL and
  compares the bytes with the local file, and stops at the first
  difference or failure. A location is announced only once it serves the
  registered bytes, and ops's confirmation is checked rather than trusted.
- **Only the archives are registered**, not the `.sha256` and `.sig` files
  and not `install.sh`. This is what radicle-artifact registers: its
  binaries, while it uploads its install script unregistered. The CID is
  itself the content hash, and the checksums and signatures exist for the
  install script's own check. My call, from that procedure.
- The script passes `--repo` with this repository's RID so it works from
  any directory, and respects `WEFORGE_RAD_ARTIFACT_BIN` like the native
  suites do.
- `rad sync` afterwards, or the default announce, carries the record to
  the seed. The release is done when `rad-artifact show` on another node,
  or the seed's next stats run, shows it.

### Backfill

Three records for the three releases made, created on the build host once:

| Release | Commit | Record |
| --- | --- | --- |
| Seed release of 2026-10-12 | `164f260b` | `rad-artifact create 164f260b`, against the commit, no tag, no artifacts |
| Command release of 2026-10-13 | `5a457e1e` | The four archives of 0.1.0, still in `release/artifacts/weforge-0.1.0/` on the build host, checked byte for byte against the copies weforge.build serves, then registered against the commit with their weforge.build URLs |
| Seed release of 2026-10-14 | `64849807` | `rad-artifact create 64849807`, against the commit, no tag, no artifacts |

Each release is recorded against its commit rather than one of its package
tags, two on each seed release's commit and three on the command release's
(`weforge-0.1.0`, `weforge-conventions-0.1.0`, `weforge-registry-api-0.1.0`),
so that no package's tag is chosen over the others' and a commit gets one
record. My call. Such a record carries its creator's
trust only, not a canonical tag's multi-delegate trust; its creator is a
delegate, which is what `rad-artifact` shows by default and what the
record of a release by this repository needs. The observatory counts every
object of the type once per repository, with no regard to tags or
artifacts, as its contract states and its fixtures exercise, so a tagless
record without artifacts counts.

### Documents

- `docs/release.md` is rewritten around the repository release: versions,
  tags, candidate releases, the release procedure (patch, merge, tag,
  build, qualify, hand off, publish, register, verify), the seed's
  deployment by ops from the same tag, and the backfill as a record of what
  was done. Its "three kinds of version" table keeps the wire contract and
  data format rows.
- CONTRIBUTING's everyday checks drop `check-publish`; its description of
  `check-versions` and of a versioned package is rewritten.
- The crate READMEs' launch passages about crates.io are rewritten per the
  retirement.
- AGENTS.md's check list drops `check-publish`.
- A change is requested of weforge-infra: record `releases/<version>` as
  the pinned tag and pass it to `--expect`.

## What's left to the builder

- The exact rewrite of `check_versions.rs`, `tag.rs`, `tags.rs`,
  `versions.rs` and their tests, and whether `stamp.rs` changes.
- How the root changelog is assembled from the five crate changelogs.
- The order of patches. A sensible order: version model and checks; tag
  command and build script; register script and guide; backfill, which is
  an operation on the build host, not a patch. The change requested of
  weforge-infra, recording `releases/<version>` and passing it to
  `--expect`, lands before `releases/0.2.0-rc.1` is tagged, so ops is not
  blocked when qualifying the first candidate.
- Whether `cargo xtask tag` performs the signing check itself or documents
  the Git configuration and lets Git refuse.
- How `check-seed --expect` reads the new tag name.
