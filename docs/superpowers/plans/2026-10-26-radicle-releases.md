# Releases the Radicle Way Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One version for the repository, one signed `releases/<version>` tag per release, every release's archives registered in a Radicle release record, and the three past releases backfilled, so weforge.build counts releases.

**Architecture:** The root `Cargo.toml` carries the version and every member inherits it; `xtask` reads that one version against `releases/*` tags instead of five package versions against `<package>-<version>` tags, and the per-package input tracking goes away because a tagged commit must be the last commit at that version. The tag command signs with the Radicle key and the checks verify the signature against the install script's allowed-signers block. A POSIX script registers the published archives with `rad-artifact` after checking the published bytes.

**Tech Stack:** Rust 1.98 (`xtask`, `cargo metadata`, `toml`, `serde_json`), Git 2.55 with SSH signing (`gpg.format = ssh`, `gpg.ssh.allowedSignersFile`), OpenSSH `ssh-keygen -Y`, POSIX `sh` + shellcheck, `rad` 1.10.3, `rad-artifact` 0.20.0.

**Spec:** `docs/superpowers/specs/2026-10-26-radicle-releases-design.md`

## Global Constraints

- Checks from the repository root, with `export CARGO_BUILD_JOBS=2`: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo xtask check-versions`, `cargo xtask check-macos`. (`check-publish` is removed by Task 2.) Build with a target directory outside the worktree, e.g. `CARGO_TARGET_DIR=/tmp/weforge-target`, which is under a 2 GB quota.
- Workspace lints: `clippy::pedantic` warn, `clippy::unwrap_used` deny (tests use `#[allow(clippy::unwrap_used)]`), `unsafe_code` deny. Edition 2024.
- Version grammar: `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`, N a positive integer without leading zeros. Order `0.2.0-dev < 0.2.0-rc.1 < 0.2.0-rc.2 < 0.2.0`. The first version under this design is `0.2.0-dev`.
- A release tag is `releases/<version>`, annotated, message `Release <version>`, SSH-signed by a key between the `# BEGIN allowed signers` and `# END allowed signers` lines of `release/install.sh`, whose principal is `weforge`.
- The checks read `releases/*` tags only. The seven package tags (`weforge-0.1.0`, `registry-0.1.1`, …) are never read, verified or moved.
- Repository RID `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`; release files under `https://weforge.build/releases/weforge/<version>/`; weforge-infra is `rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`.
- Shell under `release/` is POSIX `sh` and passes `shellcheck`. Commit subjects are `<area>: <imperative summary>`.
- `xtask`'s tests never read this repository's `.git`: they build temporary repositories with `crate::testing::Repo`.

## Review Focus

1. A legacy package tag (`weforge-0.1.0`) or a `releases/` ref that is not a version (`releases/latest`, `releases/0.2.0-dev`) beside the release tags: ignored, never an error, never counted. Test in Task 2 (`tags.rs`).
2. `release/install.sh` without both marker lines, or with an empty block: `check-versions` reports an error naming the block instead of passing every tag or panicking. Test in Task 3.
3. A working tree at a tagged commit with untracked files only passes; a modified tracked file fails naming the raise. Test in Task 2 (`check_versions.rs`).
4. `release/register` when one archive's URL answers 404 or serves other bytes: nothing is registered, exit 1 names the file. Test in Task 6.
5. `WEFORGE_VERSION=0.2.0-rc.1` installs a candidate; `0.2.0-dev.1` and `0.2.0-dev` are refused. Test in Task 5 (`release/test-install`).

---

### Task 1: The grammar reads `-rc.N` and not `-dev.N`

**Files:**
- Modify: `xtask/src/versions.rs` (`Form`, `parse`, `Display`, `raise_advice`, `rank`, tests)
- Modify: `xtask/src/tags.rs:154-200` (`order_defect` messages and tests)
- Modify: `xtask/src/check_seed.rs:309-318` (the `--expect` form check and its message)
- Modify: `crates/test-fixture/src/conformance.rs:157-280` (`release_version` and its tests)
- Modify: `contracts/conventions.md:93-95`, `docs/registry.md:349`

**Interfaces:**
- Produces: `versions::Form::{Unreleased, Candidate(u64), Release}`; `Version::parse("0.2.0-rc.1") == Some(Version { …, form: Form::Candidate(1) })`; `Display` writes `-rc.N`; `Version::raise_advice(self) -> String` for a candidate says `set the version to 0.2.0-dev`.

- [ ] **Step 1: Rewrite the grammar tests in `xtask/src/versions.rs`**

In `the_grammar_reads_three_forms_and_nothing_else`, accept `("0.2.0-rc.1", Form::Candidate(1))` and `("10.20.30-rc.12", Form::Candidate(12))`; move `"0.1.0-rc.1"` out of the refused list and add `"0.1.0-dev.1"`, `"0.1.0-rc."`, `"0.1.0-rc.0"`, `"0.1.0-rc.01"`, `"0.1.0-rc.1.2"` to it. In `versions_sort_in_the_order_they_are_cut`, replace `-dev.N` with `-rc.N`. In `a_changed_release_is_raised_to_the_next_development_line`, `version("0.2.0-rc.1").raise_advice() == "set the version to 0.2.0-dev"` and `version("0.1.0").raise_advice() == "set the version to 0.1.1-dev, or 0.2.0-dev if the change breaks a contract"`.

- [ ] **Step 2: Run the tests to see them fail**

Run: `cargo test -p xtask versions::`
Expected: FAIL (`Form::Candidate` does not exist).

- [ ] **Step 3: Implement the grammar**

Rename `Form::Development` to `Form::Candidate`, parse the suffix `rc.N`, write `-rc.N`, and reword `raise_advice` to the strings in Step 1 (the subject is the repository, so "set the version", not "set its version"). Update the module and type doc comments.

- [ ] **Step 4: Update `tags.rs` and `check_seed.rs` to compile and read the new form**

In `tags.rs` `order_defect`, the candidate message becomes `… is not the next release candidate of {base}: that is {next}`; update its tests' version strings from `-dev.N` to `-rc.N`. In `check_seed.rs` `parse`, keep refusing anything but `Form::Release` for now (Task 2 widens it).

- [ ] **Step 5: Update the conformance grammar and the contract**

In `crates/test-fixture/src/conformance.rs`, `release_version` accepts suffix `rc.N` and refuses `dev.N`; update its doc comments and the test lists (`"0.2.0-rc.1"`, `"10.20.30-rc.12"` accepted; `"0.1.0-dev.1"`, `"0.1.0-rc.0"`, `"0.1.0-rc.01"`, `"0.1.0-rc."`, `"0.1.0-rc.1.2"` refused). In `contracts/conventions.md` the version line's grammar reads `` (`X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`) ``. In `docs/registry.md:349` the example user agent becomes `weforge/0.2.0-rc.1`.

- [ ] **Step 6: Run the checks**

Run: `cargo test -p xtask -p test-fixture && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: PASS.

- [ ] **Step 7: Commit**

```bash
git add xtask/src/versions.rs xtask/src/tags.rs xtask/src/check_seed.rs crates/test-fixture/src/conformance.rs contracts/conventions.md docs/registry.md
git commit -m "versions: name a release candidate X.Y.Z-rc.N, not X.Y.Z-dev.N"
```

---

### Task 2: One version, one tag, no crates.io

This is the version-model patch. It must leave every check green at its end; its steps are ordered so the crate compiles after each group.

**Files:**
- Modify: `Cargo.toml` (root), every `crates/*/Cargo.toml`, `xtask/Cargo.toml`, `Cargo.lock`
- Create: `CHANGELOG.md`
- Delete: `crates/{conventions,observatory,registry,registry-api,weforge}/CHANGELOG.md`, `xtask/src/inputs.rs`, `xtask/src/publish.rs`
- Modify: `xtask/src/main.rs`, `xtask/src/versions.rs`, `xtask/src/tags.rs`, `xtask/src/check_versions.rs`, `xtask/src/tag.rs`, `xtask/src/check_seed.rs`, `xtask/src/testing.rs`, `xtask/src/stamp.rs` (only its `metadata()` import if it uses one; it has its own, leave it)
- Modify: `AGENTS.md:16`, `CONTRIBUTING.md` (prerequisites line 19-20, everyday checks line 51, the `check-publish` paragraph lines 89-107), `README.md:93`, `crates/conventions/README.md:7-10`, `crates/registry-api/README.md:13-15`

**Interfaces:**
- Produces, `xtask/src/main.rs`: `pub(crate) fn metadata(root: &Path, offline: bool) -> Result<Value, String>` (moved verbatim from `publish.rs`).
- Produces, `xtask/src/versions.rs`: `pub(crate) const GRAMMAR: &str = "X.Y.Z, X.Y.Z-dev or X.Y.Z-rc.N"`; `pub(crate) fn workspace_version(manifest: &str) -> Option<String>` reading `[workspace.package].version` of the root manifest; `pub(crate) const CHANGELOG: &str = "CHANGELOG.md"`.
- Produces, `xtask/src/tags.rs`: `pub(crate) const PREFIX: &str = "releases/"`; `pub(crate) struct Tag { name: String, version: Version, annotated: bool, object: String, commit: String }` (`object` is the tag object's id, or the commit's for a lightweight tag); `pub(crate) fn tag_name(version: Version) -> String`; `pub(crate) fn release_tags(git: &Git, remote: Option<&str>) -> Result<Vec<Tag>, String>`; `pub(crate) fn order_defect(version: Version, tags: &[Tag]) -> Option<String>`; `fetch` and `remote_of` unchanged.
- Produces, `xtask/src/check_versions.rs`: `pub(crate) enum Side<'a> { WorkingTree, Commit(&'a str) }` with `pub(crate) fn read(self, git: &Git, path: &str) -> Result<Option<Vec<u8>>, String>` (moved from `inputs.rs`); `pub(crate) fn workspace() -> Result<PathBuf, String>` (the repository root); `pub(crate) fn defects(git: &Git, main: &str) -> Result<Vec<String>, String>`; `pub(crate) fn released_defects(git: &Git, tag: &Tag, now: Side<'_>) -> Result<Option<String>, String>`; `pub(crate) fn release_tag(git: &Git, remote: Option<&str>, version: Version) -> Result<Tag, String>`; `pub(crate) fn version_at(git: &Git, commit: &str) -> Result<Option<Version>, String>`.
- Produces, `xtask/src/tag.rs`: `fn run_tag(git: &Git, commit: Option<&str>, main: &str) -> Result<Outcome, Vec<String>>` with `struct Outcome { created: Option<String>, unpublished: Option<String> }`.
- Produces, `xtask/src/testing.rs`: `Repo::workspace(&self) -> String` writes a root manifest with `[workspace.package] version = "0.1.0-dev"` and members `app`, `lib` inheriting it; `Repo::set_version(&self, version: &str)` edits the root manifest; `Repo::tag`, `lightweight_tag`, `push_tag`, `push_main`, `commit`, `write`, `replace` unchanged.

- [ ] **Step 1: Set the workspace version and retire the per-package versions**

In the root `Cargo.toml`: add `version = "0.2.0-dev"` to `[workspace.package]` (keep `publish = false` there); in `[workspace.dependencies]`, `conventions = { package = "weforge-conventions", path = "crates/conventions" }` and `registry-api = { package = "weforge-registry-api", path = "crates/registry-api" }` (no `version`). In every member manifest (ten crates and `xtask`): `version.workspace = true`, `publish.workspace = true`; in `conventions`, `registry-api` and `weforge` also remove `readme`, `keywords`, `categories` and `include` (keep `description`). Run `cargo update --workspace --offline` so `Cargo.lock` carries `0.2.0-dev` for every member.

- [ ] **Step 2: Assemble the root `CHANGELOG.md` and delete the five crate changelogs**

Write `CHANGELOG.md`:

```markdown
# Changelog

Changes to this repository's programs, newest first: the `weforge` command
and the seed's `registry` and `observatory`. One version covers the
repository. Before 1.0, a change that breaks a contract under `contracts/`
raises the minor version and any other change the patch version.

## 0.2.0

Not yet released.

- One version for the repository, in the root manifest and inherited by
  every crate. A release is one signed tag `releases/<version>`; a release
  candidate is `X.Y.Z-rc.N`, tagged, built and published under its version
  without moving `latest`.
- Every release registers its `weforge` archives in a Radicle release
  record against the tag, with their weforge.build URLs, which is what
  weforge.build counts.
- The crates.io publishing machinery is retired: no package is publishable
  and `cargo xtask check-publish` is gone.
- `weforge`: the command is unchanged. Its tests find the system's Git,
  OpenSSH and shell tools on `PATH`, not in `/usr/bin` and `/bin`, so they
  pass on hosts such as NixOS that keep nothing there.

Before 0.2.0 the packages were versioned and released separately; their
entries follow, one heading per package release, newest first.

## registry 0.1.1
…
## observatory 0.1.1
…
## weforge 0.1.0
…
## weforge-conventions 0.1.0
…
## weforge-registry-api 0.1.0
…
## registry 0.1.0
…
## observatory 0.1.0
…
```

Each `…` is that package's entry copied verbatim from its `CHANGELOG.md` (the date line and bullets), nothing merged or renumbered. Then `git rm` the five crate changelogs.

- [ ] **Step 3: Move `metadata()` and delete the publish check**

Move `pub(crate) fn metadata(root: &Path, offline: bool) -> Result<Value, String>` from `xtask/src/publish.rs` into `xtask/src/main.rs` beside `cargo()`; `git rm xtask/src/publish.rs`; drop `mod publish;`, the `check-publish` match arm and its usage line, and `RELEASE_PACKAGES` from `main.rs`. Every `crate::publish::metadata` becomes `crate::metadata` (`versions.rs`, `check_versions.rs`); `crate::publish::names()` goes with `inputs` in Step 6.

- [ ] **Step 4: Write the failing manifest tests in `xtask/src/versions.rs`**

Replace `VERSIONED`, `manifest_version`, `publication_defects`, `requirement_defects`, `package_defects` and their tests with:

```rust
#[test]
fn the_workspace_version_is_read_from_the_workspace_package_table_only() {
    let root = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"0.2.0-dev\"\n";
    assert_eq!(workspace_version(root).as_deref(), Some("0.2.0-dev"));
    assert_eq!(workspace_version("workspace.package.version = \"0.2.0-dev\"\n").as_deref(), Some("0.2.0-dev"));
    assert_eq!(workspace_version("[package]\nversion = \"0.2.0-dev\"\n"), None);
    assert_eq!(workspace_version("[workspace\n"), None);
}

#[test]
fn every_member_inherits_the_version_and_is_unpublished() {
    // `member_defects(version: &str, packages: &[Value]) -> Vec<String>`
    let packages = [
        json!({"name": "app", "version": "0.2.0-dev", "publish": [], "manifest_path": "/w/crates/app/Cargo.toml", "dependencies": []}),
        json!({"name": "lib", "version": "0.1.0", "publish": [], "manifest_path": "/w/crates/lib/Cargo.toml", "dependencies": []}),
        json!({"name": "pub", "version": "0.2.0-dev", "publish": null, "manifest_path": "/w/crates/pub/Cargo.toml", "dependencies": []}),
    ];
    assert_eq!(member_defects("0.2.0-dev", &packages), [
        "lib's version is 0.1.0, not the workspace's 0.2.0-dev; every member inherits it with `version.workspace = true`",
        "pub is publishable; every member carries `publish.workspace = true`, and the workspace sets `publish = false`",
    ]);
}

#[test]
fn a_dependency_on_a_member_carries_no_version_requirement() {
    // `requirement_defects(packages: &[Value]) -> Vec<String>`
    let packages = [
        json!({"name": "app", "dependencies": [{"name": "weforge-conventions", "req": "^0.1.0", "path": "/w/crates/conventions"}]}),
        json!({"name": "other", "dependencies": [{"name": "weforge-conventions", "req": "*", "path": "/w/crates/conventions"}, {"name": "serde", "req": "^1.0", "path": null}]}),
    ];
    assert_eq!(requirement_defects(&packages), [
        "app requires weforge-conventions ^0.1.0; a dependency on a workspace member is a path dependency without a version",
    ]);
}
```

Keep `a_changelog_agrees_with_its_manifest`, with the subject renamed: messages begin `CHANGELOG.md …` instead of `registry's CHANGELOG.md …` (`changelog_defects(version: Version, changelog: &str) -> Vec<String>`). Add `inheritance_defects(packages: &[Value]) -> Vec<String>`, which reads each package's `manifest_path` as TOML and reports `{name}'s Cargo.toml writes its own version; every member carries `version.workspace = true`` unless `package.version` is the table `{ workspace = true }` (tested in `the_workspace_follows_the_version_rules`, which has real manifests). Keep `the_workspace_follows_the_version_rules`, now: read the root manifest from `CARGO_MANIFEST_DIR/..`, parse `workspace_version` by the grammar, run `member_defects`, `inheritance_defects` and `requirement_defects` over `crate::metadata(root, true)` and `changelog_defects` over the root `CHANGELOG.md`, and assert no defects. Add `a_version_off_the_grammar_is_named` asserting the root defect string `` Cargo.toml's [workspace.package] version 0.1.0-dev.1 is not X.Y.Z, X.Y.Z-dev or X.Y.Z-rc.N (docs/release.md#versions) ``.

- [ ] **Step 5: Implement `versions.rs` to pass them**

`workspace_version` reads `[workspace][package][version]` with `toml`. The three defect functions are test-module helpers as before. Update the module doc.

- [ ] **Step 6: Rewrite `tags.rs` around `releases/*`**

Tests first, in `tags.rs`:

```rust
#[test]
fn release_tags_are_read_under_releases_and_nothing_else_is() {
    let repo = Repo::new();
    let first = repo.workspace();
    let second = repo.commit("second");
    repo.tag("releases/0.1.0", &first);
    repo.push_tag("releases/0.1.0");
    repo.git(&["tag", "--delete", "releases/0.1.0"]);
    repo.lightweight_tag("releases/0.2.0-rc.1", &second);
    // Outside the rules: a package tag, a non-version, an unreleased form.
    repo.tag("weforge-0.1.0", &first);
    repo.tag("registry-0.1.1", &second);
    repo.tag("releases/latest", &second);
    repo.tag("releases/0.3.0-dev", &second);
    let tags = release_tags(&repo.handle(), Some("rad")).unwrap();
    assert_eq!(
        tags.iter().map(|tag| (tag.name.as_str(), tag.annotated, tag.commit.as_str())).collect::<Vec<_>>(),
        [("releases/0.1.0", true, first.as_str()), ("releases/0.2.0-rc.1", false, second.as_str())]
    );
    assert_ne!(tags[0].object, tags[0].commit);
    assert_eq!(tags[1].object, tags[1].commit);
}
```

Port `a_local_and_a_remote_tag_of_one_name_on_different_commits_is_an_error` and `a_local_lightweight_tag_does_not_hide_behind_an_annotated_remote_one` to `releases/0.1.0`. Replace the `order_defect` tests' `defect(version, tags)` helper to build `Tag`s named by `tag_name`, and the expected strings: `0.2.0-dev is not above releases/0.3.0-rc.1, already released; set the version to 0.3.0-dev`, `0.2.0-rc.3 is not the next release candidate of 0.2.0: that is 0.2.0-rc.2`, `0.2.5 is not above releases/0.3.0, already released`. Add the spec's case explicitly: `defect("0.2.0-dev", &["0.2.0-rc.1"]) == None`.

Then implement: `release_tags` runs `for-each-ref` on `refs/tags/releases/*` and `refs/remotes/<remote>/tags/releases/*`, keeps names whose rest after `releases/` parses as a released form, records `object = %(objectname)`, and keeps the disagreement errors. Delete the `package` parameter everywhere. The `Repo::tag` helper, `--annotate`, works unchanged for names with a slash.

- [ ] **Step 7: Rewrite `check_versions.rs` around the root manifest and delete `inputs.rs`**

Tests first; port the existing tests to the new helpers, where `check(repo) -> Vec<String>` calls `defects(&repo.handle(), "rad/main")` and versions are set with `repo.set_version("0.1.0")`:

- `an_unreleased_version_above_its_tags_passes`, `a_pending_release_passes_until_it_reaches_main`, `a_release_main_has_moved_past_is_still_untagged` (message: `0.1.0 is on rad/main but not tagged; tag the release commit with cargo xtask tag, or, if it was tagged, fetch the tags with git fetch rad`), `a_clone_without_the_tags_fails_rather_than_passes`, `a_lightweight_tag_or_one_on_another_version_fails` (`releases/0.1.0 is a lightweight tag; …`; `releases/0.1.0 is on commit {short}, whose Cargo.toml says 0.1.0-dev, not 0.1.0`), `a_release_tag_resolves_only_when_check_versions_would_accept_it`, `an_unreleased_version_below_a_tag_fails`, `a_missing_main_line_is_an_error_naming_the_fetch`, the two fixture tests, `main_defaults_to_rad_main_and_is_given_once`.
- Replace `a_tagged_unchanged_release_passes_and_a_change_fails_naming_the_raise` with:

```rust
#[test]
fn a_tagged_commit_is_the_last_at_its_version() {
    let repo = Repo::new();
    repo.workspace();
    repo.set_version("0.1.0");
    let release = repo.commit("release 0.1.0");
    repo.push_main();
    repo.tag("releases/0.1.0", &release);
    assert_eq!(check(&repo), Vec::<String>::new());
    repo.write("notes.txt", "untracked\n");           // untracked: still the same tree
    assert_eq!(check(&repo), Vec::<String>::new());
    repo.write("README.md", "Later.\n");             // a tracked change at 0.1.0
    assert_eq!(check(&repo), [
        "the repository changed since releases/0.1.0 (README.md); set the version to 0.1.1-dev, or 0.2.0-dev if the change breaks a contract"
    ]);
    repo.commit("later without a raise");
    repo.push_main();
    assert_eq!(check(&repo).len(), 1);
    repo.set_version("0.1.1-dev");
    repo.commit("raise");
    assert_eq!(check(&repo), Vec::<String>::new());
}
```

(`README.md` must exist in `Repo::workspace`; add `self.write("README.md", "A workspace.\n")` there.) A candidate's change says `set the version to 0.2.0-dev`.

- Delete `each_versioned_package_builds_from_the_directories_metadata_names`, `the_siblings_are_the_other_packages_of_the_seed_s_release_build`, `a_sibling_selecting_a_feature_counts_for_a_program_but_not_a_published_library`, `a_member_outside_the_release_build_counts_for_no_program`, `a_local_path_patch_or_replacement_is_refused`, `every_path_a_build_script_declares_is_an_input`, `no_program_source_includes_a_file_outside_its_package`, and `versioned_workspace`, `workspace_metadata`, `normalize`.

Implement: `workspace()` returns the root only; `defects` reads `Cargo.toml` from `Side::WorkingTree`, parses `workspace_version` (defect `Cargo.toml's [workspace.package] has no version in the grammar X.Y.Z, X.Y.Z-dev or X.Y.Z-rc.N` when absent), finds a tag at that version → `released_defects(git, tag, Side::WorkingTree)`, else `order_defect` and the `reached` rule for `is_released()`. `released_defects` = `tag_defect` (annotated; `version_at(tag.commit) == tag.version`) then the change rule: `Side::WorkingTree` → `git diff --quiet <tag.commit>` (tracked files only, untracked ignored), `Side::Commit(c)` → `git diff --quiet <tag.commit> <c>`; on a difference, name the first path from `git diff --name-only …` in the message above. Move `Side` here with its `read`; `git rm xtask/src/inputs.rs` and the `mod inputs;` line. Message on pass: `version check passed for {version}`.

- [ ] **Step 8: Rewrite `tag.rs` for one tag**

Port the tests with `tag(repo, commit)` = `run_tag(&repo.handle(), commit, "rad/main")` and `released()` setting the root version to `0.1.0`:

- `main_s_head_is_tagged_by_default_with_an_annotated_tag_to_push`: `outcome.created == Some("releases/0.1.0")`, `outcome.unpublished == Some("releases/0.1.0")`, `tagged(&repo, "releases/0.1.0") == (release, "Release 0.1.0")`, `cat-file -t` is `tag`.
- `the_release_commit_is_tagged_when_it_is_checked_out`: refusal `the checkout is at {later}, not {release}; check out {release} first (git checkout --detach {release})`.
- Replace `a_commit_is_checked_against_its_own_dependency_graph` and `a_changed_package_keeping_a_tagged_version_is_refused` with `a_later_commit_keeping_a_tagged_version_is_refused`: after tagging `releases/0.1.0`, commit `README.md` without a raise, push main, check it out; refusal starts with `the repository changed since releases/0.1.0`.
- New `an_unreleased_version_is_refused`: at `0.1.0-dev`, `tag(&repo, None).unwrap_err() == ["rad/main carries 0.1.0-dev, which is not a released form; nothing to tag"]`.
- Delete `a_release_tagged_earlier_stays_where_it_is` and `a_failed_creation_leaves_no_tag_and_a_rerun_creates_them_all` (one tag now). Keep `a_rerun_creates_nothing_and_names_the_push_until_it_is_made`, `a_tag_only_the_remote_has_is_kept`, `a_commit_not_on_main_is_refused`, `a_dirty_tree_is_refused`, `unreadable_remote_tags_are_refused`, `a_local_and_a_remote_tag_that_disagree_are_refused`, `a_transition_check_versions_would_refuse_is_refused` (`0.1.5 is not above releases/0.2.0, already released`), `a_local_lightweight_tag_is_refused_even_when_the_remote_tag_is_annotated`, `arguments_are_a_commit_and_a_main_line_once_each`.

Implement: replace `create_all` with `fn create(git: &Git, version: Version, commit: &str) -> Result<(), String>` running `git tag --annotate --message "Release {version}" releases/{version} {commit}` (Task 4 adds `--sign`). Output: `created releases/0.1.0`; `git push rad releases/0.1.0`; `nothing to push: rad has releases/0.1.0`.

- [ ] **Step 9: `check-seed --expect` reads `releases/<version>`**

In `check_seed.rs`: `USAGE` ends `[--expect releases/X.Y.Z]`; `parse` strips `releases/`, parses the version and requires `is_released()` (a candidate is deployable), else `--expect names a release tag, releases/X.Y.Z or releases/X.Y.Z-rc.N; {USAGE}`; `expected(git, tag, source)` uses `release_tag(git, Some(SEED), version)`; `check()` no longer looks up a `registry` package. Port `an_expected_release_resolves_only_as_a_valid_release_tag` to `releases/0.1.0` and the root version, and `the_expected_release_must_be_the_one_answering` to `tag: "releases/{version}"`.

- [ ] **Step 10: Simplify `testing.rs`**

`ROOT_MANIFEST` becomes a workspace of `crates/app` and `crates/lib` with `[workspace.package] version = "0.1.0-dev"` and `edition = "2024"`, `[workspace.dependencies] lib = { path = "crates/lib" }`; member manifests carry `version.workspace = true`; `set_version(version)` replaces the root manifest's `version = "…"` line. Drop `LOCK`, `.cargo/config.toml` and `rust-toolchain.toml` (nothing reads them now), and the `other` package. Write `README.md`.

- [ ] **Step 11: Update the documents the removal touches**

`AGENTS.md`: drop the `cargo xtask check-publish` line. `CONTRIBUTING.md`: drop the `index.crates.io` prerequisite and the `check-publish` line from the everyday checks; replace the `check-publish` paragraph with one paragraph: where a changed program's behaviour is recorded (`CHANGELOG.md` at the root, under its top heading) and that no package is published to crates.io. `README.md:93`: drop "the publish check through `cargo xtask check-publish`,". `crates/conventions/README.md:7-10`: "The crate is internal to WeForge's programs, the `weforge` command and the programs that run the WeForge seed. It is versioned and released with the repository and is not published on crates.io." `crates/registry-api/README.md:13-15`: "Its Rust interface is not yet a public API. The crate is versioned and released with the repository and is not published on crates.io."

- [ ] **Step 12: Run every check**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test && cargo xtask check-versions && cargo xtask check-macos`
Expected: all PASS; `check-versions` prints `version check passed for 0.2.0-dev`. Also `cargo xtask check-publish` prints `unknown command check-publish; usage: …` and exits 2.

- [ ] **Step 13: Commit**

```bash
git add -A Cargo.toml Cargo.lock CHANGELOG.md crates xtask AGENTS.md CONTRIBUTING.md README.md
git commit -m "release: version the repository as one, tagged releases/<version>"
```

---

### Task 3: `check-versions` verifies the tag's signature against the install script's signers

**Files:**
- Modify: `xtask/src/git.rs` (a kept temporary file), `xtask/src/check_versions.rs`, `xtask/src/testing.rs`

**Interfaces:**
- Consumes: `Tag.object`, `Side::WorkingTree.read`.
- Produces, `check_versions.rs`: `pub(crate) const INSTALL_SCRIPT: &str = "release/install.sh"`; `pub(crate) fn allowed_signers(script: &str) -> Option<String>` returning the lines strictly between `# BEGIN allowed signers` and `# END allowed signers`, newline-terminated, `None` when either marker is missing; `fn signature_defect(git: &Git, tag: &Tag, allowed: &str) -> Result<Option<String>, String>`.
- Produces, `git.rs`: `pub(crate) struct ScratchFile { pub(crate) path: PathBuf }` created 0600 with `create_new`, removed on `Drop`; `pub(crate) fn scratch_file(bytes: &[u8]) -> Result<ScratchFile, String>`.
- Produces, `testing.rs`: `Repo::new` generates `keys/signer` with `ssh-keygen -q -t ed25519 -N '' -f`, configures `gpg.format ssh` and `user.signingKey <that path>`; `Repo::public_key(&self) -> String` (the `ssh-ed25519 AAAA…` line of `keys/signer.pub`, first two fields); `Repo::stranger_key_path(&self) -> PathBuf` (a second key, `keys/stranger`, generated on first call) and `Repo::stranger_key(&self) -> String` (its public line); `Repo::workspace` also writes `release/install.sh` with a block holding the signer key under principal `weforge`; `Repo::tag` now passes `--sign`; new `Repo::unsigned_tag(name, commit)` (annotated, no `--sign`); `Repo::tag_with(name, commit, key_path)` signs with another key via `-c user.signingKey=<path>`.

- [ ] **Step 1: Write the failing tests in `check_versions.rs`**

```rust
#[test]
fn the_allowed_signers_are_the_lines_between_the_markers() {
    let script = "#!/bin/sh\nallowed_signers() {\n  cat <<'EOF'\n# BEGIN allowed signers\n# babbie\nweforge ssh-ed25519 AAAA\n# END allowed signers\nEOF\n}\n";
    assert_eq!(allowed_signers(script).as_deref(), Some("# babbie\nweforge ssh-ed25519 AAAA\n"));
    assert_eq!(allowed_signers("# BEGIN allowed signers\n"), None);
    assert_eq!(allowed_signers(""), None);
}

#[test]
fn a_tag_signed_by_a_listed_key_passes_and_any_other_fails() {
    let repo = Repo::new();
    repo.workspace();
    repo.set_version("0.1.0");
    let release = repo.commit("release 0.1.0");
    repo.push_main();
    repo.tag("releases/0.1.0", &release);                      // signed by the listed key
    assert_eq!(check(&repo), Vec::<String>::new());
    repo.git(&["tag", "--delete", "releases/0.1.0"]);
    repo.unsigned_tag("releases/0.1.0", &release);
    assert_eq!(check(&repo), [
        "releases/0.1.0 is not signed by a key between the allowed signers lines of release/install.sh; delete it and tag again with cargo xtask tag"
    ]);
    repo.git(&["tag", "--delete", "releases/0.1.0"]);
    let stranger = repo.stranger_key_path();
    repo.tag_with("releases/0.1.0", &release, &stranger);
    assert_eq!(check(&repo).len(), 1);
}

#[test]
fn an_install_script_without_the_signers_block_is_an_error() {
    let repo = Repo::new();
    repo.workspace();
    repo.set_version("0.1.0");
    let release = repo.commit("release 0.1.0");
    repo.push_main();
    repo.tag("releases/0.1.0", &release);
    repo.write("release/install.sh", "#!/bin/sh\n");
    let error = defects(&repo.handle(), "rad/main").unwrap_err();
    assert_eq!(error, "release/install.sh has no block between `# BEGIN allowed signers` and `# END allowed signers`, which names the keys that sign releases");
    repo.write("release/install.sh", "# BEGIN allowed signers\n# END allowed signers\n");
    assert_eq!(check(&repo).len(), 1);                           // an empty block accepts no key
}
```

Also a test that a tag fetched from the remote and absent locally is verified by its object id (push the signed tag, delete it locally, `check` passes; repeat with an unsigned pushed tag, `check` fails).

- [ ] **Step 2: Run the tests to see them fail**

Run: `cargo test -p xtask check_versions::`
Expected: FAIL (`allowed_signers` undefined; signatures not checked).

- [ ] **Step 3: Implement**

`defects` reads `INSTALL_SCRIPT` from the working tree once; a missing file or block is the `Err` above; `released_defects` gains an `allowed: &str` parameter and runs `signature_defect` after `tag_defect`. `tag.rs` reads the block from `INSTALL_SCRIPT` at `Side::Commit(&commit)`, the commit being tagged, and refuses with the same message when it is missing. `signature_defect` writes `allowed` to a `scratch_file` and runs `git.test(&["-c", "gpg.ssh.allowedSignersFile=<path>", "verify-tag", &tag.object])`: `false` is the defect string above. (Git finds the principal itself; the block holds only release keys, which is what makes the check mean "a release key signed it".) Update the `testing.rs` helpers as the Interfaces block says; every test that tags a release now signs through `Repo::tag`.

- [ ] **Step 4: Run the checks**

Run: `cargo test -p xtask && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add xtask/src
git commit -m "check-versions: verify a release tag's signature against install.sh's signers"
```

---

### Task 4: `cargo xtask tag` checks the signing key, then signs

**Files:**
- Modify: `xtask/src/git.rs` (`Git::config`, `Git::with_env`), `xtask/src/tag.rs`, `xtask/src/testing.rs`

**Interfaces:**
- Produces, `git.rs`: `pub(crate) fn config(&self, key: &str) -> Result<Option<String>, String>` (`git config --get`; exit 1 is `None`); `pub(crate) fn with_env(self, key: &str, value: &OsStr) -> Self` adding a variable to every command the handle runs.
- Produces, `tag.rs`: `fn run_tag(git: &Git, commit: Option<&str>, main: &str, signer: &str) -> Result<Outcome, Vec<String>>`, `signer` being the public key line `rad self --ssh-key` prints; `fn signing_defect(git: &Git, signer: &str, allowed: &str) -> Result<Option<String>, String>`; `fn radicle_key() -> Result<String, String>` running `rad self --ssh-key` (10 s, via `crate::command_output`).
- Produces, `testing.rs`: `Repo::agent(&mut self) -> String` starts `ssh-agent -D -a <dir>/agent.sock` (waits for the socket, kills the child on `Drop`), `ssh-add`s `keys/signer`, sets `user.signingKey` to `key::<public line>`, and returns that public line; `Repo::handle()` and `Repo::git()` set `SSH_AUTH_SOCK` when an agent runs.

- [ ] **Step 1: Write the failing tests in `tag.rs`**

```rust
#[test]
fn the_signing_configuration_is_checked_before_anything_is_tagged() {
    let (mut repo, _) = released();
    let signer = repo.public_key();
    // user.signingKey is a path, not key::<rad key>.
    let refusals = run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err();
    assert!(refusals[0].starts_with("git's user.signingKey is "), "{refusals:?}");
    assert!(refusals[0].ends_with(&format!(", not key::{signer}, the Radicle key rad self --ssh-key prints; run git config user.signingKey 'key::{signer}'")));
    assert!(repo.git(&["tag", "--list"]).is_empty());
    let signer = repo.agent();
    repo.git(&["config", "gpg.format", "openpgp"]);
    assert_eq!(run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err(),
        ["git's gpg.format is openpgp, not ssh; run git config gpg.format ssh"]);
    repo.git(&["config", "gpg.format", "ssh"]);
    let stranger = repo.stranger_key();
    assert_eq!(run_tag(&repo.handle(), None, "rad/main", &stranger).unwrap_err(), [format!(
        "git's user.signingKey is key::{signer}, not key::{stranger}, the Radicle key rad self --ssh-key prints; run git config user.signingKey 'key::{stranger}'"
    )]);
}

#[test]
fn a_radicle_key_outside_the_allowed_signers_is_refused() {
    let (mut repo, _) = released();
    let signer = repo.agent();
    repo.write("release/install.sh", "# BEGIN allowed signers\n# END allowed signers\n");
    repo.commit("drop the signers");
    repo.push_main();
    assert_eq!(run_tag(&repo.handle(), None, "rad/main", &signer).unwrap_err(), [format!(
        "the Radicle key {signer} is not between the allowed signers lines of release/install.sh; a tag it signs fails check-versions, so add the key there first"
    )]);
}

#[test]
fn the_tag_is_signed_by_the_radicle_key() {
    let (mut repo, release) = released();
    let signer = repo.agent();
    let outcome = run_tag(&repo.handle(), None, "rad/main", &signer).unwrap();
    assert_eq!(outcome.created.as_deref(), Some("releases/0.1.0"));
    assert_eq!(tagged(&repo, "releases/0.1.0"), (release, "Release 0.1.0".to_owned()));
    assert!(repo.git(&["for-each-ref", "--format=%(contents:signature)", "refs/tags/releases/0.1.0"]).starts_with("-----BEGIN SSH SIGNATURE-----"));
    assert_eq!(crate::check_versions::defects(&repo.handle(), "rad/main").unwrap(), Vec::<String>::new());
}
```

Every other `tag.rs` test calls `repo.agent()` first and passes its key, so the existing behaviour tests run against the signed path.

- [ ] **Step 2: Run the tests to see them fail**

Run: `cargo test -p xtask tag::`
Expected: FAIL (`run_tag` has three parameters; no `agent`).

- [ ] **Step 3: Implement**

`signing_defect` order: `gpg.format` must be `ssh`; `user.signingKey` must equal `key::{signer}` (an unset value reads `unset` in the message); `allowed` must contain a line whose second and third fields equal `signer`'s two fields. `run_tag` runs it once the commit is resolved and checked out, before any tag is read or created, so nothing is tagged on a refusal; `allowed` is the block Task 3 already reads at the commit being tagged, the same statement `check-versions` will read. `create` adds `--sign`. `tag()` calls `radicle_key()` and refuses with `cannot read the Radicle key: {error}` when `rad` is missing.

- [ ] **Step 4: Run the checks**

Run: `cargo test -p xtask && cargo clippy --all-targets -- -D warnings && cargo fmt --check`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add xtask/src
git commit -m "tag: sign releases/<version> with the Radicle key after checking Git signs with it"
```

---

### Task 5: The build and install scripts read the repository version

**Files:**
- Modify: `release/build`, `release/install.sh:70-76` (`is_version`), `release/test-install`

**Interfaces:**
- Produces: `release/build` reads `version` from the root `Cargo.toml`'s `[workspace.package]`, requires the annotated tag `releases/<version>` at HEAD, and writes `release/artifacts/<version>/` (rehearsal: `release/artifacts/rehearsal-<version>/`). Archive names stay `weforge-<version>-<target>.tar.gz`. `install.sh` accepts `X.Y.Z` and `X.Y.Z-rc.N`.

- [ ] **Step 1: Add the failing install test cases**

In `release/test-install`, beside the existing version cases, add a release `0.3.0-rc.1` under `$good` (not named by `latest`) and assert: `WEFORGE_VERSION=0.3.0-rc.1` installs it and `weforge --version` prints `weforge 0.3.0-rc.1 (…)`; `WEFORGE_VERSION=0.2.0-dev.1` and `WEFORGE_VERSION=0.2.0-dev` stop with `WEFORGE_VERSION must be a version such as 0.1.0, not …`.

- [ ] **Step 2: Run it to see it fail**

Run: `release/test-install`
Expected: FAIL on the `0.3.0-rc.1` install.

- [ ] **Step 3: Implement**

`is_version`'s pattern becomes `[0-9]+\.[0-9]+\.[0-9]+(-rc\.[1-9][0-9]*)?`. In `release/build`: `version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)` after the `[workspace.package]` table (use `awk '/^\[workspace.package\]/{s=1;next} /^\[/{s=0} s && /^version = /'` and strip the quotes); `tag=releases/$version`; `out=$PWD/release/artifacts/$version` and `rehearsal-$version`; the header comment and the final messages name `releases/<version>` and the new directory. Update the comment's usage lines.

- [ ] **Step 4: Verify**

Run: `shellcheck release/install.sh release/test-install release/build && release/test-install && release/build --rehearse`
Expected: shellcheck silent; test-install passes; the rehearsal writes `release/artifacts/rehearsal-0.2.0-dev/` with four archives (needs Podman; where this host's Podman runs elsewhere, `PODMAN='ssh babbie-host podman'`). Delete the rehearsal directory afterwards.

- [ ] **Step 5: Commit**

```bash
git add release/build release/install.sh release/test-install
git commit -m "release: build from releases/<version> and install release candidates by name"
```

---

### Task 6: `release/register` records the published archives

As built, pass one also takes each archive's CID from `rad-artifact cid` before anything is registered, rather than parsing `register`'s JSON output; `release/register` and its test are the reference.

**Files:**
- Create: `release/register`, `release/test-register`

**Interfaces:**
- Produces: `release/register`, POSIX `sh`, run with the tag checked out:

```
release/register            register release/artifacts/<version>/*.tar.gz in the
                            release record of releases/<version>, after checking
                            that weforge.build serves the same bytes
```

Environment: `WEFORGE_RAD_ARTIFACT_BIN` (default `rad-artifact` on `PATH`), `WEFORGE_DOWNLOAD_URL` (default `https://weforge.build/releases/weforge`, as in `install.sh`). Constants: `RID=rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`. Exit 1 with `fatal: …` on the first failure; exit 2 on bad usage.

- [ ] **Step 1: Write `release/test-register` first**

A test modeled on `release/test-install`: a temporary directory with four fake archives under `artifacts/0.2.0/`, a fake `rad-artifact` on `WEFORGE_RAD_ARTIFACT_BIN` that appends its arguments to a log and, for `register … --json`, prints `{"cid":"bafk<name>","name":"<name>","releaseId":"r","oid":"o","metadata":{}}`, and a served directory reached through `WEFORGE_DOWNLOAD_URL=file://…`. The script under test needs a Git checkout whose HEAD is tagged `releases/0.2.0` with root version `0.2.0`: the test makes one with `git init`, an annotated tag, and `git -c` identity. Cases:

1. All four URLs serve the same bytes: exit 0; the log holds, in order, four `register <file> --repo RID --revision releases/0.2.0 --name <file name> --json --no-input` lines, each followed by `location add --repo RID --cid bafk<name> --revision releases/0.2.0 <base>/0.2.0/<name>`, then one `show releases/0.2.0 --repo RID --pretty`.
2. The third archive's served copy differs by one byte: exit 1, stderr `fatal: <base>/0.2.0/<name> does not serve the bytes of release/artifacts/0.2.0/<name>`, and the log is empty.
3. One archive missing from the served directory: exit 1, `fatal: could not download <url>`, log empty.
4. HEAD not at `releases/0.2.0`: exit 1, `fatal: HEAD is not releases/0.2.0; run git checkout releases/0.2.0`.
5. Fewer than four archives in the directory: exit 1 naming the directory.

- [ ] **Step 2: Run it to see it fail**

Run: `release/test-register`
Expected: FAIL (`release/register` missing).

- [ ] **Step 3: Write `release/register`**

Order: `cd "$(git rev-parse --show-toplevel)"`; read the version as `release/build` does; `tag=releases/$version`; require `git cat-file -t "$tag"` = `tag` and `git rev-parse "$tag^{commit}"` = HEAD; `dir=release/artifacts/$version`; require exactly the four `weforge-$version-<target>.tar.gz` for the targets `x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin`; `command -v` the artifact tool and `curl`. Pass one: for each archive `curl --proto '=https,file' -fsSL -o "$work/$name" "$base/$version/$name" || fatal "could not download …"` then `cmp -s`. Pass two: `cid=$("$rad_artifact" register "$dir/$name" --repo "$RID" --revision "$tag" --name "$name" --json --no-input | sed -n 's/.*"cid":"\([^"]*\)".*/\1/p')`, fatal when empty; `"$rad_artifact" location add --repo "$RID" --cid "$cid" --revision "$tag" "$base/$version/$name"`. Finally `"$rad_artifact" show "$tag" --repo "$RID" --pretty`. `mktemp -d` work directory removed on `EXIT`.

- [ ] **Step 4: Verify**

Run: `shellcheck release/register release/test-register && release/test-register`
Expected: silent shellcheck, test passes.

- [ ] **Step 5: Commit**

```bash
git add release/register release/test-register
git commit -m "release: register the published archives in the release record"
```

---

### Task 7: The release guide and the contributor guide describe the repository release

**Files:**
- Rewrite: `docs/release.md`
- Modify: `CONTRIBUTING.md` (the `check-versions` paragraph, "Everyday checks" note on `release/`, and the native-suites sentence naming the seed release), `README.md:93` (the `xtask` row names the tag and version check as they now are)

**Interfaces:**
- Consumes: everything above; the guide is where a releaser reads the commands.

- [ ] **Step 1: Rewrite `docs/release.md` with these sections and facts**

Use the `weforge:documentation` skill for the writing. Sections, in order, each carrying the facts pinned here:

1. **Intro.** One version for the repository; one release is one signed tag `releases/<version>`; every release builds, signs and publishes the `weforge` archives and registers them in a Radicle release record, which weforge.build counts.
2. **Three kinds of version.** Keep the table; the release-version row reads `weforge 0.2.0-dev`, "The repository".
3. **Versions.** Root `Cargo.toml` `[workspace.package] version`, inherited by every member; one `CHANGELOG.md`; grammar table (`0.2.0-dev` none, `0.2.0-rc.1` `releases/0.2.0-rc.1`, `0.2.0` `releases/0.2.0`); raising rule (patch, or minor for a break of any contract under `contracts/`; after `0.2.0-rc.1` back to `0.2.0-dev`); the rule that a tagged commit is the last at its version; the six checks of the spec's "Checks" section; the sentence that the checks read `releases/*` only and the seven package tags are outside them.
4. **Tags.** Name, message, SSH signature by the Radicle key, `cargo xtask tag [--commit] [--main]` behaviour including the three signing checks and the Git configuration to set (`git config gpg.format ssh`, `git config user.signingKey "key::$(rad self --ssh-key)"`); `rad sync --fetch` before tagging; the canonical-refs rule paragraph.
5. **A release candidate is a release.** Tagged, built, published under its version, registered, counted; `latest` not moved; ops may deploy it; `check-seed --expect releases/X.Y.Z-rc.N`.
6. **The release procedure.** Numbered: patch (version and changelog date), merge, tag and push, build (`release/build`, rehearsal), qualify (keep the container recipe with `release/artifacts/$version`), hand off (the issue names version, tag, commit, checksums; filed with weforge-infra `rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`, where the seed's pins live since 2026-10-22), publish (under `/releases/weforge/<version>/`; `latest` for a final release), register (`release/register`, what it checks, that re-running is safe, that only archives are registered and why), verify (`rad-artifact show releases/<version>` on another node, or the seed's next stats run).
7. **The seed's deployment.** Ops builds `registry` and `observatory` with Nix from the same tag, pins `releases/<version>` with the commit, and runs `cargo xtask check-seed --expect releases/<version>`; what `check-seed` reads (keep the existing paragraph, renamed tag).
8. **Changing the install script.** Keep, adding `release/register release/test-register` to the shellcheck line and `release/test-register` to the run.
9. **Backfill.** The table from the spec (three rows), the reason seed releases are recorded against commits, and a line per record for Task 9 to fill: `Record: <object id>, created <date>`.
10. **Field tests.** Keep.

Remove: "A development release", "A seed release" as separate procedures, "Launch passages", "crates.io", and every mention of `check-publish`, `-dev.N`, per-package versions, `VERSIONED`, inputs and feature tables.

- [ ] **Step 2: Update `CONTRIBUTING.md` and `README.md`**

The `check-versions` paragraph: reads the root manifest's version against `releases/*` tags and `rad/main`; a released or candidate version is tagged once on `main`; a tagged commit is the last at its version; a tag's signature verifies against `release/install.sh`'s allowed signers; the v1 fixtures stay append-only; `--main <ref>`. "A change under `release/`" also passes `release/test-register`. `README.md`'s `xtask` row: "the version check and the signed release tag through `cargo xtask check-versions` and `cargo xtask tag`".

- [ ] **Step 3: Verify the links and the words**

Run: `grep -rn 'check-publish\|dev\.N\|-dev\.[0-9]\|VERSIONED\|weforge-<version>' docs/release.md CONTRIBUTING.md README.md AGENTS.md crates/*/README.md`
Expected: no output. Then read the guide once as a releaser who has never released here, and fix what does not follow.

- [ ] **Step 4: Commit**

```bash
git add docs/release.md CONTRIBUTING.md README.md
git commit -m "docs: describe the repository release, its tag, record and candidates"
```

---

### Task 8: Request the weforge-infra change, before the first candidate

**Files:** none here. An issue in weforge-infra (`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`), opened with the `weforge:radicle` skill.

- [ ] **Step 1: Open the issue**

Title: `Pin the seed by releases/<version> and pass it to check-seed --expect`. Body: this repository releases as one version tagged `releases/X.Y.Z` (or `releases/X.Y.Z-rc.N` for a candidate, which may be deployed) from the patch above; the pin at `os/guest/seed/tools.nix` records the tag `releases/<version>` with its commit; the post-deployment check runs `cargo xtask check-seed --expect releases/<version>`; a candidate tag is accepted. Name the weforge commit that lands the change once it is merged.

- [ ] **Step 2: Record the issue id**

Add the issue id to the hand-off section of `docs/release.md` in one commit: `docs: name the weforge-infra change for the releases/ tag`.

---

### Task 9: Backfill the three records (an operation on the build host)

Run on the build host (this host carries babbie's key; `rad self --ssh-key` prints the key `install.sh` lists for babbie) with `rad-artifact` 0.20.0 (`/var/lib/orca/.local/bin/rad-artifact`) and the node running. Nothing here is a patch except the final note in the guide.

- [ ] **Step 1: Check the 0.1.0 archives against weforge.build**

```sh
cd "$(git rev-parse --show-toplevel)"
for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin aarch64-apple-darwin; do
  n=weforge-0.1.0-$t.tar.gz
  curl -fsSL -o /tmp/$n https://weforge.build/releases/weforge/0.1.0/$n && cmp /tmp/$n release/artifacts/weforge-0.1.0/$n && echo "same: $n"
done
```

Expected: four `same:` lines. Stop on anything else.

- [ ] **Step 2: Register the four archives against their commit**

The commit, `5a457e1e`, carries three package tags (`weforge-0.1.0`, `weforge-conventions-0.1.0`, `weforge-registry-api-0.1.0`), so the record is made against the commit, as for the seed releases. Run the registration block in `docs/release.md`'s Backfill section, which takes each CID from `rad-artifact cid` and stops at the first failure.

Expected: one record with four artifacts, each with one location.

- [ ] **Step 3: Create the two seed-release records**

```sh
RID=rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
rad-artifact create 164f260b --repo $RID --no-input --json
rad-artifact create 64849807 --repo $RID --no-input --json
rad sync
rad-artifact list --repo $RID
```

Expected: `list` shows three releases, one per commit (`164f260b`, `5a457e1e`, `64849807`).

- [ ] **Step 4: Confirm from elsewhere and record**

After the seed's next stats run, `https://weforge.build/stats.json` reports `"releases":3` (the observatory counts every `dev.radicle.artifact` object once per repository, tag or no tag, artifacts or none). Fill the three `Record:` lines in `docs/release.md`'s Backfill section with the object ids `list` printed and the date, and commit: `docs: record the backfilled release records`.

---

## Self-review notes

- **Spec coverage.** Versions (Task 1, 2), tags and signing (2, 4), checks including signature and `releases/*` only (2, 3), input tracking removed (2), build and publish (5), register with URL check (6), backfill (9), documents (2, 7), infra request before the first candidate (8), crates.io retirement (2), conventions contract (1), `check-seed --expect` (2), discovery version follows (inherited `CARGO_PKG_VERSION`, no code). `stamp.rs` does not change: build scripts still watch the members they build from.
- **Known deviation from the spec's wording.** Git's SSH verification accepts any principal in the allowed-signers file, so the check is "signed by a key in the block", which is what the spec wants; the plan says so in Task 3 Step 3. The spec's claim that the count equals `rad-artifact stats` is not exact: `stats` hides a release with no artifacts, while the observatory counts every object, so the two tagless backfill records count on the site and not in `stats`. Task 9 Step 4 states the observatory's rule.
- **Type consistency.** `Tag.object` is introduced in Task 2 and used in Task 3; `released_defects` gains `allowed: &str` in Task 3 and `tag.rs` passes it from Task 3 on; `run_tag` gains `signer` in Task 4; `Repo::tag` signs from Task 3 on, so Task 2's tag tests pass unsigned tags only until Task 3 rewrites the helper.
