# Compatibility

The workspace supports the pinned Radicle environment below. Its Radicle and
HTTPD binaries come from the [pinned public archives](#pinned-public-prerequisites),
verified as that section describes.

## Supported environment

- x86_64 Linux with systemd as PID 1 and user namespaces enabled, which the
  sandboxed services run in;
- Radicle CLI and node 1.10.3, with `radicle-node` installed beside `rad`;
- radicle-httpd 0.28.0;
- Git for the observatory's commit counts, the commit a build from a checkout
  names, and test fixtures;
- OpenSSH `ssh-keygen` for the registry's signature tests; and
- Rust 1.98.0 with rustfmt and clippy to build and check the workspace.

The installed operator binaries are `registry` and `observatory`, under
`/usr/local/libexec/weforge-seed`. radicle-httpd runs as part of the node, with
its `User=`, `Group=` and profile, isolated by the systemd sandbox in the
[HTTPD guide](httpd.md).

## Registry native boundary

The registry acts through the selected `rad` binary using these command forms:

```text
rad seed --scope all --no-fetch RID
rad unseed RID
rad sync --fetch --seed <requester> --replicas 1 --timeout <remaining>s RID
rad sync --fetch --timeout <remaining>s RID
```

The first `sync` form verifies an add: it prefers the requester's node and
is complete once that copy has arrived. The second restores a registered
repository, and leaves peer selection and the replication target to Radicle.
Each child receives an explicit profile and hardened environment. A sync exit
of zero does not prove the repository is usable: the reconciler subsequently
reads its identity and checks delegates and public visibility.
Radicle 1.10.3 has no native repository-delete command, so removal safely checks
and deletes the literal `PROFILE/storage/<RID without rad:>` directory after
unseeding. Keep the profile dedicated to the registry.

Reads use the published `radicle` crate 0.25.1 through
`seed-radicle`: the node's own `refs/rad/id` identity document, the
policy store at `PROFILE/node/policies.db` opened read-only, and delegates'
`refs/heads/*` tips. The [registry contract](../contracts/registry.md)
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

Install the supported Radicle and HTTPD versions only from these archives:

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
