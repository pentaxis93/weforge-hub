# WeForge CLI

WeForge CLI is a Rust tool for creating general-purpose repositories and setting
up existing Git projects for WeForge and Radicle collaboration, for people and
coding agents.

## Current boundary

The current implementation can create a project or adopt an existing Git
worktree while preserving its history and in-progress work. It is not the
complete MVP:

- `weforge new <name> --private` creates the directory, Git repository,
  collaboration scaffold, initial commit, private Radicle repository, identity,
  node setup, and verified local-ready result.
- `weforge init` adopts an ordinary worktree with its own `.git`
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
- Public is the default. Public creation and adoption require
  `WEFORGE_DEV_SEED_CONFIG` to name an explicit development seed configuration
  file; no production endpoint is bundled. A public result is ready only after
  the seed confirms the recorded initial commit and tree; local readiness alone
  remains incomplete. Setup waits up to three minutes by default, and accepts
  `--timeout` to change that wait. Interrupted public setup resumes through
  `init` in the project (or `new` for created projects). An unsupported public
  request never silently creates a private repository.

Native development checks cover Linux x86_64; installer and login-startup checks
are adapter-level, so real Ubuntu/Debian, macOS, Linux ARM64 and WSL2 lifecycle
verification remains open. Public native checks use loopback TLS, disposable
identities and a foreground seed service; they do not establish production seed
operation or deployment. The current code is not a published release.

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
cargo run -- new my-project --private
```

For noninteractive use, provide an alias when no Radicle identity exists and
request JSON output if useful:

```sh
cargo run -- new my-project --private --alias alice --json
```

Resume the same operation either from its parent directory or from inside the
created repository:

```sh
cargo run -- new my-project
cd my-project
cargo run --manifest-path ../Cargo.toml -- init
```

Adopt an existing Git project while preserving its current files, history,
branch, remotes, upstream, push defaults and staging:

```sh
cd existing-project
cargo run --manifest-path ../weforge-cli/Cargo.toml -- \
  init --private --alias alice
```

To adopt publicly, provide the development seed configuration before the first
run. Its validated endpoint, certificate hashes, receiver NID and receiver
address are recorded as the immutable binding; the configuration and CA file
paths are not binding values. Use the same compatible configuration when
resuming:

```sh
export WEFORGE_DEV_SEED_CONFIG=/absolute/path/to/development-seed.json
cd existing-project
cargo run --manifest-path ../weforge-cli/Cargo.toml -- init --public --alias alice
```

Public adoption saves its operation before it changes the checkout, then reuses
the ordinary preservation rules below. If confirmation times out or connectivity
is lost, local Radicle setup remains usable but the command is incomplete; run
`weforge init` again from the project (or any subdirectory). The recorded branch,
initial commit and first accepted receipt are retained. With `--no-commit`, the
existing HEAD is the seed target; appended guidance remains uncommitted for your
review and is not part of that target. An unborn manual adoption still needs your
first commit before native setup and seed confirmation can continue.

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

The [product specification](docs/product-spec.md) describes intended behavior,
and the [roadmap](docs/roadmap.md) describes project direction and implemented
outcomes. See [testing](docs/testing.md) for native, agent and platform checks.
