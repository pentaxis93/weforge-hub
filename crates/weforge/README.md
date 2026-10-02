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
  created. Recorded and completed setups retain the choices they started
  with.
- `weforge init` also resumes an interrupted or completed setup from any
  subdirectory. Recorded choices, initial history and the selected commit are
  retained across reruns.
- Public is the default. Public creation and adoption use the WeForge seed's
  registry at the built-in production endpoint. A public result is ready only
  after the seed verifies its copy against the recorded initial commit. Setup
  waits up to three minutes by default; `--timeout` changes that seed waiting
  period. If confirmation is incomplete, rerun `init` in the project (or `new`
  for a created project). A completed rerun reports the recorded confirmation
  and its date without contacting the seed. An unsupported public request never
  silently creates a private repository.
- `weforge remove` takes the current Radicle checkout or an explicit `rad:z…`
  repository ID off the seed. It asks `[y/N]` before deleting the seed's copy;
  automation uses `--yes`. The local repository and copies on other Radicle
  nodes are unchanged.
- `weforge tools` installs or repairs the Radicle tools WeForge uses: Radicle,
  Radicle's artifact tools (`rad-artifact` and `rad-artifact-node`, which
  `rad artifact` runs) and the Git and OpenSSH prerequisites. It reuses
  compatible tools, installs the rest from pinned, checksum-verified downloads
  under `~/.local/share/weforge/toolchains/`, links them into `~/.local/bin`
  without overwriting existing commands, and reports each tool as reused,
  installed or blocked. The artifact tools are installed even beside your own
  Radicle; another `rad-artifact` is left alone, and the report says when it
  shadows WeForge's copy. `new` and `init` run the same step, and
  `--no-install` limits them to reuse. Rerunning it is always safe.
- Setup starts Radicle's artifact daemon alongside the node; the login runner
  checks it at each start. Setup reports `Artifact downloads: ready`, or
  `not running` with the step that starts it. With `--external-node` it only
  reports; a protected profile needs `RAD_PASSPHRASE` for the daemon as for the
  node. Downloads never hold setup back.
  `rad artifact -r <rid> download --cid <cid>` needs the repository in local
  storage first: `rad clone <rid>`, or
  `rad seed <rid>` then `rad sync --fetch`.

Native development checks cover Linux x86_64; installer and login-startup checks
are adapter-level, so real Ubuntu/Debian, macOS, Linux ARM64 and WSL2 lifecycle
verification remains open. The macOS code is compile-checked for Apple Silicon
by `cargo xtask check-macos` and has never been run. Public native checks use a
loopback registry, disposable identities and foreground seed services. A live
run against `seed.weforge.build`, which has served the registry since
2026-09-26, has not been made yet. The current code is not a published release.

## Build

`weforge` is one package in the [WeForge workspace](../../README.md), and Rust
1.98.0 is pinned by the workspace's
[`rust-toolchain.toml`](../../rust-toolchain.toml). From the repository root:

```sh
export CARGO_BUILD_JOBS=2
cargo build -p weforge
cargo test -p weforge
```

The executable is written to `target/debug/weforge`. For a release-mode local
build, use `cargo build --release -p weforge` and `target/release/weforge`.

## Use

Run the tool example from the repository root.

Install or repair the tools WeForge uses:

```sh
cargo run -p weforge -- tools --json
```

For the creation and resume examples, assume the workspace clone is named
`weforge` and run from its parent directory; `my-project` will be created
beside it.

Create a private project interactively:

```sh
cargo run --manifest-path weforge/crates/weforge/Cargo.toml -- \
  new my-project --private
```

For noninteractive use, provide an alias when no Radicle identity exists and
request JSON output if useful:

```sh
cargo run --manifest-path weforge/crates/weforge/Cargo.toml -- \
  new my-project --private --alias alice --json
```

Resume the same setup either from its parent directory or from inside the
created repository:

```sh
cargo run --manifest-path weforge/crates/weforge/Cargo.toml -- new my-project
cd my-project
cargo run --manifest-path ../weforge/crates/weforge/Cargo.toml -- init
```

Adopt an existing Git project while preserving its current files, history,
branch, remotes, upstream, push defaults and staging.

The adoption examples assume `existing-project` and the workspace clone
`weforge` are sibling directories. From their parent directory:

```sh
cd existing-project
cargo run --manifest-path ../weforge/crates/weforge/Cargo.toml -- \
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
commit, after which `weforge init` resumes the recorded setup.

### Public setup and removal

To adopt publicly, use `--public` or accept the default Public choice. The
production registry endpoint and seed node are built in. From the same parent
directory as the private adoption example:

```sh
cd existing-project
cargo run --manifest-path ../weforge/crates/weforge/Cargo.toml -- init --public --alias alice
```

Public adoption saves its setup record before it changes the checkout, then
reuses the preservation rules above. If confirmation times out or connectivity
is lost, local Radicle setup remains usable but the command is incomplete; rerun
`weforge init` from the project (or any subdirectory). The recorded branch,
initial commit and registry binding are retained. With `--no-commit`, the
existing HEAD is the seed target; appended guidance remains uncommitted for
review and is not part of that target. An unborn manual adoption still needs
your first commit before native setup and seed confirmation can continue.

After public setup, the CLI shows the repository's page on the WeForge
Explorer, exactly as the seed's status links it, for example
`https://weforge.build/nodes/seed.weforge.build/rad:z…`.

To remove a repository from the seed, run `weforge remove` in its Radicle
checkout, or pass its `rad:z…` ID from anywhere. If it is registered with the
seed, or its registration or removal is in progress, a terminal run asks
`[y/N]`; supply `--yes` for scripts and `--json` runs. Removal deletes only the
seed's copy, leaving local and other nodes' copies alone. A completed public
setup rerun still reports its earlier confirmation date; it does not register a
repository again after removal.

For development and testing, `WEFORGE_REGISTRY_CONFIG` can point to an absolute
JSON file with `version`, `url`, `seed_nid`, and `seed_address`. HTTP is allowed
only for a registry URL with the literal `http://127.0.0.1` host. The effective
registry binding is journaled so an unfinished setup cannot switch endpoints
on resume. See [testing](docs/testing.md) for the loopback native setup.

Run `cargo run -p weforge -- new --help` or
`cargo run -p weforge -- init --help` for the supported
overrides, including external prerequisite/node management, key protection,
manual commits, startup registration, and occupied scaffold paths. Generated
projects include `CONTRIBUTING.md` and the `weforge-radicle` workflow skill.

The [product specification](docs/product-spec.md) describes intended behavior,
and the [roadmap](docs/roadmap.md) describes project direction and implemented
outcomes. See [testing](docs/testing.md) for native, agent and platform checks.
