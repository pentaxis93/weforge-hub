# weforge

[WeForge](https://weforge.build) is its operator's software factory and the
public forge where that work lives, on [Radicle](https://radicle.dev), a
peer-to-peer forge built on Git. `weforge init` adds a project to it: it runs
`git init` and `rad init` where their layers are missing, then registers the
repository with WeForge. The result is a public Radicle repository, seeded by
the local node and by WeForge.

The command is for the repositories of WeForge and of its operator's other
projects and, in time, those of people WeForge invites, not for other
projects. It asks the seed to register the repository before seeding or
announcing it, so an uninvited identity is refused before this command sends
the repository's contents off the machine. For an invited identity, it
publishes without asking for confirmation. Once the repository has reached
another node, no one can recall it, WeForge included.

A new directory becomes a Git repository and waits for its first commit.
Create a file, commit it, and run `init` again to publish it:

```sh
weforge init my-project
cd my-project
echo "# my-project" > README.md
git add README.md && git commit -m "First commit"
weforge init
```

The first run stops with `initial-commit-required`; it creates no project files.
In an existing Git project that is WeForge's operator's or invited, with a
commit:

```sh
cd existing-project && weforge init
```

## Install

```sh
curl -fsSL https://weforge.build/install.sh | sh
```

The script installs `weforge` in `~/.local/bin` after checking the archive's
checksum and its signature by a delegate of this repository. Builds exist
for Linux on x86_64 and ARM64 and for macOS; the ARM64 Linux and macOS builds
are untested. On Windows, use WSL2. To build from a checkout instead, run
`cargo install --locked --path crates/weforge`, which needs what follows.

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

Run `weforge init` at the project root, or give that root as `DIRECTORY`.
It reuses existing Git and Radicle layers and completes registration. For an
existing public Radicle repository, a delegate's run registers it; a
non-delegate can attach a working copy when it is already registered.
Project files, history, and staged or unstaged work are preserved.

A delegate's `init` also leaves `.weforge/config.toml` in the project, naming
the seed. WeForge services read it from the repository's default branch beside
each service's own file, such as `.weforge/pages.toml`, which turns that
service on with `enabled = true`. An existing file is kept as it is. The
[client contract](../../contracts/weforge.md#the-weforge-directory) gives the
details.

To name a new Radicle repository or give it a description:

```sh
weforge init existing-project --name my-project --description "Project tools"
```

A Git clone without a `rad` remote gets a new Radicle repository. To attach
to the original instead, first ensure it is in the profile's storage. Replace
`rad:z…` with its repository ID:

```sh
weforge init clone --existing rad:z…
```

If the requested repository is absent from storage, `init` reports
`missing-prerequisite` with `rad seed <rid>` as recovery guidance. If the
predicted new RID is already signed by this identity, `init` reports
`state-conflict`: use `--existing <rid>` to join it or `--name` to create a
separate repository.

`init` installs missing tools, creates a native Radicle identity when needed,
and reuses or starts the local node. It registers startup at login by default.
These choices are supplied on each run:

| Option | Use |
| --- | --- |
| `--name`, `--description` | Set a new repository's name and description. |
| `--existing RID` | Attach to a repository already in local Radicle storage. |
| `--alias ALIAS` | Give a new identity its node alias; required without prompts when no identity exists. |
| `--protect-key` | Protect a new identity's key with a passphrase. |
| `--no-install` | Reuse tools without installing missing ones. |
| `--no-startup` | Skip node startup registration. |
| `--external-node` | Require a running node managed externally. |
| `--timeout DURATION` | Change the registration waiting budget, default `3m`, for example `10m`. |
| `--json` | Write JSON and never prompt. Non-terminal input or output also selects this mode. |

Options for creating a layer are ignored with `re-init: ignored --<option>`
warnings when it exists; its name or alias is not changed. Existing key
protection is retained. A passphrase is supplied through native credential
input or `RAD_PASSPHRASE`, never as a command-line argument. For example,
noninteractive initialization with a new passphrase-free identity is:

```sh
weforge init existing-project --alias alice --json
```

Run `weforge init --help` for the options. Repair tools independently with:

```sh
weforge tools --json
```

### Completion and resumption

`init` succeeds once the registry reports the repository registered, and its
report links to the repository's page on the WeForge Explorer. Registration
means the seed has fetched it and verified public access and the requester's
delegate authority.
Text reports say `Initialized WeForge project in …` or, when already
registered, `Reinitialized existing WeForge project in …`.

The default three-minute timeout covers registration, including retries,
rather than installation or local setup. A timeout or interruption after the
project root is found reports `incomplete` and a resume command. Run the
reported command from its reported working directory. It includes the options
and directory of the invocation; a native-creation repair also supplies the
name and description needed to keep the RID. Local project work remains usable.
Other failures report an error with recovery guidance where applicable.

Every invocation observes current Git, Radicle, and registry state. Rerunning
resumes missing work and reads registry status again, including after a lost
add response. After removal, a delegate's `init` can register the repository
again.

### Status

Run `weforge status` in a Radicle checkout, or pass its `rad:z…` ID from
anywhere, to see how WeForge sees a repository: whether it is registered
and, when the seed advertises WeForge Pages, every name the repository asks
for or holds there, whether it is served, and the service's own reason when
it is not. When the seed advertises WeForge releases, it reports each
version's files the same way, with the latest version and the bytes used:

```text
$ weforge status
Status: ready
Path: /home/alice/docs
RID: rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c
Registered: yes
WeForge Pages: declared, as of 2026-10-30T18:20:11Z
  z6k5shckraee5zmjiuralvbken3c.weforge.page (derived): serving at 8fa0b0e
  docs.weforge.page (label): skipped: the label docs is held by rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr
Next: docs.weforge.page is not served: the label docs is held by rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr. Choose another label in .weforge/pages.toml.
```

It needs no key or Radicle profile and changes nothing. `--json` gives the
same report for scripts and agents, and `--timeout` bounds its reads,
default `3m`. The [client contract](../../contracts/weforge.md#status) gives
the report's members.

### Removal

Run `weforge remove` in a Radicle checkout, or pass its `rad:z…` ID from
anywhere. If it is registered with WeForge, or registration or removal is in
progress, a terminal run asks `[y/N]`; supply `--yes` for scripts and `--json`
runs. Removal deletes only the seed's copy, leaving local and other nodes'
copies alone.

For development and testing, `WEFORGE_REGISTRY_CONFIG` can point to an absolute
JSON file with `version`, `url`, `seed_nid`, and `seed_address`. HTTP is allowed
only for a registry URL with the literal `http://127.0.0.1` host. The
[testing guide](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/weforge/docs/testing.md)
describes the loopback registry.

## Current behaviour

- `init` creates Git where missing, then waits for a commit if the current
  branch has none. It creates a public Radicle repository with native
  `rad init`, attaches with native `rad init --existing`, or reuses an existing
  public repository. A delegate's run writes one project file,
  `.weforge/config.toml`, and every run keeps every other project file,
  history, and work as it finds them.
- Initialization requires a project root and a named branch. Subdirectories,
  nested locations, bare repositories, detached `HEAD`, and private Radicle
  repositories are refused. Linked worktrees, `.git` files, and symlinks work.
- Delegates can register repositories. A non-delegate can attach and seed an
  already registered repository, but an unregistered one gives
  `permission-denied` before local environment or Radicle changes.
- Interrupted native creation is repaired from storage through
  `rad clean <rid> --no-confirm` and another `rad init`, retaining its RID.
  Signed damaged storage is preserved and reported for inspection.
- Registration reads status first and sends a signed add only when unknown.
  Once the seed accepts the add, or reports the repository pending or
  registered, an unseeded repository is seeded with scope `all` and announced
  to the seed. It is ready when the registry reports the repository registered.
- `weforge status` reads the registry's status and, for WeForge Pages and
  WeForge releases each, the status document when the seed advertises the
  service, and reports them with the steps that would change them. A seed
  that advertises neither is reported for registration alone, with a
  warning.
- `weforge tools` installs or repairs Radicle, its artifact tools, and Git and
  OpenSSH prerequisites. It reuses compatible tools, installs the rest from
  pinned, checksum-verified downloads under `~/.local/share/weforge/toolchains/`,
  and links them into `~/.local/bin` without overwriting existing commands.
  Each tool is reported as reused, installed, or blocked. Artifact tools are
  installed even beside an existing Radicle; a shadowing `rad-artifact` stays
  in place and is reported. `init` runs the same operation; `--no-install`
  limits it to reuse.
- The artifact daemon starts alongside the managed node, and the login runner
  checks it at each start. Artifact downloads are reported as `ready` or
  `not_running` with recovery guidance. With `--external-node` the command
  only reports their state. A protected profile needs `RAD_PASSPHRASE` for
  daemon and node startup. Downloads do not hold registration back.
  `rad artifact -r <rid> download --cid <cid>` needs local storage first:
  `rad clone <rid>`, or `rad seed <rid>` then `rad sync --fetch`.

## What has been verified

Native development checks cover Linux x86_64; installer and login-startup checks
are adapter-level, so real Ubuntu/Debian, macOS, Linux ARM64, and WSL2 lifecycle
verification remains open. The macOS code is compile-checked for Apple Silicon
by `cargo xtask check-macos` and has never been run. Public native checks use a
loopback registry, disposable identities, and foreground seed services.

Tests in `tests/init.rs` and `tests/registry_native.rs` verify that when
registration completes, `init` lists `View it at <url>.` first among its
next steps, using the `url` from the registry's status reply.

`seed.weforge.build` has served the registry since 2026-09-26. On 2026-12-19
the registry confirmed registration and returned
`https://weforge.build/nodes/seed.weforge.build/<rid>` for each of the 13
repositories the seed served. We have no record of anyone running `weforge`
against that seed, so we don't know whether `weforge init` registered any
of them.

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
  describes the native and platform checks.
- The [changelog](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/CHANGELOG.md)
  lists what each version changed.

## Licence

[MIT](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/LICENSE).
