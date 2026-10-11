# Testing WeForge CLI

Run the Cargo commands below from the repository root with build concurrency
limited on shared hosts:

```sh
export CARGO_BUILD_JOBS=2
```

Run `cargo test -p weforge` from the repository root for the command's default
suite, covering `init`, the local environment, tools and removal; `cargo test`
there runs it together with the seed's suites. It uses isolated homes, fake
native commands, real Git and native Radicle library types. Write a fake
command with `test_fixture::write_executable`, directly or through the
helpers in `tests/support`: it writes in a child process, so a test running
in parallel cannot fork while holding the file open for writing, which would
make the command fail to start with "text file busy".
Tests marked ignored need explicit native prerequisites; a default-suite pass
does not exercise them.

`cargo xtask check-macos` type-checks and lints the command, its tests
included, for macOS on Apple Silicon, as
[CONTRIBUTING.md](../../../CONTRIBUTING.md#everyday-checks) describes. It
compiles the macOS code and never runs it: the command has never been run or
qualified on macOS.

## The seam with the seed

The command and the seed meet at the
[registry API contract](../../../contracts/registry-api.md), and each side
is tested against it rather than against the other side's deployment.
`tests/registry_contract.rs` runs the client's own transport and
classifiers against the registry's own router on loopback, so drift between
the two fails in the default suite. `weforge-registry-api`'s `tests/v1.rs`
holds both sides to the v1 baseline's fixtures, and
`cargo xtask check-versions` keeps those fixtures unchanged once they are on
`main`. The deployed seed is checked read-only after every deployment with
`cargo xtask check-seed`, which the
[registry guide](../../../docs/registry.md#upgrade) describes: by default
the seed at `https://seed.weforge.build` and the stats document at
`https://weforge.build/stats.json`, which `--url` and `--stats` change.
There is no staging seed, and there are no client-side test nodes: Radicle
itself is not this repository's to test.

## Native suites

Two native suites cover the command: [tests/native.rs](../tests/native.rs)
runs it against the verified Radicle bundles and artifact tools, and
[tests/registry_native.rs](../tests/registry_native.rs) runs `weforge init` and
removal against a loopback registry. Run each from the repository root, one
case at a time, once its prerequisites below are in place:

```sh
cargo test --locked -p weforge --test native -- --ignored --test-threads=1
```

The registry suite's command is under
[Initialization against the registry](#initialization-against-the-registry).

### Prerequisites of the native suite

Use disposable homes and Radicle profiles, isolated nodes and test repositories.
Keep the operator's profile and services out of these runs. A local Radicle push
proves local storage only; read a peer's state under that peer's profile before
claiming it received a commit.

The Rust native tests expect a verified Linux x86_64 archive at
`/tmp/weforge-radicle-1.10.3-verify/radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz`.
Provision and verify it as described in the
[platform provisioning step](#provision-the-pinned-tools) below.

The artifact cases also expect the pinned `radicle-artifact` 0.20.0 Linux
x86_64 binaries in `/tmp/weforge-radicle-artifact-0.20.0-verify/`, named
as upstream publishes them. Download both from
`https://files.radicle.dev/releases/radicle-artifact/0.20.0/` over HTTPS,
then check them before use:

```sh
sha256sum rad-artifact_0.20.0_x86_64-unknown-linux-musl \
  rad-artifact-node_0.20.0_x86_64-unknown-linux-musl
RAD_HOME=/tmp/wf-cid ./rad-artifact_0.20.0_x86_64-unknown-linux-musl cid \
  rad-artifact_0.20.0_x86_64-unknown-linux-musl
RAD_HOME=/tmp/wf-cid ./rad-artifact_0.20.0_x86_64-unknown-linux-musl cid \
  rad-artifact-node_0.20.0_x86_64-unknown-linux-musl
```

The digests and CIDs must equal the
[toolchain manifest](../assets/toolchains/radicle.json)'s `artifact_tools`
entries. `managed_artifact_tools_resolve_through_rad_plugin_dispatch`
installs them through `weforge tools`' operation and runs
`rad artifact --version` through `rad`'s plugin dispatch.
A network download from a real HTTPS location is exercised by hand before
release, like the live seed run. The registry suite isolates its artifact
daemons from public relay and lookup services and stops them when each case
ends.

The seven adapter cases accept `WEFORGE_RAD_BIN` when it names rad 1.10.3
(`7e1cb406…`), with `radicle-node` and `git-remote-rad` beside it; without
that variable they use the verified archive. Run each explicitly so the
archive-dependent bundle cases are selected only on provisioned hosts:

```sh
export WEFORGE_RAD_BIN=/var/lib/orca/.local/bin/rad
cargo test --locked -p weforge --test native native_rad_init_creates_a_public_seeded_repository_this_adapter_reads -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_no_seed_repository_is_seeded_by_the_adapter -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_rad_init_existing_attaches_a_plain_clone -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_interrupted_rad_init_states_are_repaired_with_the_same_rid -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_own_repository_beside_another_identity_is_not_repaired -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_rad_clean_keeps_a_repository_this_identity_has_signed -- --ignored --exact --test-threads=1
cargo test --locked -p weforge --test native native_rad_init_existing_and_rad_clean_need_no_key -- --ignored --exact --test-threads=1
```

Other cases in [tests/native.rs](../tests/native.rs) cover identity protection,
verified tool installation and node management.

### Initialization against the registry

[tests/registry_native.rs](../tests/registry_native.rs) drives the built
`weforge` against this workspace's own `registry` program, `registry serve`
and its `registry work` reconciler, and disposable Radicle nodes. It covers
`weforge init` registering over the creator's own outbound connection,
preserving history and work in progress, resuming a lost add response or timeout,
reinitialization, non-delegate attachment and refusal, interrupted `rad init`
repair, preservation of damaged signed storage, and removal by a delegate and
a non-delegate. The repair case covers unsigned storage with and without a
readable identity document, each with and without the `rad` remote, and the
state after repair's `rad clean`; every tuple must recover the same RID.
The registry links status to the Explorer at `https://weforge.build`, as
production does, and the public cases check that the ready report shows that
link; nothing requests it.
Every profile lives under a short `/tmp/wf-…` directory with no preferred
seeds, no configured connections and static peers, so no node contacts a public
seed.

[tests/registry_contract.rs](../tests/registry_contract.rs) runs in the
default suite and needs none of this: it serves the program's router in
process, so drift between client and server fails everyday checks. This
suite remains the real client against the real seed programs.

Prerequisites:

- The `registry` binary built from this tree. `cargo xtask registry-native`
  builds it, lets Cargo decide whether an existing build still matches the
  tree, and passes the executable Cargo reports to the suite as
  `WEFORGE_REGISTRY_BIN`. Run the suite through that command: without the
  variable it stops, so it never tests a `registry` left from another tree.
  A `WEFORGE_REGISTRY_BIN` set by hand is used as given; only the command
  ensures the binary matches this tree.
- `WEFORGE_RAD_BIN`: the absolute path of the `rad` executable pinned to
  Radicle 1.10.3, with `radicle-node` and `git-remote-rad` beside it. The
  suite checks that `rad --version` starts with `rad 1.10.3 (7e1cb406`; it
  accepts these version-checked programs rather than verifying an archive.
  The variable names the executable, not its directory, as it does for the
  seed's suites.
- `WEFORGE_RAD_ARTIFACT_BIN`: the absolute path of the `rad-artifact`
  executable from the verified 0.20.0 binaries above, with
  `rad-artifact-node` beside it. The suite checks that
  `rad-artifact --version` prints `radicle-artifact 0.20.0`. `init
  --no-startup` starts the creator's artifact daemon for the session, which
  the suite stops.
- `git` and `ssh-keygen` in `/usr/bin` or `/bin`.

Every case is ignored by default and stops with a "missing prerequisite"
message when a prerequisite is missing. The command runs the cases one at a
time, and passes any further arguments to the test harness, such as
`--exact a_non_delegate_cannot_remove`:

```sh
WEFORGE_RAD_BIN=/tmp/wst-bin/radicle-1.10.3/bin/rad \
WEFORGE_RAD_ARTIFACT_BIN=/tmp/wst-bin/radicle-artifact-0.20.0/rad-artifact \
  cargo xtask registry-native
```

A pass qualifies the client against a loopback registry and disposable nodes.
It does not qualify the production deployment at `seed.weforge.build`.

## Platform lifecycle checks

Capture `date -u`, architecture, full OS/kernel version, Git, Radicle, Rust
and service-manager versions before each run. Use a fresh native user and a
real login session. Run `weforge init project`, create a file and commit it,
then rerun `weforge init` in that project. Use the defaults for installation,
startup and node management. Verify the Git and public Radicle repository,
node identity, startup registration and registration with WeForge.
Stop/start the registered service and rerun the CLI to verify readiness and
the same RID. Use the loopback registry above for isolated checks and record
production registration separately.

Run every target session except the macOS rows, which wait for hosts (see
below); one row cannot stand in for another:

| Target session | Required lifecycle evidence |
| --- | --- |
| Ubuntu 22.04+ x86_64 | apt installs missing Git/OpenSSH, systemd user unit enabled/active, logout/login, stop/start, same DID/RID |
| Debian 12+ ARM64 | apt installs missing Git/OpenSSH, kernel >=5.15, systemd user unit enabled/active, logout/login, stop/start, same DID/RID |
| Ubuntu 22.04+ ARM64 or Debian 12+ x86_64 | Completes both distribution families across both Linux architectures; repeat the same checks |
| macOS 13+ Intel (not run) | existing Git or actual Apple Command Line Tools UI completion; LaunchAgent load, logout/login, unload/load, same DID/RID |
| macOS 13+ Apple Silicon (not run) | same checks on native arm64, not translation or static artifact inspection |
| WSL2 x86_64 Ubuntu 22.04+ | WSL >=0.67.6, systemd enabled, project on Linux filesystem; `wsl.exe --shutdown`, relaunch/login, one active node, same DID/RID |
| WSL2 ARM64 where offered by the target host set | same WSL lifecycle on native ARM64; record explicitly if no target host offers it |

The macOS rows have never been run. They wait for macOS hosts, which WeForge
does not have; until then the macOS code is only compile-checked.

For protected-key coverage, create a separate project with `--protect-key` using
native credential input, record the key bytes/hash and protected state, then log
out and in. Verify the registration remains installed and the runner reports
`unlock-required` without starting a node or entering a restart loop. The pinned
node does not unlock through an SSH agent. Supply `RAD_PASSPHRASE` only in the
current invocation's environment when starting `weforge node-runner --profile
<disposable-profile>`; never persist it in a file or service-manager environment.
Verify native node status, unchanged protected key bytes, DID and RID. Stop the
node, confirm the registration still cannot start it without the passphrase, and
repeat the explicit passphrase start. Each login requires that user action.

### Provision the pinned tools

For the archive-based native cases, keep the verified Linux x86_64 archive
at the path named in [Native suites](#native-suites). On other platforms,
select that platform's archive and expected digest from the manifest.

Obtain the pinned Radicle 1.10.3 archive and detached signature named in
the [toolchain manifest](../assets/toolchains/radicle.json). Build an
`allowed_signers` file using its keys with identity `radicle`. For Linux x86_64,
verify:

```sh
sha256sum radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz
ssh-keygen -Y verify -f allowed_signers -I radicle -n file \
  -s radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz.sig \
  < radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz
```

The expected SHA-256 is
`3d78e3ffc17f9e6eca7fcd3acc439f2252060532eb457cf17f2747fed4cc6751`.

Extract only a verified archive into a disposable directory. Include the
verified artifact binaries described above when testing with `--no-install`.
Use disposable homes and explicit `RAD_HOME` profiles; do not reuse an
operator's identity or node. For loopback lifecycle checks, set static peers,
empty preferred seeds and connections, and distinct loopback listen ports as
in the native registry suite. Read native node status before treating a
connection as established.

## Updating the artifact tools pin

1. Download each target's `rad-artifact` and `rad-artifact-node` for the new
   version from `https://files.radicle.dev/releases/radicle-artifact/`.
2. Record each file's SHA-256 and its `rad artifact cid`.
3. In a local copy of upstream's repository
   (`rad:z4VYyJ9KuwMNkXGQnmKuGPGKw3inv`), read the release for the new tag
   with `rad artifact show <tag>`. Confirm that every CID matches and that
   the release's author is a current delegate of the repository's identity.
4. Only then edit the manifest's `artifact_tools`: version, accepted
   versions (those built on the same `radicle` crate as the pinned Radicle),
   `source` and every binary's URL, SHA-256 and CID.
