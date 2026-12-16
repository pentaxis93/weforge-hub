# Changelog

Changes to this repository's programs and libraries, newest first: the
`weforge` command, the seed's `registry` and `observatory`, and the
libraries they and other WeForge services build on. One version covers the
repository. Before 1.0, a change that breaks a contract under `contracts/`
raises the minor version and any other change the patch version.

## 0.2.1

Not yet released.

## 0.2.0

2026-12-16

- Registry ledger version 2 adds `entitlements` and `services`.
  `registry migrate` explicitly moves a version-1 ledger to version 2 in
  one transaction under the reconcile lock, and succeeds without change on
  version 2 without needing the lock.
- `registry entitle` and `registry revoke` grant and revoke a repository's
  service entitlement; `registry service set` records the service node's
  `did:key:` DID. `ci` is the service name.
- `GET /registry/v1/services/{service}`, added within v1, reports the node
  and entitled repositories whose registration is complete, in RID order.
  `service-ci.json` and `service-ci-unset.json` fix its reply baseline.
- Registry codes gain `invalid-service`, `unregistered` and retryable
  `migration-pending`. `registry serve` starts on a ledger awaiting migration
  and answers requests that open it with `503 migration-pending`.
- `weforge-registry-api` gains `CI`, `service_path`, `NodeDid` and `Service`
  for the service endpoint and its canonical node DID.
- The service status contract adds the optional `releases` member, which
  WeForge's releases service writes, and `tip` is the commit a name serves
  for any service. `weforge-status-api` gains `Document::releases`, omitted
  when `None`, and the types `Releases`, `Held`, `Version` and `File`; a
  `Document` built field by field now names `releases`.
- `registry serve --releases-status-url URL` advertises the releases
  service's status address as `{"services":{"releases":{"status":URL}}}`,
  validated as `--pages-status-url` is; `weforge-registry-api` gains
  `RELEASES`. `contracts/weforge.md` describes `.weforge/releases.toml`,
  whose one key, `enabled`, turns releases on.
- `weforge status` reports WeForge releases when the seed advertises it:
  latest, each held version, each version's files with their state and
  reason, the bytes against the quota and the notes, with a step for each
  file not served. `--json` carries the document's `releases` member. The
  warning for a seed that advertises no service now names both.
- `docs/releases.md` is the publisher's guide to WeForge's releases service:
  turning it on, canonical release tags, publishing with `rad-artifact`, the
  addresses and `latest`, what the service refuses, quotas, withdrawal, the
  signed `version` file an installer checks, and labels.

- One version for the repository, in the root manifest and inherited by
  every crate. A release is one signed tag `releases/<version>`; a release
  candidate is `X.Y.Z-rc.N`, tagged, built and published under its version
  without moving `latest`.
- Every release registers its `weforge` archives in a Radicle release
  record against the tag, with their weforge.build URLs, which is what
  weforge.build counts.
- The version line in `contracts/conventions.md` takes the grammar
  `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`; its candidate form was
  `X.Y.Z-dev.N`.
- The crates.io publishing machinery is retired: no package is publishable
  and `cargo xtask check-publish` is gone.
- `weforge status [RID]` reports how WeForge sees a repository: whether the
  registry has it registered and, from the status document the seed
  advertises for WeForge Pages, every name Pages serves or refuses and why,
  with the steps that would change them. It needs no key and changes
  nothing. Its report adds `registered` and `services`.
- `weforge init` writes `.weforge/config.toml`, naming the seed, on a
  delegate's run that ends ready. It keeps a file that names the same seed
  as it is, and keeps anything else at that path with a warning naming the
  reason.
- `registry serve --pages-status-url URL` advertises WeForge Pages' status
  address in the discovery document as
  `{"services":{"pages":{"status":URL}}}`, under the
  [service status contract](contracts/service-status.md). Without it the
  member is omitted.
- `weforge-registry-api`: `Discovery` gains `services`, the WeForge services
  a seed advertises by name with their public addresses in
  `ServiceAddresses`, and `PAGES` names WeForge Pages among them. The member
  is added to the discovery document under its own rule: a server without
  services omits it, and a client reads its absence as none. A client reads
  it tolerantly, leaving out an entry it cannot read, so nothing in it stops
  `init` or `remove`. The new public field breaks code that builds a
  `Discovery` with a struct literal.
- `weforge-status-api`, a new library: `Document`, `Name`, `Kind` and
  `State`, the service status document at `schema_version` 1, written in
  UTC to the second and read tolerantly; `Document::file_name`, `<rid>.json`
  with the repository ID in full; and `rfc3339`, the document's time format,
  for `#[serde(with = …)]`. A WeForge service takes it as a Cargo git
  dependency pinned by this repository's commit.
- The `weforge` command's tests find the system's Git, OpenSSH and shell
  tools on `PATH`, not in `/usr/bin` and `/bin`, so they pass on hosts such
  as NixOS that keep nothing there.

Before 0.2.0 the packages were versioned and released separately; their
entries follow, one heading per package release, newest first.

## registry 0.1.1

2026-10-14.

- Builds with the 0.1.0 releases of `weforge-conventions` and
  `weforge-registry-api`.
- Verifying an add fetches with `--seed <requester> --replicas 1`, so the
  fetch is complete once the requester's copy has arrived. It used to inherit
  Radicle's default of three replicas, and a slow or unreachable third peer
  could consume the request's whole budget while the requester's copy had
  arrived seconds in; the client then saw `incomplete` for a registration
  that completed on the retry a minute later.

## observatory 0.1.1

2026-10-14.

- Builds with the 0.1.0 releases of `weforge-conventions` and
  `weforge-registry-api`.

## weforge 0.1.0

2026-10-13.

- `weforge init [DIRECTORY]` adds a project to WeForge: it runs
  `git init` and `rad init` where they are missing and registers the
  repository. Running it again resumes. A non-delegate is told when
  the repository has an add, removal or restore pending.
- `init` takes storage holding another identity's refs for a repository
  fetched from the network, never for an interrupted `rad init` to
  repair, even when this identity's signed refs are missing.
- `weforge remove` takes a repository off the WeForge seed.
- `weforge tools` installs or repairs the Radicle tools WeForge uses.
- `weforge --version` names the commit the command was built from:
  `weforge 0.1.0 (<commit>)`, with `-dirty` for a build from a tree with
  uncommitted changes.
- Before its first registry request, a command reads the seed's discovery
  document and stops with `incompatible-seed` when the seed does not serve
  `weforge-registry-v1`, saying whether to upgrade `weforge` or wait for
  the seed.

## weforge-conventions 0.1.0

2026-10-13.

- `Exit`: the three ordinary exits, 0, 1 and 2.
- `code::is_kebab`: the form of an error code.
- `output`: writers for a result, an event and a diagnostic, and `finish`,
  which fails a command whose result could not be written. A diagnostic's
  reason is made printable and each of its lines carries the program's prefix.
- `Stop`: observing SIGINT and SIGTERM, for services and commands.
- `Ending`: a command's ending by the signal that interrupted it, within a
  five-second budget.
- `Version` and `version!`: a program's version and the commit its build
  came from, read in the program's own package.
- `build::stamp`: records, from a program's build script, the commit its
  build came from and whether its tree was dirty.

## weforge-registry-api 0.1.0

2026-10-13. Speaks `weforge-registry-v1`.

- The constants and paths of `/registry/v1`.
- `signed_text`, `sign` and `verify`: the text a client signs and its SSHSIG
  signature.
- `Authorization`: the `WeForge-SSHSIG` header.
- The reply bodies, which a server writes exactly and a client reads
  tolerantly.
- `ErrorCode`, the closed set a server emits, and `ReceivedCode`, which keeps
  a code the client does not know.
- `CONTRACT`, `DISCOVERY_PATH` and `Discovery`: the discovery document,
  `GET /registry`, which names the service, its build and every wire
  contract it serves. It replaces `Service`, the reply to `GET /registry/v1`,
  which was never released.

## registry 0.1.0

2026-10-12.

- The ledger of registered repositories, and the commands that change and
  read it: `add`, `remove`, `status`, `reconcile`, `restore`, `work` and
  `import`.
- `serve`: the registry API, `weforge-registry-v1`, for the seed host's
  reverse proxy.
- `GET /registry`: the discovery document, which names the build and every
  wire contract the service serves.
- An audit line for every add and remove, from the commands or the API; a
  request through the API also names the client's address and `User-Agent`.
- `--version`: the version line, with the commit the build came from.

## observatory 0.1.0

2026-10-12.

- `stats`: counts the identities, repositories, issues, commits, patches and
  releases of the registered repositories and publishes them as one JSON
  file, replaced whole.
- `--version`: the version line, with the commit the build came from.
