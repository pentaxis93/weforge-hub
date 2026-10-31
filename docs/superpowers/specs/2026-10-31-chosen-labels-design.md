# The service status contract and `weforge status`

Slug: chosen-labels
Issue: 866ff41d76f7665e18a041bc1077e47470734aa0, this repository's part of
the chosen-labels change, whose home is weforge-infra
(`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`) issue
221a219b7bd8b935b596f4c36fa9c246a10014b4.
Size: a small change against a settled design.

## Intent

WeForge Pages is gaining chosen labels, and a publisher must learn from the
command line whether a label was granted and why any name is not served.
weforge-commons (`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) ADR 0011 records that a
service reports a repository's status in a public document the seed's
discovery document advertises, under a contract held here with a crate both
sides compile against. weforge-infra's design
(`docs/superpowers/specs/2026-10-30-chosen-labels-design.md`, branch
`chosen-labels`) settles the document's shape, the discovery member and the
command in its sections "The status document", "The contract" and "The
`weforge status` command". This document records only what that design left
to the builder, as the builder's calls; everything else is the design's.

## Goals

- `contracts/service-status.md` and the crate `weforge-status-api`, exactly
  the types the sub-issue names, with serialisation tests.
- The discovery document's `services` member and `registry serve
  --pages-status-url URL`.
- `weforge status [RID] [--json] [--timeout DURATION]`, read-only, never
  prompting, tested against the loopback registry with fixture documents.
- The contracts, the client README, the product specification and the
  workspace README's package table describe them.

Non-goals: ad5fb8f's ledger `services` table, entitlements and
`/registry/v1/services/{service}`, which are designed after this merges; any
status part beyond Pages; a release.

## Approaches

The design chose the approach (a document per service, advertised by the
seed, typed by a shared crate) and rejected the registry as aggregator and a
local recomputation. Within it, the crate could be a module of
`weforge-registry-api` or its own crate; the sub-issue settles its own crate,
so the poller takes `serde` and `time` and nothing of `radicle-core`.

## The builder's calls

- **The crate.** `crates/status-api`, package `weforge-status-api`, version
  `0.1.0-dev`, versioned and retaining `publish = true` like
  `weforge-registry-api`, because `weforge` depends on it and the retained
  publish dry run resolves only the packages it covers. Its times go
  through the crate's own `rfc3339` module, which writes UTC to the second
  and reads any RFC 3339 time, so the written form the contract states is
  the crate's, not each writer's; readers that carry a time into another
  shape use it with `#[serde(with = …)]`. It formats with `time`'s RFC 3339
  support rather than `time::serde::rfc3339`, because `time`'s `serde`
  feature turns on `deranged`'s and changes that crate's `Cargo.lock` entry,
  which the seed's programs build from. weforge-infra's `outputHashes` key
  is therefore `weforge-status-api-0.1.0-dev`.
- **Adding a member.** Adding the crate to the workspace's `members` changed
  the root manifest, which `check-versions` counted as a change to every
  versioned package, though no other package builds from it. This change
  also resolves weforge issue 54448327, "Adding a workspace member counts as
  a change to the seed's programs": a package's comparison of the root
  manifest leaves out the `members`, `default-members` and `exclude` entries
  that name no directory its build contains. `observatory` still rises to
  `0.1.2-dev`, as its 0.1.1 did, because `registry`, which the seed's build
  selects beside it, takes `weforge-registry-api` 0.2.0.
- **The discovery member.** `Discovery` gains `services:
  BTreeMap<String, ServiceAddresses>`, omitted when empty and read as empty
  when absent; `ServiceAddresses { status: Option<String> }` ignores
  addresses it does not know. Every client reads the discovery document
  before its first request, so nothing in `services` can stop `init` or
  `remove`: an entry it cannot read as a service's addresses, such as one
  whose `status` is not a string, is left out, and a `services` that is not
  an object reads as none. A service's name is the name WeForge gives the
  service, the stem of its `.weforge/<name>.toml` file: `pages` now, `ci`
  when ad5fb8f lands, the same names a later ledger `services` table and
  services endpoint use. The command reads the services it knows, today
  `pages`, and leaves others out of its report. The type is not named
  `Service`, which ad5fb8f's
  endpoint reply will want. Adding a public field breaks `Discovery`'s Rust
  interface, so `weforge-registry-api` rises to `0.2.0-dev`; the wire
  change is an added member under the discovery document's own rule, and
  `registry` rises to `0.1.2-dev`.
- **`--pages-status-url`.** Exactly `https://`, a lowercase hostname, and a
  path ending in `/`, with no port, userinfo, query or fragment, validated
  as `--explorer-url` is; a failure is `registry-failed` before listening.
- **Finding the repository.** `RID` is canonical `rad:z…`, or the checkout's
  `rad` remote, found as `remove` finds it. `remove` also requires the
  repository in the local Radicle profile because it signs; `status` reads
  no profile, so it shares only the worktree and remote lookup. With neither,
  `not-git`.
- **The reads.** Discovery and registry status go through `flow::lookup`,
  exactly as `remove` reads them, with its codes: `incompatible-seed`,
  `tool-failed` at the deadline, `tool-verification-failed` for an answer
  outside the registry contract, `public-unavailable` for a refusal. The
  client keeps the discovery document it read. The Pages document is read
  from `<status><rid>.json` under the same timeout and retry rules: an
  unreachable or 502–504 answer is retried with the run's backoff, and the
  deadline is `tool-failed`, as an unreachable seed is for `init`. This is
  the reading of the design's "public-unavailable when the seed or Pages
  cannot be reached" that agrees with "as `init` does": `init` reports an
  unreachable seed as `tool-failed` at its deadline. `public-unavailable` is
  any other answer outside the contract: an advertised address that is not
  a usable URL, another status, a body that is not a status document, a
  document for another repository, or another `schema_version`.
- **The report.** `registered` and `services` appear only on `status`
  reports. `services` is an object with `pages` first when advertised: the
  document less `rid` and `schema_version`, or null on 404; `{}` when the
  seed advertises nothing, with a warning. `status` is `not_registered`
  whenever the registry answers `registered: false`, a pending add
  included, and the services are still read. `next_steps`: for not
  registered, `weforge init` (or waiting while an add is pending); per name
  not serving, the name, its reason and the action its kind and state call
  for (another label, the domain's `_git-pages-repository` TXT record, a
  poll); each note; on a 404 both readings. A document past `stale_after`
  adds the warning `WeForge Pages has not polled since <run>; …`.
- **The text form.** One line for registration, one per name
  (`<name> (<kind>): <state>[ at <tip>][: <reason>]`), each note, then
  `Next:` and `warning:` lines as other reports.

## Tests

The crate: every kind and state round-tripped, an unknown member ignored at
the document and name level, times written in UTC at second precision, a
fixture document read. The registry: the flag's validation, the member
present with the flag and absent without, the v1 fixtures unchanged. The
command, against the stub registry serving fixture discovery documents and
status files: registered with a held label, a refused label, not
registered, no Pages advertised, a 404, Pages unreachable, a stale
document, a malformed document, the text and JSON forms, a checkout's RID,
and `not-git`.
