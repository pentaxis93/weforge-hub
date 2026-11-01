# Registry CI entitlements and the service node endpoint

Slug: weforge-ci
Issue: ad5fb8f1360f7cc712061eb5a5eff601e646bb4e, this repository's part of
the weforge-ci change, whose home is weforge-infra
(`rad:z4UfkCMB1pmskpWMQUutj8yr7aLF3`) issue
aa29d7bd8805a7b3ea90c262710cff65dc9bf18d. The home's approved design is
`docs/superpowers/specs/2026-10-30-weforge-ci-design.md` at commit
544f3d9be65535e380571c2fa077e2f264cf90fc, section "The registry's part" and
decision 9.
Size: a project.

## Intent

WeForge CI needs a registry-owned answer to two questions: which repositories
it may serve, and which node produces trusted evidence. Anyone can write
public CI job COBs into a public repository, so a consumer must learn
WeForge's CI node from the seed's registry, never from a repository's own key
list. The registry's ledger already says which repositories WeForge holds;
this change makes it also say which of them are entitled to a service and
which node serves that service, and publishes that fact over the registry's
public API.

## Goals

- Ledger version 2: `entitlements` and `services` tables, with the rule that
  an entitlement exists only for a repository the ledger holds enforced by
  the schema.
- `registry … migrate`, moving a version-1 ledger to version 2 in one
  transaction under the reconcile lock, idempotent on a version-2 ledger.
- Operator commands `entitle`, `revoke` and `service set`, in the style of
  `add` and `remove`.
- `GET /registry/v1/services/{service}`, public and unsigned, with a literal
  v1 fixture, and the status reply unchanged.
- A retryable refusal, `migration-pending`, for the minute between the seed's
  deploy and the operator's migration.
- `contracts/registry.md`, `contracts/registry-api.md` and `docs/registry.md`
  state the schema, migration, commands, codes and endpoint; the changelog
  records them.
- Tests within the repository's fixture-only boundaries prove migration and
  strict opening, entitlement validation and removal, service and `did:key`
  validation, the exact reply shape and RID order, the null node, 404 and
  caching.

## Non-goals

- The `weforge` client. No command reads the new endpoint; its consumer is
  the CI guest's poller in weforge-infra, and Docket later.
- The discovery document. Its `services` member carries a service's public
  addresses, and CI publishes no status document yet. `ci` is not added to
  it.
- An audit line for the operator commands. The audit line's `action` is a
  closed pair and its members are shaped for signed requests. The operator
  runs these commands on the host and the gate's evidence record carries
  them. If the home wants a journal record of trust changes, that is a later
  request.
- Clearing a service's node. The issue gives `service set`; rotation sets a
  new DID.
- Entitlement by delegate, admitting repositories WeForge does not hold, and
  a second service name. The home's design defers each.
- The release itself. A weforge release carries the change once merged, by
  the release procedure in `docs/release.md`; this design ends at the merged
  patch and the report to the home.

## Anti-goals

- A member added to the status reply, or any edit to a fixture already on
  `main`. `cargo xtask check-versions` fails either.
- A program that migrates the ledger on its own, in `serve`, `work` or the
  first entitlement command. The home's decision 9 declined it because a
  rolled-back deploy would leave a migrated ledger under a binary that
  refuses it.
- A repository listing its own trusted CI keys.

## Constraints

- The registry API evolves within `/registry/v1` only by added endpoints,
  added optional members and added error codes. The new endpoint is marked
  added; its reply's members are its own baseline.
- The ledger is opened strictly: exact version, exact table set, exact
  column layouts. Version 2 extends that validation, it does not loosen it.
- SQLite enforces foreign keys only on a connection that has turned them on,
  outside a transaction.
- Operator commands do not authenticate their caller; the operator does.
- No native test is needed: nothing here runs `rad` or touches the profile.
- Tests and checks run with `CARGO_BUILD_JOBS=2` and a build directory
  outside the worktree quota.

## Approaches

Three were considered.

1. **Mirror add and remove, enforce in code.** New library operations in
   short `BEGIN IMMEDIATE` transactions; the two transactions that delete a
   repository row, remove and reject, also delete its entitlements; the
   schema is exactly the issue's literal. Rejected: the rule would live in
   each transaction that deletes a repository row, and a third such
   transaction could forget it.
2. **Enforce in the schema.** `entitlements.rid` references
   `repositories(rid)` with `ON DELETE CASCADE`, so an entitlement for an
   absent repository cannot be inserted and removal drops entitlements,
   whatever path deletes the row. Chosen. Its costs are small and concrete:
   one pragma on every connection, one more validation query on open, and
   one error mapping.
3. **Entitlements as pending work** through the reconciler. Dropped: there
   is no native effect to carry out.

Within the chosen approach, the service row could be seeded by migration or
written only by `service set`. The latter is chosen: the closed service name
is the authority for which services exist, the row holds only a node once
one is set, and the endpoint reads an absent row as a null node.

The migration-window refusal was settled as a new retryable code rather than
`unsupported-schema`, which stays non-retryable for a ledger newer than the
program. A ledger awaiting an operator's migration is the condition the
retryable classification exists for: the same request succeeds later with no
change by the caller. Learning API Styles (`learningapistyles.epub`, sha256
6ecc3f5c…, `OEBPS/ch02.html#chapter-api-design-patterns-request-retry`,
"Request Retry", read in full) states the rule: a failure on the API side is
retried later, once the issue is likely resolved. Building Microservices
(`buildingmicroservices2ndedition.epub`, sha256 b5de62e5…,
`OEBPS/ch05.html#emulate-endpoints`, "Emulate the Old Interface", read in
full) describes expand and contract as the way to phase a breaking change
without a window; the home's decision 9 considered and declined it, and this
design does not reopen that. Building Evolutionary Architectures
(`buildingevolutionaryarchitectures2ndedition.epub`, sha256 c5ff5ad9…,
`OEBPS/ch06.html#idm45887149046016`, "Evolving Schemas", read in full)
treats migrations as versioned with the code and immutable once applied,
which the idempotent `migrate` follows.

## The ledger

Version 2 is exactly version 1 plus:

```sql
CREATE TABLE entitlements (
  rid         TEXT NOT NULL REFERENCES repositories(rid) ON DELETE CASCADE,
  service     TEXT NOT NULL,
  granted_at  TEXT NOT NULL,
  PRIMARY KEY (rid, service)
);

CREATE TABLE services (
  service  TEXT NOT NULL PRIMARY KEY,
  node     TEXT NOT NULL
);
```

`PRAGMA user_version = 2`. The issue states the tables without `NOT NULL` or
the reference, and `node` as nullable; the fuller definition is this
design's refinement, reported to the home with the release. SQLite lets a
`TEXT PRIMARY KEY` hold NULL unless the column says otherwise, and a
nullable `node` would give an unset node two representations.

- `service` is a closed value space whose only value is `ci`. The library
  holds it as an enum; a stored value outside it is `corrupt-state` when a
  row is selected, as a malformed RID is.
- `node` is the serving node's DID, `did:key:` followed by a canonical NID.
  The `ci` row exists only once `service set` has written it; an absent row
  is the unset node, and the only representation of it.
- `granted_at` is a `Timestamp`, as the other times are. A selected row's
  `service`, `node` and `granted_at` are validated when it is read, as RIDs,
  NIDs and times are today, and a malformed value is `corrupt-state`.
- Every connection the ledger opens runs `PRAGMA foreign_keys = ON` before
  any transaction, beside the busy timeout it already sets, and reads the
  pragma back to confirm it took. Removal and rejection then drop a
  repository's entitlements by the cascade, in the transaction that deletes
  the row; the library adds no delete of its own.
- `Registry::open` creates version 2 in an empty database. Validation on
  open runs its reads inside one transaction, so a `migrate` that commits
  while `serve` is opening the ledger cannot be seen half-way, as version 1
  with version 2's tables. For every constructor it accepts exactly: version 2 with the four
  tables and their exact column layouts and the foreign key on
  `entitlements`, read through `PRAGMA foreign_key_list`. Version 1 with the
  exact version-1 layout is `migration-pending`. Any other version is
  `unsupported-schema`; a known version with another layout is
  `corrupt-state`.

## Migration

`registry --ledger PATH --rad-home PROFILE migrate` takes the reconcile lock
first, as `import` does, and fails with retryable `lock-failed` while a
reconciler holds it, so no settlement interleaves with it. It then opens the
ledger without the version check, validates the version-1 layout exactly,
and in one `BEGIN IMMEDIATE` transaction creates the two tables and sets
the version. On a
version-2 ledger it validates and reports success without change. Any other
state is the open error. It never creates a ledger.

Envelope: `command` (`migrate`), `ok`, `rid` (null), `version`, `migrated`,
`error`. `version` is the ledger's version after the command, null on
failure; `migrated` is whether this call moved it. Exit 0, 1 or 2 by the
closed-error table.

Between the seed's deploy and the migration, every command and both
services open the version-1 ledger and get `migration-pending`. `work`
opens the ledger before it touches the reconcile lock, so it is refused
before the lock file exists and never holds the lock against `migrate`; it
exits 1 with its envelope and its unit restarts it, and it runs once the
ledger is migrated. The example worker unit restarts after 60 seconds,
which never trips systemd's start limit; the report to the home says the
seed's unit must keep an interval that does not. `serve` checks the ledger before it listens and today exits 1 on
any error. A ledger awaiting migration is the one error it starts through:
it writes `registry-listening` and serves, so the discovery document and
challenges answer as before, and every request that opens the ledger, add,
remove, status and the new endpoint, gets `503 migration-pending` until the
operator migrates. Every other ledger error still stops it before it
listens. This is what the home's decision 9 describes, the registry
answering add and remove with a retryable refusal for about a minute, and
the API contract's Service section states the exception. `docs/registry.md`
describes the order: install, restart the services, migrate, confirm.

## The library

New operations on `Registry`, each a short `BEGIN IMMEDIATE` transaction
without the reconcile lock, since none touches native state:

- `entitle(rid, service, cancellation)` returns `Entitled`: `Granted` when it
  inserted the row, `AlreadyEntitled` when one existed. It checks for the
  `repositories` row and inserts in the same `BEGIN IMMEDIATE` transaction,
  so no remove or rejection can delete the row between the two; a RID
  without one is refused with `unregistered`. The foreign key is the backstop
  for every other writer, and cannot fail here, so a constraint failure is
  an ordinary ledger error. A pending registration has a row and may be
  entitled.
- `revoke(rid, service, cancellation)` returns `Revoked`: `Revoked` when it
  deleted the row, `NotEntitled` otherwise, including for a RID the registry
  does not hold. Nothing to revoke is not an error, as a remove of an
  unregistered RID is not.
- `set_service_node(service, node, cancellation)` reads the current row and
  upserts in one transaction, and returns whether the stored node changed;
  SQLite counts an upsert that stores the same value as a change, so the
  flag comes from the read, not the change count.
- `service(service)` returns `ServiceStatus`: the node, or null when no row
  exists, and the entitled RIDs whose registration is complete, the set
  `registered()` gives joined with `entitlements`, sorted as `registered()`
  sorts them, through a read-only connection, so `serve` reads it as it
  reads status. An entitlement granted while the registration is pending
  appears once the seed verifies it, and a rejection cascades it away
  unseen; the public answer never names a repository the seed does not
  hold. This refines the issue's "entitled repositories" and is reported to
  the home.
- `migrate(cancellation)` on a registry opened by a new `open_for_migrate`,
  which locks first and skips the version check, as described above.
- `Service` is the closed enum, with `FromStr` refusing any other name as
  `invalid-service`. `NodeDid` holds `did:key:` plus a canonical NID through
  `FromStr`, refusing anything else as `invalid-nid`, and prints as stored.
  It wraps `Nid`; `seed-radicle` re-exports no DID type, and the rule is the
  same canonical check `parse_nid` makes.

## The CLI

```text
registry --ledger PATH --rad-home PROFILE [--rad RAD] entitle RID SERVICE
registry --ledger PATH --rad-home PROFILE [--rad RAD] revoke RID SERVICE
registry --ledger PATH --rad-home PROFILE [--rad RAD] service set SERVICE --node DID
registry --ledger PATH --rad-home PROFILE migrate
```

Global options stay as they are; the profile is explicit even where a
command does not read it, as `import` already has it. The three operator
commands validate RID, service name and DID before opening the ledger, and
are commands in the conventions' sense: one compact JSON envelope on stdout,
exit 0, 1 or 2, SIGINT and SIGTERM as the other commands.

Envelopes, with command-specific members present at neutral values on
failure:

- Entitle: `command` (`entitle`), `ok`, `rid`, `service`, `entitled`,
  `error`. `entitled` is whether this call recorded the entitlement.
- Revoke: `command` (`revoke`), `ok`, `rid`, `service`, `revoked`, `error`.
- Service set: `command` (`service-set`), `ok`, `rid` (null), `service`,
  `node`, `set`, `error`. `set` is whether the stored node changed.
- Migrate: as above.

A parse failure uses the envelope of the command named, with null `rid`,
`service` and `node`, as the existing rule for the command word provides; a
command line whose command word is `service`, with or without `set`, uses
the `service-set` envelope. On any failure the flag, `entitled`, `revoked`,
`set` or `migrated`, is false; `rid`, `service` and `node` are echoed when
they parsed and null when they did not, as `add` and `remove` echo `rid`.

New closed errors, added to the registry contract's table:

| Code | Exit | Retryable | Meaning |
| --- | ---: | :---: | --- |
| `invalid-service` | 2 | no | The service name is not one the registry knows. |
| `unregistered` | 1 | no | The registry holds nothing for the repository, so it cannot be entitled. |
| `migration-pending` | 1 | yes | The ledger is an older version this program supports only after `migrate`. |

`invalid-nid` covers a `--node` that is not a `did:key` of a canonical NID;
its row in the table says so.

## The HTTP endpoint

`GET /registry/v1/services/{service}`, unsigned, marked added in the
endpoint table. For `ci` it answers `200` with exactly:

```json
{"service":"ci","node":"did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","repositories":["rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr"]}
```

`node` is a string or null and always present; `repositories` lists the
entitled RIDs whose registration is complete, in RID order, and is empty
when there is none. RID order is the order `registered()` already uses,
the `Rid` type's own ordering, by the identifier's bytes; the contract says
so, since the text order of canonical RIDs differs from it when two RIDs
encode to different lengths. The example's two RIDs are the fixture's; they
are equal in length, so both orders agree. These three members are the
endpoint's baseline. A `{service}` that is not a known
service name is `404 invalid-request`, as any other unknown path is. A
non-empty query is `invalid-request`, any other method `405`, and the
response carries `Cache-Control: no-store`, as status does. The handler
shares status's concurrency slots and `busy` answer, since it is the same
kind of read, and opens the ledger per request with `open_existing`.

The `weforge-registry-api` crate gains `CI` (`"ci"`), `service_path(service)`,
a `NodeDid` newtype over `NodeId` that reads and writes `did:key:` plus a
canonical NID and refuses anything else, as `canonical_nid` does for NIDs,
since the crate depends on `radicle-core` alone, which has no DID type, and
the `Service` reply type with `node` as a nullable `NodeDid` and
`repositories` as RIDs, so a client validates the node at the boundary as
it validates RIDs. Two fixtures under `tests/v1/`: `service-ci.json`, the
example above, and `service-ci-unset.json`, with a null node and no
repositories. `tests/v1.rs` reads both, holds the
server's and client's types to them, and lists the endpoint among the
added ones so `a_server_sends_the_baseline_and_only_declared_additions`
accounts for it. `reply.rs`'s member-order test covers the new reply.

## Contracts and documentation

- `contracts/registry.md`: the library API gains the operations and types;
  the CLI grammar gains the four commands; the Ledger section states
  version 2, the foreign-key pragma, the validation rule for each version
  and the migration; new sections for entitlements and services and for
  migration; the result envelopes and the closed-error table gain their
  rows.
- `contracts/registry-api.md`: the endpoint in the table, marked added; its
  section; the error table's `503` row names `migration-pending` among the
  retryable registry codes; the Service section's startup rule gains the
  exception for a ledger awaiting migration; the evolution section marks the endpoint added
  and records that its reply's members are its baseline; the test table
  gains the fixtures.
- `docs/registry.md`: a section "Entitle repositories to a service" after
  "Add and remove repositories", with the three commands and what the CI
  guest does with the answer; the Upgrade section gains the migration step,
  the order and the minute of `migration-pending`; "Back up and restore"
  notes that the backup carries entitlements and the service node.
- `CHANGELOG.md`, under 0.2.0: the ledger version, the commands, the
  endpoint and the code.
- The workspace README's package table, if it describes the registry's
  commands.

## Tests

In `registry-core`: open creates version 2 and accepts only its exact
schema, including the foreign key; a version-1 ledger is `migration-pending`
from every constructor but migration's; `migrate` moves version 1 to 2 in
one transaction, is a no-op on version 2, and refuses a version-1 ledger
with a wrong layout and any other version; foreign keys are on for every
connection; entitle refuses an unregistered RID and accepts a pending one;
a repository's removal and its rejection drop its entitlements; revoke and
repeated entitle report their change flags; `service set` of the stored
node reports `set: false`; `service` orders RIDs, lists only complete
registrations and reads an absent row as null; a malformed stored node,
service or time is `corrupt-state`; validation on open reads under one
transaction; the service and DID parsers accept only their forms.

In `registry`: CLI tests for the four commands' envelopes, exit statuses and
parse failures; HTTP tests for the exact reply, RID order, null node, 404
for an unknown service, 405, query refusal, `Cache-Control`, `busy`, and
`503 migration-pending` on a version-1 ledger, at the router and from a
started service; `serve` starts on a version-1 ledger and stops on every
other ledger error; the conformance test, if the commands need listing
there.

In `registry-api`: the fixtures, the reply's member order and the added
endpoint's declaration.

`cargo xtask check-versions` passes: no fixture on `main` changes.

## Delivery

One patch on this repository, branch and worktree named `weforge-ci`, that
resolves issue ad5fb8f. After merge, the release procedure makes the release
that carries it, and the report to the home names the release, the schema
refinements, that the endpoint lists only complete registrations, and the
worker unit's restart interval. The home's gate then deploys, migrates and sets the node
and entitlements; no host action comes from this repository.

## Left to the builder

- Exact SQL for migration and validation, and where the version-aware
  validation lives.
- Names of the result enums and the shape of `ServiceStatus`, within the
  contract's description.
- Whether `service` is a clap subcommand with `set` beneath it or a flat
  `service-set`; the command line the contract states is `service set`.
- Test fixture helpers for a version-1 ledger.
