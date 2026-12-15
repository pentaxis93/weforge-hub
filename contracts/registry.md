# Registry contract

The `registry-core` library and the `registry` program own the record of
which repositories belong to WeForge: the registry. The SQLite ledger is
authoritative. The seed's native seeding policies and repository storage are
effects derived only from the ledger; they are never consulted to decide which
repositories are registered.

The library is a local operation boundary. For add and remove, its caller
authenticates a signed request and supplies the signer's canonical NID.
Neither the library nor the CLI verifies SSH signatures, challenges,
certificates, or HTTP requests.
Treating the signer NID as authenticated is a caller precondition, not a claim
made by this interface. The program's `serve` command is the public interface
that authenticates delegates, as the [registry API contract](registry-api.md)
defines.

## Rust library API

[`registry-core`](../crates/registry-core/src/lib.rs) exposes typed operations;
the CLI owns JSON envelopes, journaling, and exit statuses.

- `Registry::open` opens the version-2 ledger, initializing an empty database.
  `Registry::open_existing` opens an existing ledger through a read-only
  connection and preserves the stored ledger and its schema; a missing file
  is `ledger-failed`. The CLI's status uses it, `work` uses it to refuse a
  missing ledger, and `registry serve` opens the ledger with it for every add,
  remove, status, and service request. A registry opened this way still writes:
  add and remove use their own short transactions. `open_for_reconcile`
  acquires the reconcile lock before opening the ledger and returns
  `Ok(None)` when the lock is held. `open_for_import` also locks first, but
  contention is `lock-failed`. A version-1 ledger with its exact layout is
  `migration-pending` from these constructors once the lock, if any, is
  acquired. `open_for_migrate` opens an existing ledger without the version
  check, for `migrate(cancellation)`, and never creates the ledger or its
  lock file: a missing ledger is `ledger-failed`, an exact version 1 is
  opened under the lock (`lock-failed` when held), version 2 needs no lock,
  and any other layout is the open error. `migrate` returns whether the call
  moved the ledger to version 2.
- `parse_rid` accepts only the canonical `rad:z…` RID and `parse_nid` only the
  canonical `z6Mk…` NID. Every other string, including the bare multibase RID
  and `did:key:` NID that Radicle's own parsers accept, is `invalid-rid` or
  `invalid-nid`.
- `Service` is a closed enum with the single name `ci`; `FromStr` refuses
  every other name as `invalid-service`. `NodeDid` holds `did:key:` followed
  by a canonical NID, refuses any other form as `invalid-nid`, and prints
  the DID as stored.
- `entitle(rid, service, cancellation)` returns `Entitled`: `Granted` when
  the call inserted the entitlement, or `AlreadyEntitled` when it existed.
  A RID without a `repositories` row is `unregistered`; a pending
  registration may be entitled.
- `revoke(rid, service, cancellation)` returns `Revoked`: `Revoked` when it
  deleted an entitlement, or `NotEntitled` when none existed, including
  for a RID the registry does not hold.
- `set_service_node(service, node, cancellation)` returns whether the stored
  node changed. `service(service)` returns `ServiceStatus`: the node or
  null, and the entitled RIDs whose registration is complete, in RID order,
  through a read-only connection.
- `Registration` is the state of a repository's registration, and the only
  place the library decides it. `Unregistered`: the registry holds nothing for
  the repository. `Pending`: an add awaits verification; it carries the
  requester, when the add was requested and when the repository was added.
  `Registered`: it carries when the repository was added and, while restore
  or re-seed work is due, when that work was requested. `Deregistering`: the
  registration has ended and the seed has not finished removing the
  repository; it carries when the work that ended it was requested and a
  `DeregistrationCause`, `Removed` when a delegate removed the repository or
  `Rejected` when its add was rejected. `is_registered()` is true for
  `Registered` alone. Its times are `Timestamp` values.
- `Timestamp` is a UTC instant with one-second precision. It prints as
  `YYYY-MM-DDTHH:MM:SSZ`, the form the ledger stores, and parses only that
  form: any other text, including text that names the same instant another
  way, is `corrupt-state`. `Timestamp::now()` is the current time truncated to
  the second.
- `registered()` returns the registered repositories in RID order: those
  whose `Registration` is registered. It reads through a read-only
  connection, so it works on a ledger opened with `open_existing` from a
  read-only directory.
- The free function `registered(ledger)` opens the ledger with
  `open_existing` and returns `registered()`, so a missing ledger is
  `ledger-failed` and is never created. Usage statistics read the registry
  through it.
- `add(rid, signer, cancellation)` returns `Added`: `Requested` when the call
  recorded a new registration, `AlreadyPending` when this signer's
  registration already awaits verification, or `AlreadyRegistered`.
  `remove(rid, signer, node, cancellation)` returns `Removed`: `Deregistering`
  when the call ended the registration, or `NotRegistered` when the
  repository was unregistered or already deregistering. Only `Requested` and
  `Deregistering` change the ledger. Both perform only the named ledger
  operation; the caller decides when to reconcile.
- `status(rid, profile, public_url, cancellation)` returns `Status`:
  the repository's `Registration`, optional `SeedingStatus`,
  `DelegateStatus` entries with branch tips, and an optional public URL.
  `SeedingStatus` holds a `NativePolicy` (`Allow` or `Block`) and a
  `NativeScope` (`All` or `Followed`). Each enum serializes to the lowercase
  string used in the status envelope below. `Host` holds a lowercase
  hostname and `ExplorerUrl` an Explorer origin, each through `FromStr`; a
  host with capitals is `invalid-host`, because the registry signs the public
  host byte for byte. `PublicUrl::new(host, explorer)` pairs a public host
  with an optional Explorer and builds the status URL.
- `Timeout` is the time the seed may spend on one piece of pending work.
  `Timeout::from_secs(seconds)` refuses zero as `invalid-option`.
  Reconcile, restore and work take a `Timeout`, so each gets a positive
  budget. `Timeout::DEFAULT` supplies the default budget.
- `reconcile(node, timeout, cancellation)` and
  `restore(node, timeout, cancellation)` return `ReconcileReport`, containing
  `busy`, per-RID `Outcome` values, and `Totals`. Each outcome has an `Action`,
  a `ResultKind`, and an optional `Error`. A request's retryable failure is
  report data; a stopping failure is `Err`. When a storage-deletion or ledger
  failure stops the run after it selected its pending work, the error is
  `Error::Stopped { error, report }`: `error` is the stopping failure, whose
  code, message, and retryability the wrapper reports, and `report` holds the
  outcomes produced before the stop, with totals over every selected request.
  A failure before pending work is selected, and interruption, is the plain
  error.
- `work(node, options, cancellation, observe)` holds the reconcile lock and
  processes pending work one request at a time until cancelled, handling each
  as `reconcile` does and passing its `Outcome` to `observe`. A request whose
  outcome is pending cools down and is not selected again for
  `options.retry_after`; a newer request for the same repository is new work.
  Among the requests not cooling down, `work` first takes those this run has
  not attempted, oldest `requested_at` first with ties broken by the order
  they were recorded (SQLite `rowid`), and then the one whose last attempt in
  this run started longest ago. When none is ready it looks again after
  `options.idle`. `WorkOptions::new(timeout)` supplies
  the default idle interval and retry delay. Cancellation, including when it
  interrupts a request, returns `Ok(())` and leaves that request pending.
  A reconcile lock held elsewhere is `lock-failed`, and a ledger or storage failure that would
  stop `reconcile` is returned as the plain error, without a report.
- `import(profile, cancellation)` returns `Imported`, with sorted `imported`,
  `skipped`, and `pending` RID lists.
- `Error` carries a message for each closed contract error.
  `Error::code()` returns `ErrorCode`; `Error::retryable()` reports whether
  retry is appropriate. The library does not assign process exit statuses.

Operations take a `CancellationToken` from `seed-radicle`. Cancellation
is checked between steps and terminates a running native child, returning
`Error::Interrupted`. `CancellationToken::from_flag` lets a signal handler set
the token's flag directly. The same crate supplies the `Rid` and `Nid` types
and `Profile::open(home, rad_bin)` for an explicit profile and action
executable. Neither path needs to exist when the profile is opened; a read or
action that needs a missing one reports it. `Profile::require_home()` refuses
a home that is missing or is not a directory as `Error::NoHome`; status,
`serve` and the observatory call it first, so a mistyped profile path is never
read as an empty profile. An action whose `rad` cannot be started is
`radicle-command-failed` in the request's outcome. `Profile`'s storage checks
report shallow, promisor, and alternate object storage as
`Error::ExternalObjects`, distinct from `Error::UnsafeStorage`.
`Identities` is the registry's trait for reading a repository's identity.
`Node` extends it with policy, seeding, fetch, unseeding, and storage
deletion. `Profile` implements both. Remove accepts an `Identities`, so no
remove can change the node; reconcile, restore, and work accept a `Node`,
while status and import read through a `Profile`.

## CLI

Every path is resolved from the caller's working directory. `--rad` may be a
bare PATH name and defaults to `rad`. Every profile and ledger is explicit;
neither `RAD_HOME` nor an implicit ledger path is accepted as configuration.

```text
registry --ledger PATH --rad-home PROFILE [--rad RAD] add RID --signer NID [--no-reconcile]
registry --ledger PATH --rad-home PROFILE [--rad RAD] remove RID --signer NID [--no-reconcile]
registry --ledger PATH --rad-home PROFILE [--rad RAD] status RID [--public-host HOST [--explorer-url URL]]
registry --ledger PATH --rad-home PROFILE [--rad RAD] reconcile|restore|work [--timeout SECONDS]
registry --ledger PATH --rad-home PROFILE import
registry --ledger PATH --rad-home PROFILE [--rad RAD] entitle RID SERVICE
registry --ledger PATH --rad-home PROFILE [--rad RAD] revoke RID SERVICE
registry --ledger PATH --rad-home PROFILE [--rad RAD] service set SERVICE --node DID
registry --ledger PATH --rad-home PROFILE migrate
registry --ledger PATH --rad-home PROFILE serve --listen ADDR --public-host HOST [--explorer-url URL]
```

`serve` runs the registry's HTTP interface, which the
[registry API contract](registry-api.md#service) defines. It never runs `rad`
and does not read `--rad`. Everything below about stdout envelopes, journal
lines, exit statuses and signals applies to the other commands; `serve`'s own
are in that contract.

`add` and `remove` run reconciliation in-process after committing unless
`--no-reconcile` is present. Their CLI result remains an add or remove envelope
and includes the reconciler result in `reconcile`. `--no-reconcile` makes that
member null. If in-process reconciliation has a stopping failure, the outer
command is `ok: false` with the same error while retaining the already
committed `added` or `removed` fact. Its journal records that error. An add's
`registered` reports the registration after the command: true when its
in-process reconciliation verified the add, including a run that then stopped,
and otherwise the library's value.

Each command writes exactly one compact JSON object followed by one newline to
stdout, except `work`, whose output is described under [Work](#work).
Diagnostics go to stderr. Exit status is 0 for success (including a busy
reconciler and work left for retry), 1 for an operational, native, ledger, or
storage failure, and 2 for invalid input. The
[program conventions](conventions.md) give what the program shares with the
others. `add`, `remove`, `status`, `import`, `reconcile`, `restore`,
`entitle`, `revoke`, `service set` and `migrate` are commands in their sense,
and `work` and `serve` are services.

SIGINT and SIGTERM interrupt a command alike. It cancels the current step,
kills its child process group, writes its envelope with the `interrupted`
error and is then ended by that signal, within the conventions' five-second
budget: it does not exit with 130. An envelope that cannot be written makes
a command that would have exited 0 write `registry: cannot write the result:
<reason>` to stderr and exit 1; the work it did stays done. `work` instead
exits 0 when SIGINT or SIGTERM stops it.

`--help` or `-h`, before or after the command name, prints usage to stdout and
exits 0 without a JSON envelope or journal line, and without requiring the
other options. `--version` before the command name writes the
[version line](conventions.md#the-version-line) to stdout and exits 0, also
without a JSON envelope or journal line and without requiring the other
options. There is no `help` command, and `--version` after a command name is
not an option; like every other parse failure, they are `invalid-option` with
exit 2. A parse failure uses the envelope of the command named in the
arguments, with a null `rid`, or the reconcile envelope when no command is
recognizable. The command named is the first command word that is neither an
option nor the value of an option that takes one, so a ledger file called
`add` does not turn a malformed `status` into an add. A command line that
names `serve` instead writes a plain `error: ` message to stderr and exits 2,
without an envelope.

## Ledger

The operator supplies one SQLite path outside the Radicle profile. Version 2
contains exactly these four tables; version 1 contains the first two:

```sql
CREATE TABLE repositories (
  rid       TEXT PRIMARY KEY,
  added_at  TEXT NOT NULL
);

CREATE TABLE pending (
  rid           TEXT PRIMARY KEY,
  requested_by  TEXT,
  requested_at  TEXT NOT NULL
);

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

The schema version is `PRAGMA user_version = 2`. Opening an empty database
creates version 2. Every connection runs `PRAGMA foreign_keys = ON` before
any transaction and reads it back to confirm enforcement. Removal and
rejection drop entitlements through the foreign key's `ON DELETE CASCADE`
in the transaction that deletes the repository row.

Validation on open runs its reads inside one transaction and accepts exactly
version 2 with the four tables, their exact column layouts and the foreign
key read through `PRAGMA foreign_key_list(entitlements)`. Version 1 with its
exact two-table layout is `migration-pending`; any other version is
`unsupported-schema`, and a known version with another layout is
`corrupt-state`. Row validation happens when an operation selects or affects
a row: malformed RIDs, NIDs and timestamps are `corrupt-state`. Reconcile
validates only its selected pending rows and their joined repository rows,
so an empty reconcile does not read unrelated repository rows. Status,
remove, import, and restore likewise validate the rows they select or affect.
SQLite uses rollback journaling, `synchronous=FULL`, parameterized queries,
and a bounded busy wait. No transaction remains open over a native or Git
command. Add, remove, entitle, revoke, service-node
changes and restore marking use short `BEGIN IMMEDIATE` transactions without
taking the reconciliation lock; `reconcile`, `work`, `import` and the
migration of a version-1 ledger hold that lock (see below). The reconciler settles only the exact pending
generation it observed: it deletes with `rid`, `requested_by IS`, and
`requested_at` all matching. A changed row remains for the next run and
produces retryable `superseded` pending work. If a same-signer
re-add would otherwise reproduce the same tuple within one-second timestamp
precision, its `requested_at` advances by one second to remain a distinct
generation.

Times are UTC strings in `YYYY-MM-DDTHH:MM:SSZ` form, and a stored time in any
other form is malformed. `repositories` holds every repository with a
registration, pending or complete. A `pending` row is the sole authority for the
reconciler to mutate the corresponding native policy or storage. `requested_by`
is the NID of an unverified add; null means that authorization was already
established or is not required for the pending effect.

## Add and remove

RID and NID values use canonical Radicle encodings. `add` validates both
before opening the ledger. For a RID without a `repositories` row it inserts
`repositories(rid, now)` and upserts `pending(rid, signer_nid, now)` in one
transaction; for any other RID it changes nothing, and never creates or
changes pending work. `added` reports whether this call recorded the
registration, and `registered` whether the registration is complete after
it:

| Before the add | `registered` | `added` |
| --- | --- | --- |
| no `repositories` row | false | true |
| complete registration, with or without restore or re-seed work pending | true | false |
| this signer's registration pending verification | false | false |

While a RID's pending work is an unverified add by a different signer, `add`
fails with retryable `unverified-add` and changes nothing. Reconciliation
verifies only the signer recorded in that request and rejects the registration
if that signer is not a delegate, so accepting the second add as a no-op
would lose it. The caller retries once the pending add has settled.

`remove` validates both inputs and reads the ledger first. A RID without a
`repositories` row is an idempotent success, reports `registered: false`
and `removed: false`, and makes no native call. A RID with a pending
unverified add fails `unverified-add`; a RID with any other pending work
fails `reconciliation-pending`. Both are retryable and leave all state
unchanged.

For a registered RID, remove reads the identity document recorded by the node
at `refs/rad/id` in the selected profile's safely checked repository, through
the `radicle` crate. Its delegates are canonical NIDs. Inspection failure is
retryable `inspection-unavailable`. If the signer is absent, `not-delegate` is
non-retryable. If present, one transaction deletes the repository and upserts
`pending(rid, NULL, now)`. Success reports `registered: false` and
`removed: true`.

The library reads the identity selected by the node; it never computes a new
canonical identity head. This read preserves the observable delegate and
visibility checks. Authorization depends on the node's native fetch having
established that identity, not on a caller-supplied identity document.

The CLI writes exactly one additional compact JSON line to stderr for every add
or remove request, including one the parser rejects after recognizing the
command. It is the registry's audit line, as the
[registry API contract](registry-api.md#audit-line) defines it, with `via`
`cli` and `client` and `user_agent` null; a parser rejection has null `rid` and
`signer_nid`. This is the operation's audit record and contains no signature
claim.

## Entitlements and services

`entitle` and `revoke` validate the RID and service before opening an existing
ledger; `service set` validates the service and node DID before doing so.
These operator commands rely on the caller's authorization and write only
the ledger, with no audit line or native effect.

Entitle checks for the repository row and inserts the entitlement in one
`BEGIN IMMEDIATE` transaction. A registration pending verification may be
entitled; a RID without a repository row fails with `unregistered`. Repeating
an entitlement preserves its `granted_at` time and reports no change. Revoke
reports whether it deleted an entitlement; absence succeeds without change,
including for a RID the registry does not hold.

`service set` reads the current node and upserts it in one transaction. It
reports whether the stored node changed, so setting the same DID again
succeeds without change. An absent service row represents an unset node;
setting another DID rotates the node. `ci` is the only service name.

The service read returns the node or null and the entitled repositories whose
registration is complete. It sorts RIDs by the `Rid` type's ordering, by the
identifier's bytes; text order can differ when encodings have different
lengths. Selected `granted_at`, `service` and `node` values are validated;
a malformed value is `corrupt-state`.

## Reconciliation and restore

`reconcile` takes a non-blocking exclusive `flock` on `<ledger>.lock`. If held,
it returns a successful busy result and performs no ledger, native, or storage
work. Otherwise it retains the file lock for the whole run, reads pending work
in RID order, and handles each independently without holding a ledger
transaction over external work. The lock enforces one reconciler instance; it
does not exclude ledger writers. The operator-provisioned ledger parent must
already exist. Neither opening the ledger nor opening its lock creates parent
directories.

For pending work whose RID has a `repositories` row and whose `requested_by`
is set, it runs:

```text
rad seed --scope all --no-fetch RID
rad sync --fetch --seed <requester> --replicas 1 --timeout <remaining>s RID
```

The fetch prefers the requester's node and is complete once that one copy
has arrived: verification reads the copy the requester offers, and waiting
for Radicle's default of three replicas made a slow or unreachable third
peer consume the whole budget.

After the fetch, it reads the node's own `refs/rad/id` identity document through
`radicle` to obtain delegates and visibility. Replacing command-based reads
with library reads does not change the observable acceptance rule or order.

The configured timeout is a fresh monotonic budget for each pending request.
The reconciler caps the time for each `rad seed` and `rad unseed` call within
that budget. The sync timeout is a positive integral number of seconds
within the request's remaining budget. A run may therefore take up to the
number of selected requests times the configured timeout. Sync exit zero is not evidence of a
usable copy:
only successful identity inspection establishes usability. The identity read
first applies the [storage checks](#storage-checks). Any
failed read, including a refusal because the repository's storage is shallow,
uses alternates, `commondir`, grafts, or promisor storage, or contains symlinks
or escaping paths, is retryable `identity-inspection-failed` for that request.
It stays pending and later requests still run; if the condition persists, the
request expires after seven days and is rejected, which unseeds it and deletes
its storage. A usable copy is accepted only when its delegates contain the
requester NID and visibility is exactly `public`. Acceptance removes only the
request it observed. Failed verification first checks that the request is
still the one it observed and deletes the `repositories` row in the same
transaction; a mismatch skips rejection. It then runs `rad unseed RID`, safely
deletes local storage, and removes the request if it is still the one
observed. An unverified request at least seven days old takes the same
failed-verification path without another fetch.

For pending work whose RID has a `repositories` row and whose `requested_by`
is null, reconcile establishes allow/all, attempts the same fetch, and removes
the request, if it is still the one observed, once policy application succeeds
even if fetch is incomplete; native replication may finish later. For pending
work whose RID has no `repositories` row it runs `rad unseed RID`, safely
deletes storage, and removes the request, if it is still the one observed,
only after both effects are complete. Any settlement mismatch is retryable
`superseded`; the newer request is untouched for the next run.

Storage deletion targets only `PROFILE/storage/<RID without rad:>`, after
unseeding. The resolved profile must contain a non-symlink `storage` directory;
the RID path must be a literal child and must not be a symlink. A missing RID
directory already satisfies deletion. Deletion that refuses an unsafe path,
finds the storage parent changed during deletion, or cannot remove the
directory stops the run with `unsafe-storage` or `storage-failed`. If the RID
directory exists again immediately after deletion, the request remains pending
with `storage-failed` so a later run repeats the removal.

Native failures, including a failed identity read, leave that request pending
and appear in its outcome, but do not make the overall result fail or stop
later requests. Overall `ok` is false only when the lock file, the ledger, or
storage deletion prevents the run from safely continuing, or when it is
interrupted. Every step is repeatable, and pending work is removed only after
its required effect is complete.

`restore` first inserts `pending(rid, NULL, now)` for every registered RID
without pending work, in one transaction, then invokes reconciliation.
Existing pending requests are preserved. Thus the ledger alone can restore a
lost node.

## Work

`work` is the seed's long-running reconciler. It never creates a ledger: a
ledger file that does not exist is refused with `ledger-failed` before the lock
file is created. It then waits, checking for cancellation, while another
process holds `<ledger>.lock`, and holds the lock from then until it exits.
It processes pending work as the library's `work` describes, giving each
request a fresh `--timeout` budget, using the default when the option is
omitted. A request left pending by a failure
becomes eligible again after its retry delay, and an unverified add still
expires after seven days. Requests not yet attempted are taken before any
retry, and requests that keep failing take turns, least recently attempted
first. New requests are still taken before retries when an attempt takes
longer than its retry delay. The attempt history and cool-downs live in the
process's memory and start empty after a restart.

For each processed request, `work` writes one compact outcome object,
`{rid, action, result, error}` as in the reconcile envelope, followed by a
newline to stdout. SIGINT or SIGTERM cancels the current step, kills its child
process group, and exits 0 without further output; an interrupted request
stays pending. A failure that stops `work`, including a missing ledger, writes
one reconcile-shaped envelope with `command` `work` and exits 1, or 2 for
`invalid-option`. A signal does not hide that failure: `work` exits 1 with its
envelope when it had already failed as the signal arrived, and when the step
the signal found it in then fails. When an outcome line or that envelope
cannot be written to stdout, `work` stops, writes
`{"event":"work-failed","error":"<reason>"}` to stderr and exits 1.

## Status and import

`status` never mutates the ledger, native policy, or storage. A profile home
that is not a directory fails the command with `radicle-command-failed`, so a
mistyped profile path is never reported as an unseeded repository.

It reports `registered`, `added_at`, and pending state. `registered` is true
exactly when the RID has a `repositories` row and no pending work with a
requester; `added_at` is present exactly when a `repositories` row exists;
`unverified` is true exactly when the pending work has a requester. Every
ledger state maps to one combination:

| Ledger state | `registered` | `pending` | `added_at` |
| --- | --- | --- | --- |
| complete registration | true | null | set |
| registration pending verification | false | `unverified: true` | set |
| rejection being cleaned up | false | `unverified: true` | null |
| registered, re-seed pending (restore) | true | `unverified: false` | set |
| deregistration pending | false | `unverified: false` | null |
| unregistered | false | null | null |

Through the `radicle` policy
store opened read-only, it reads only the selected RID's explicit policy in
`PROFILE/node/policies.db` and reports null or `{policy, scope}`. It does not
substitute the node's default policy for an absent row. An allow row reports
`allow` with scope `all` or `followed`. A block row reports exactly
`{"policy":"block","scope":"all"}`: the stored scope of a block row is not
meaningful and is not read.

Delegates come from the node's own `refs/rad/id` identity document; only
canonical NIDs are reported. For every delegate, the library reads
`refs/heads/*` tips in `refs/namespaces/<nid>/` from the safely checked bare
repository. Unavailable repository/delegate data produces an empty delegate
list for an otherwise valid status request. These reads need no child process.

When `public_host` is supplied, it must be a lowercase hostname without scheme,
port, path, or userinfo, and URL is the repository's page on the public
Explorer, `<explorer>/nodes/<host>/<rid>`; otherwise URL is null. `explorer`
is the Explorer origin given with `--explorer-url`, and defaults to
`https://<host>`.
It must be exactly `https://` and a lowercase hostname, with no port, path (not
even `/`), query or fragment; any other value, or `--explorer-url` without
`--public-host`, is `invalid-option`.

`import` is an operator initialization step. It takes the reconcile lock first
and fails with retryable `lock-failed` while a reconciler runs, so no in-flight
settlement can interleave with the pending work it revives or replaces; a
later reconcile treats pending work left behind by an interrupted removal of a
re-imported RID as restore work. It uses the `radicle` policy store read-only
to select every RID and scope whose policy is `allow` from
`PROFILE/node/policies.db`. In one ledger transaction it inserts missing RIDs
with one shared current timestamp. An allow/all row is already in the derived
native state and creates no pending work. An allow row with any other scope
creates or replaces `pending(rid, NULL, now)`, so reconcile upgrades it through
the restore path. Existing repository rows retain `added_at`. `imported`
reports every newly inserted RID, `skipped` reports every RID that already had
a ledger row, and `pending` reports every non-all allow RID marked for restore;
therefore a RID may appear in both `skipped` and `pending`. All three lists are
sorted. A policy row the store cannot read, including one whose RID is not a
valid Radicle RID, fails the import with retryable `policy-read-failed` before
the ledger transaction; native policy state is not ledger state, so it is never
`corrupt-state`. The profile must be dedicated to the registry so another
policy writer does not compete with its ledger.

## Migration

`migrate` opens an existing ledger and inspects its layout. On an exact
version 1 it takes the reconcile lock, returning retryable `lock-failed` when
it is held, so no settlement interleaves with the migration; then, in one
`BEGIN IMMEDIATE` transaction, it validates the version-1 layout again,
creates `entitlements` and `services`, and sets `user_version` to 2. On
version 2 it validates the layout and succeeds without change, without the
lock, so it confirms a migrated ledger while `work` holds the lock for as
long as it runs. Any other layout is the open error. A missing ledger is
`ledger-failed`; this command never creates one or its lock file.

Between deployment and migration, commands that open the version-1 ledger
and both services encounter `migration-pending`. `serve` starts through
this error and answers requests that open the ledger with
`503 migration-pending`; discovery and challenges remain available. `work`
is refused with exit 1 before it touches the reconcile lock, so it leaves the
lock available to `migrate`; its unit restarts it after migration. Only an
explicit `registry migrate` moves the ledger to version 2.

## Storage checks

Storage checks reject symlinks at `storage`, the RID directory, or anywhere
below it; Git `commondir` redirection; grafts; shallow or promisor
repositories (including effective `extensions.partialclone` configuration);
object alternates; and effective Git/object paths redirected outside
RID-local storage. Single and split commit-graph files and multi-pack indexes
are accepted as native-maintenance caches. Status reads delegates only from
storage that passes these checks; a refusal is unavailable data, which
produces an empty delegate list. The reconciler's identity read reports a
refusal as retryable `identity-inspection-failed`.

## Result envelopes

`error` is always null or exactly `{code, message, retryable}`. Command-specific
success fields remain present with neutral values on failure, with one
exception: when a storage-deletion or ledger failure stops reconcile or restore
after it selected its pending work, `outcomes` lists the outcomes produced
before the stop and `totals` counts every selected request, with requests not
reached counted as pending. `busy` is false. The attached `reconcile` member
of add and remove reports such a run the same way.

- Add: `command`, `ok`, `rid`, `registered`, `added`, `reconcile`, `error`.
- Remove: `command`, `ok`, `rid`, `registered`, `removed`, `reconcile`, `error`.
- Status: `command`, `ok`, `rid`, `status`, `error`. Status contains exactly
  `registered`, `added_at`, `pending`, `seeding`, `delegates`, and `url`.
  Pending is null or exactly `{requested_at, unverified}`. Seeding is null or
  exactly `{policy, scope}`. Each delegate contains exactly `nid` and
  `branches`; branches map complete `refs/heads/...` names to full lowercase
  Git OIDs.
- Reconcile and restore: `command`, `ok`, `rid` (null), `busy`, `outcomes`,
  `totals`, `error`. Each outcome contains exactly `rid`, `action`, `result`,
  and `error`; totals contain exactly `selected`, `completed`, `pending`, and
  `rejected`.
- Import: `command`, `ok`, `rid` (null), `imported`, `skipped`, `pending`,
  `error`.
- Entitle: `command` (`entitle`), `ok`, `rid`, `service`, `entitled`,
  `error`. `entitled` reports whether this call recorded the entitlement.
- Revoke: `command` (`revoke`), `ok`, `rid`, `service`, `revoked`, `error`.
  `revoked` reports whether this call deleted the entitlement.
- Service set: `command` (`service-set`), `ok`, `rid` (null), `service`,
  `node`, `set`, `error`. `set` reports whether the stored node changed.
- Migrate: `command` (`migrate`), `ok`, `rid` (null), `version`, `migrated`,
  `error`. `version` is the ledger version after success; `migrated` reports
  whether this call moved it.

For entitle and revoke, `rid` is echoed as the command line gave it, as add
and remove echo it, so an invalid RID appears as given. `service` and `node`
are echoed when valid and null when invalid or when validation never reached
them. On failure, `entitled`, `revoked`, `set` and `migrated` are false, and
`version` is null. A clap parse failure uses the named command's envelope,
with null `rid`, `service` and `node` wherever those members occur. The
command word `service`, with or without `set`, uses the `service-set`
envelope.

Outcome actions are `add`, `restore`, or `remove`. Results are `verified`,
`policy-set`, `removed`, `rejected`, or `pending`.

## Closed errors

No error code outside this table is emitted.

| Code | Exit | Retryable | Meaning |
| --- | ---: | :---: | --- |
| `invalid-option`, `invalid-input`, `invalid-json`, `invalid-schema`, `invalid-rid`, `invalid-host` | 2 | no | Caller input is malformed or inconsistent. |
| `invalid-nid` | 2 | no | The signer is not a canonical NID, or `--node` is not a `did:key:` followed by a canonical NID. |
| `invalid-service` | 2 | no | The service name is not one the registry knows. |
| `unregistered` | 1 | no | The registry holds nothing for the repository, so it cannot be entitled. |
| `migration-pending` | 1 | yes | The ledger is an older version this program supports only after `migrate`. |
| `unsupported-schema`, `corrupt-state` | 1 | no | Ledger schema/version or stored content is unsupported or corrupt. |
| `ledger-contention`, `ledger-failed`, `lock-failed` | 1 | yes | Ledger or reconcile lock storage could not be used safely. |
| `unverified-add`, `reconciliation-pending` | 1 | yes | Remove must wait for a pending add's verification or another pending effect; an add must wait for another signer's pending add. |
| `not-delegate` | 1 | no | The authenticated signer is not a current delegate. |
| `inspection-unavailable`, `identity-inspection-failed`, `policy-read-failed`, `policy-apply-failed`, `fetch-incomplete`, `radicle-command-failed`, `radicle-command-timeout` | 1 | yes | Native state or a bounded child command was unavailable; retry after correcting it. |
| `superseded` | 1 | yes | A newer request replaced the observed one; the next run handles it. |
| `unsafe-storage` | 1 | no | Storage path safety checks refused deletion. |
| `storage-failed`, `operation-failed` | 1 | yes | Safe local storage work or an otherwise unclassified operation failed. |
| `interrupted` | signal | yes | SIGINT or SIGTERM interrupted the command, which the signal then ends; repeat the operation. |

The reconciler uses the same codes inside per-RID outcome errors. Such an error
describes retained work and does not change the successful command exit. The
stopping lock, ledger, storage-deletion, and interruption errors described
above are command errors instead.
