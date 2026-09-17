# WeForge CLI

WeForge CLI is a Rust tool for creating general-purpose repositories and setting
up existing Git projects for WeForge and Radicle collaboration, for people and
coding agents.

## Current boundary

The current implementation can create a new **private** project or adopt an
existing Git worktree while preserving its history and in-progress work. It is
not the complete MVP:

- `weforge new <name> --private` creates the directory, Git repository,
  collaboration scaffold, initial commit, private Radicle repository, identity,
  node setup, and verified local-ready result.
- `weforge init --private` adopts an ordinary worktree with its own `.git`
  directory and named branch, including dirty or unborn projects. It preserves
  README and appends missing collaboration guidance to eligible tracked text
  files without folding the owner's staged or unstaged edits into the setup
  commit. Safe missing collaboration files are added.
- `--no-update-existing` keeps the earlier preservation policy: every occupied
  setup path is left alone and reported, while safe missing paths are still
  created. Recorded and completed operations retain the policy they started
  with.
- `weforge init` also resumes an interrupted or completed operation from any
  subdirectory. Recorded choices, initial history and the selected commit are
  retained across reruns.
- Public remains the product default, but public setup is not yet available. A default or explicit `--public` request exits without silently creating
  a private repository.

Native development checks cover Linux x86_64, including fresh Codex and Claude Code
sessions in a generated project and an authorized clone. Installer and login-startup
checks are adapter-level, so real Ubuntu/Debian, macOS, Linux ARM64 and WSL2
verification remains open. The current code is not a published release or a
complete MVP.

## Build

Rust 1.98.0 is pinned by `rust-toolchain.toml`. From this repository:

```sh
cargo build
cargo test
```

The executable is written to `target/debug/weforge`. For a release-mode local
build, use `cargo build --release` and `target/release/weforge`.

## Use

Create a private project interactively:

```sh
cargo run -- new garden --private
```

For noninteractive use, provide an alias when no Radicle identity exists and
request JSON output if useful:

```sh
cargo run -- new garden --private --alias alice --json
```

Resume the same operation either from its parent directory or from inside the
created repository:

```sh
cargo run -- new garden
cd garden
cargo run --manifest-path ../Cargo.toml -- init
```

Adopt an existing Git project while preserving its current files, history,
branch, remotes, upstream, push defaults and staging:

```sh
cd existing-project
cargo run --manifest-path ../weforge-cli/Cargo.toml -- \
  init --private --alias alice
```

Default adoption leaves README unchanged and adds the agreed Radicle guidance
once to eligible `CONTRIBUTING.md`, `AGENTS.md`, and `CLAUDE.md` files. It keeps
each HEAD, index, and working-tree view's original bytes as an exact prefix and
retains its mode, so staged and unstaged document edits remain separate. Use
`--no-update-existing` when you instead want all occupied setup paths skipped.

Deleted, ignored, unusual, unsafe, oversized, non-UTF-8, or exceptionally
flagged paths are preserved and reported as skipped. Ambiguous or inconsistent
guidance, an occupied document without a committed baseline, or a changed
recorded append stops safely with the affected path and recovery guidance.
Review the preserved file, place the required section exactly once, and commit
the intended resolution explicitly before rerunning `weforge init`; do not use
`git add .` or reset unrelated work.

Adoption adds only the `rad` remote entries required for local Radicle storage.
It does not replace the existing upstream or push selection. To publish the
recorded branch without relying on those settings, use the branch-explicit
command reported by `weforge`, for example:

```sh
git push rad HEAD:'refs/heads/main'
```

Use `--no-commit` to leave the index and history untouched. Eligible guidance is
appended only to working files for manual review. Existing history is selected
immediately; an unborn worktree must first receive a user-created initial
commit, after which `weforge init` resumes the recorded operation.

Run `cargo run -- new --help` or `cargo run -- init --help` for the supported
overrides, including external prerequisite/node management, key protection,
manual commits, startup registration, and occupied scaffold paths. Generated
projects include `CONTRIBUTING.md` and the `weforge-radicle` workflow skill.

The [product specification](docs/product-spec.md) records intended product
behavior.
