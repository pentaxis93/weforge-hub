# weforge

`weforge` sets up a project on [WeForge](https://weforge.build), which runs
services for projects on [Radicle](https://radicle.dev), a peer-to-peer forge
built on Git. It creates a new project or brings in an existing Git project,
sets up a Radicle identity and node where they are missing, and registers the
project with WeForge unless it is private. It runs interactively in a terminal,
or without prompts when given `--json`.

```sh
weforge new my-project
```

## Install

`weforge` has not been released yet, so `cargo install weforge` does not work.
Until the first release, build it from a checkout of its repository,
`rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`. From the repository root:

```sh
cargo install --locked --path crates/weforge
```

Cargo builds the command and installs it as `~/.cargo/bin/weforge`.

The build needs Rust 1.98.0 or later and a C compiler, which builds the C
libraries the command links. An older Cargo refuses the build and names the
version it needs.

| Distribution | Packages |
| --- | --- |
| Fedora | `sudo dnf install gcc` |
| Debian and Ubuntu | `sudo apt-get install gcc libc6-dev` |

`--locked` builds with the dependency versions the command was tested with.
Without it Cargo selects the newest compatible version of every dependency.

The command runs on x86_64 Linux. See [what has been verified](#what-has-been-verified)
for the other platforms.

## Use

Install or repair the tools WeForge uses:

```sh
weforge tools --json
```

Create a private project interactively. `my-project` is created in the
current directory:

```sh
weforge new my-project --private
```

For noninteractive use, provide an alias when no Radicle identity exists and
request JSON output if useful:

```sh
weforge new my-project --private --alias alice --json
```

Resume the same setup either from its parent directory or from inside the
created repository:

```sh
weforge new my-project
cd my-project
weforge init
```

Adopt an existing Git project while preserving its current files, history,
branch, remotes, upstream, push defaults and staging.

```sh
cd existing-project
weforge init --private --alias alice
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
production registry endpoint and seed node are built in:

```sh
cd existing-project
weforge init --public --alias alice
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
on resume. The [testing guide](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/docs/testing.md)
describes the loopback native setup.

Run `weforge new --help` or `weforge init --help` for the supported
overrides, including external prerequisite/node management, key protection,
manual commits, startup registration, and occupied scaffold paths. Generated
projects include `CONTRIBUTING.md` and the `weforge-radicle` workflow skill.

## Current behaviour

The command can create a project or adopt an existing Git worktree while
preserving its history and in-progress work. It is not the complete MVP:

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

## What has been verified

Native development checks cover Linux x86_64; installer and login-startup checks
are adapter-level, so real Ubuntu/Debian, macOS, Linux ARM64 and WSL2 lifecycle
verification remains open. The macOS code is compile-checked for Apple Silicon
by `cargo xtask check-macos` and has never been run. Public native checks use a
loopback registry, disposable identities and foreground seed services. A live
run against `seed.weforge.build`, which has served the registry since
2026-09-26, has not been made yet. The command has not been released.

## For contributors

`weforge` is one package of the
[WeForge workspace](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr),
which pins Rust 1.98.0. From the repository root:

```sh
export CARGO_BUILD_JOBS=2
cargo build -p weforge
cargo test -p weforge
```

The executable is written to `target/debug/weforge`.

- The [product specification](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/docs/product-spec.md)
  describes intended behaviour.
- The [client contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/weforge.md)
  says what a caller of the command may rely on.
- The [roadmap](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/docs/roadmap.md)
  describes project direction and implemented outcomes.
- The [testing guide](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/docs/testing.md)
  describes the native, agent and platform checks.
- The [changelog](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/CHANGELOG.md)
  lists what each version changed.

## Licence

[MIT](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/LICENSE).
