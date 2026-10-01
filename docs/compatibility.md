# Compatibility and release qualification

The workspace supports the pinned Radicle environment below. Release
qualification ties test results to a clean Git tree and an installed service
boundary; a successful build or default developer suite does not establish
that boundary.

## Supported environment

- x86_64 Linux with systemd as PID 1;
- Radicle CLI and node 1.10.3, with `radicle-node` installed beside `rad`;
- radicle-httpd 0.28.0;
- Git for the registry's object verification and test fixtures;
- OpenSSH `ssh-keygen` for the registry's signature tests; and
- Rust 1.98.0 with rustfmt and clippy to build and check the workspace.

The three installed operator binaries are `registry`, `observatory` and
`radicle-status-bridge`, under `/usr/local/libexec/weforge-seed`. The bridge
serves only the node's `status` and `config` RPCs; its isolation depends on the
accounts, permissions, ACLs, and systemd units in the
[installation guide](status-bridge.md).

## Registry native boundary

The registry acts through the selected `rad` binary using these command forms:

```text
rad seed --scope all --no-fetch RID
rad unseed RID
rad sync --fetch --timeout <remaining>s RID
```

Each child receives an explicit profile and hardened environment. A sync exit
of zero does not prove the repository is usable: the reconciler subsequently
reads its identity and checks delegates and public visibility. Peer selection
belongs to Radicle; the `registry` program has no caller-selected peer option.
Radicle 1.10.3 has no native repository-delete command, so removal safely checks
and deletes the literal `PROFILE/storage/<RID without rad:>` directory after
unseeding. Keep the profile dedicated to the registry.

Reads use the published `radicle` crate 0.25.1 through
`seed-radicle`: the node's own `refs/rad/id` identity document, the
policy store at `PROFILE/node/policies.db` opened read-only, and delegates'
`refs/heads/*` tips. Status target verification also reads refs, identity blobs,
ancestry, and trees through the libraries. It retains one hardened
`git fsck --full --no-reflogs --no-dangling <initial_commit>` child for complete
object verification. The [registry contract](../contracts/registry.md)
defines the observable behavior and storage checks.

## Radicle crate and node pairing

The published `radicle` crate 0.25.1 comes from heartwood commit `71a9104`;
Radicle 1.10.3 comes from heartwood `7e1cb40`. Between those revisions heartwood
tightened how it computes a canonical identity head. The registry therefore
never computes one: it reads only the identity document that the 1.10.3 node
itself recorded at `refs/rad/id`. Native fetch establishes that ref before add
verification.

The native suites exercise the crate against real 1.10.3 storage and the policy
database and fail if those interfaces drift apart. Identity suites additionally
check that first and later native fetches from a non-delegate preserve the
creator's canonical identity. Re-run those suites when changing the crate,
CLI, or node version; matching a version string alone is insufficient.

## Pinned public prerequisites

The release qualification accepts only these versions:

| Component | Public archive | SHA-256 |
| --- | --- | --- |
| Radicle 1.10.3, x86_64 Linux musl | `https://files.radicle.dev/releases/1.10.3/radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz` | `3d78e3ffc17f9e6eca7fcd3acc439f2252060532eb457cf17f2747fed4cc6751` |
| radicle-httpd 0.28.0, x86_64 Linux musl | `https://files.radicle.dev/releases/radicle-httpd/0.28.0/radicle-httpd-0.28.0-x86_64-unknown-linux-musl.tar.xz` | `4c5dbcc0878637f19999a696ac552fedd10b65cf8f39bb2f29336719b60ebdcd` |

Download each archive and its adjacent `.sig` file over HTTPS. Obtain the
current public release signing keys and signer identities independently from
the signing-key documentation on `radicle.xyz`; do not trust a key bundled with
the download being verified. Put only the reviewed public keys in an
`allowed_signers` file, then verify the detached SSH signature and checksum:

```sh
archive=radicle-1.10.3-x86_64-unknown-linux-musl.tar.xz
sha256sum "$archive"
ssh-keygen -Y verify -f /path/to/reviewed-allowed_signers \
  -I '<signer identity published by Radicle>' -n file \
  -s "$archive.sig" < "$archive"
```

Repeat both checks for the HTTPD archive with its independently documented
signer identity. Compare the complete SHA-256 output with the table above
before extraction. This procedure intentionally does not copy any deployment's
signer configuration.

## Release qualification

Qualify the same clean Git tree in a new disposable x86_64 systemd VM for each
platform in this matrix:

| Distribution | systemd |
| --- | --- |
| Fedora 44 | 259 |
| Debian 12 | 252 |

The VM must begin without the example accounts, profile, installed units, or
service binaries. While it still has network access, install the distribution's
compiler/build tools, Git, curl, OpenSSH client, ACL tools, and util-linux. Then
install the Rust 1.98.0 toolchain with rustfmt and clippy. For a rustup
installation, review the downloaded installer before executing it, let rustup
verify the toolchain artifacts against the release manifest, and verify the
selected tools explicitly:

```sh
curl --proto '=https' --tlsv1.2 -fsS https://sh.rustup.rs -o /tmp/rustup-init.sh
sudo -H sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain none
sudo -H /root/.cargo/bin/rustup toolchain install 1.98.0 \
  --profile minimal --component rustfmt --component clippy
for tool in cargo rustc rustfmt cargo-clippy clippy-driver rustup; do
  sudo ln -sf "/root/.cargo/bin/$tool" "/usr/local/bin/$tool"
done
rustc --version --verbose
cargo --version
rustfmt --version
cargo clippy --version
test "$(rustc --version | cut -d' ' -f1-2)" = 'rustc 1.98.0'
```

Download and verify the pinned Radicle and HTTPD archives using the table and
signature procedure above. Install their executables at
`/opt/radicle/bin/{rad,radicle-node}` and
`/opt/radicle-httpd/bin/radicle-httpd`. Use a root-owned checkout in the
disposable VM because the qualification command runs Cargo and Git as root.
From that clean checkout, fetch every locked Cargo dependency and build the
seed's release while egress is still available. The fetch also downloads the
`weforge` command's dependencies, because the workspace has one lockfile; the
build leaves that package out, as qualification does:

```sh
test -z "$(git status --porcelain=v1 --untracked-files=all)"
sudo -H env CARGO_BUILD_JOBS=2 cargo fetch --locked
sudo -H env CARGO_BUILD_JOBS=2 cargo build --locked --release --workspace \
  --exclude weforge
```

Remove every IPv4 and IPv6 default route before installing or testing. Verify
both the routing state and an actual connection failure; a DNS failure alone is
not the check:

```sh
while ip -4 route show default | grep -q .; do sudo ip -4 route del default; done
while ip -6 route show default | grep -q .; do sudo ip -6 route del default; done
test -z "$(ip -4 route show default)"
test -z "$(ip -6 route show default)"
if curl --connect-timeout 5 --max-time 10 https://files.radicle.dev/; then
  echo 'files.radicle.dev remained reachable after egress removal' >&2
  exit 1
fi
export CARGO_NET_OFFLINE=true
```

Carry out the target-system installation in
[`status-bridge.md`](status-bridge.md) verbatim, including the account, ACL,
unit-verification, and service-start blocks. Its build command reuses the
already fetched lockfile under `CARGO_NET_OFFLINE=true`, and its install command
copies `target/release/radicle-status-bridge` to the stable entry point. Then
run the complete qualifier from the clean checkout:

```sh
sudo env WEFORGE_SEED_TOOLS_INSTALL_TEST=1 CARGO_NET_OFFLINE=true \
  CARGO_BUILD_JOBS=2 CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo xtask qualify \
  --rad-bin /opt/radicle/bin/rad \
  --httpd-bin /opt/radicle-httpd/bin/radicle-httpd
```

Qualification runs offline because a freshly started Radicle 1.10.3 node that
reaches the public network spends tens of seconds on that first contact before
it answers `config` on its control socket, which exceeds the suite's request
timeouts. Nothing in the suite needs the network: its repositories stay local
and HTTPD listens on loopback.

Before testing, the qualifier runs
`cargo build --locked --offline --release --workspace --exclude weforge`
itself, so the release binaries it records come from the tree it qualifies
rather than from an earlier build. Its nested Cargo test run selects the same
packages and also runs offline. The qualified packages are every workspace
member except the `weforge` command, which has its own native suites and
release; a unit test in `xtask` names them. The one JSON line
must report `"ok": true`, zero skipped or filtered tests, the full Rust test
total, the clean `HEAD^{tree}` ID, and distinct evidence for the qualification
runner, supplied binaries, and installed boundary. That evidence includes the
Rust toolchain, operating system, architecture, systemd, resolved Radicle and
HTTPD paths and versions, the paths and SHA-256 digests of the release-built
`radicle-status-bridge`, `registry` and `observatory`, and the
path and digest of the installed status bridge. Any failed release build, failed test,
ignored test that did not run, filtered test, dirty worktree, missing installed
boundary, or version mismatch makes qualification fail.

Run the procedure independently on both matrix rows. Together those runs
establish the workspace behavior against the pinned native binaries and the
installed account boundary on both supported service-manager versions: the
HTTP account can read the permitted configuration, repository data, and node
status through the bridge, but cannot read the node key, write configuration or
storage, replace the bridge socket, or connect to the native control socket.
They also establish the live helper limits and HTTPD's `/api/v1/node` HTTP 500
during node outage. This clean-VM result is the status bridge's isolation
evidence; a developer test run is not a substitute.
