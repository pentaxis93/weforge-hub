# Registry contract

The `registry-core` library and the `registry` program own the record of
which repositories belong to WeForge: the registry. The SQLite ledger is
authoritative. The seed's native seeding policies and repository storage are
effects derived only from the ledger; they are never consulted to decide which
repositories are registered.

The library is a local operation boundary. Its caller authenticates a signed
request and supplies the signer's canonical NID. Neither the library nor the
CLI verifies SSH signatures, challenges, certificates, or HTTP requests.
Treating the signer NID as authenticated is a caller precondition, not a claim
made by this interface. The program's `serve` command is the public interface
that authenticates delegates, as the [registry API contract](registry-api.md)
defines.

## Rust library API

[`registry-core`](../crates/registry-core/src/lib.rs) exposes typed operations;
the CLI owns JSON envelopes, journaling, and exit statuses.

- `Registry::open` opens the version-1 ledger, initializing an empty database.
  `Registry::open_existing` opens an existing ledger through a read-only
  connection and never creates, initializes, or configures it; a missing file
  is `ledger-failed`. The CLI's status uses it, `work` uses it to refuse a
  missing ledger, and `registry serve` opens the ledger with it for every add,
  remove, and status request. A registry opened this way still writes: add and
  remove use their own short transactions. `open_for_reconcile` acquires the
  reconcile lock before opening the ledger and returns `Ok(None)` when the lock
  is held. `open_for_import` also locks first, but contention is
  `lock-failed`. These constructors let callers preserve the CLI's ordering.
- `parse_rid` accepts only the canonical `rad:z…` RID and `parse_nid` only the
  canonical `z6Mk…` NID. Every other string, including the bare multibase RID
  and `did:key:` NID that Radicle's own parsers accept, is `invalid-rid` or
  `invalid-nid`.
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
- `StatusQuery` is what a status call asks about. `StatusQuery::of(rid)` asks
  about a repository, and `StatusQuery::with_target(rid, target)` also
  verifies a target, refusing one that names another repository as
  `invalid-target`, so status cannot be given a pair that disagree.
- `status(query, profile, public_url, cancellation)` returns `Status`:
  the repository's `Registration`, optional `SeedingStatus`,
  `DelegateStatus` entries with branch tips, optional `TargetStatus`, and an
  optional public URL. `SeedingStatus` holds a `NativePolicy` (`Allow` or
  `Block`) and a `NativeScope` (`All` or `Followed`); `TargetStatus` holds a
  `Verification` (`Verified` or `Failed`) and, when failed, the predicate's
  `ErrorCode`. Each enum serializes to the lowercase string used in the status
  envelope below. `Target::from_json` parses the schema-1 document defined
  below, whose size limit is `Target::MAX_BYTES`. `Host` holds a lowercase
  hostname and `ExplorerUrl` an Explorer origin, each through `FromStr`; a
  host with capitals is `invalid-host`, because the registry signs the public
  host byte for byte. `PublicUrl::new(host, explorer)` pairs a public host
  with an optional Explorer and builds the status URL.
- `Timeout` is the time the seed may spend on one piece of pending work.
  `Timeout::from_secs(seconds)` refuses zero as `invalid-option`, and
  `Timeout::DEFAULT` is 180 seconds. Reconcile, restore and work take a
  `Timeout`, so none of them can be given a zero budget.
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
  `options.idle`. `WorkOptions::new(timeout)` sets one second of idle wait and
  one minute of retry delay. Cancellation, including one that interrupts a
  request, returns `Ok(())` and leaves that request pending. A reconcile lock
  held elsewhere is `lock-failed`, and a ledger or storage failure that would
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
`Profile::repository(rid)` applies those checks and returns `seed-radicle`'s
own `Repository`, which answers the reads the status predicate makes: the
commit a ref names directly, whether an object is a commit with a readable
tree, whether one commit contains another, and the identity document and
identity a commit records. It keeps its Git handle private, so the registry
depends on neither `git2` nor the layout of Radicle's storage. Its `ReadError`
says whether an object was missing, Git could not answer, or the identity
could not be read.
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
registry --ledger PATH --rad-home PROFILE [--rad RAD] status RID [--target TARGET.json] [--public-host HOST [--explorer-url URL]]
registry --ledger PATH --rad-home PROFILE [--rad RAD] reconcile|restore|work [--timeout SECONDS]
registry --ledger PATH --rad-home PROFILE import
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
others. `add`, `remove`, `status`, `import`, `reconcile` and `restore` are
commands in their sense, and `work` and `serve` are services.

SIGINT and SIGTERM interrupt a command alike. It cancels the current step,
kills its child process group, writes its envelope with the `interrupted`
error and is then ended by that signal, within the conventions' five-second
budget: it does not exit with 130. An envelope that cannot be written makes
a command that would have exited 0 write `registry: cannot write the result:
<reason>` to stderr and exit 1; the work it did stays done. `work` instead
exits 0 when SIGINT or SIGTERM stops it.

`--help` or `-h`, before or after the command name, prints usage to stdout and
exits 0 without a JSON envelope or journal line, and without requiring the
other options. There is no `--version` option and no `help` command; like every
other parse failure, they are `invalid-option` with exit 2. A parse failure
uses the envelope of the command named in the arguments, with a null `rid`, or
the reconcile envelope when no command is recognizable. The command named is
the first command word that is neither an option nor the value of an option
that takes one, so a ledger file called `add` does not turn a malformed
`status` into an add. A command line that names `serve` instead writes a plain
`error: ` message to stderr and exits 2, without an envelope.

## Ledger

The operator supplies one SQLite path outside the Radicle profile. Version 1 is
exactly:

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
```

The schema version is `PRAGMA user_version = 1`. Opening an empty database
creates version 1; future implementations migrate older supported versions
forward in one transaction. Open validates only the version, exact table set,
and exact column layouts; it does not run an exhaustive row audit. A newer
version or changed schema is `unsupported-schema` or `corrupt-state`. Each
operation validates the RID, NID, and timestamps of a row when it selects or
affects that row, and refuses a malformed selected row as `corrupt-state`
without silently repairing it. Reconcile validates only its selected pending
rows and their joined repository rows, so an empty reconcile does not read
unrelated repository rows. Status, remove, import, and restore likewise
validate the rows they select or affect. SQLite uses rollback journaling,
`synchronous=FULL`, parameterized queries, and a busy timeout no greater than
five seconds. No transaction remains open over a native or Git command.
Add, remove, and restore marking use short `BEGIN IMMEDIATE` transactions
without taking the reconciliation lock; only `reconcile`, `work`, and import,
an operator migration step, hold that lock (see below). The reconciler settles
only the exact pending generation it observed: it deletes with `rid`,
`requested_by IS`, and `requested_at` all matching. A changed row remains for
the next run and produces retryable `superseded` pending work. If a same-signer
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
`cli` and `client` null; a parser rejection has null `rid` and `signer_nid`.
This is the operation's audit record and contains no signature claim.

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
rad sync --fetch --timeout <remaining>s RID
```

After the fetch, it reads the node's own `refs/rad/id` identity document through
`radicle` to obtain delegates and visibility. Replacing command-based reads
with library reads does not change the observable acceptance rule or order.

The configured timeout is a fresh monotonic budget for each pending request.
`rad seed` and `rad unseed` each receive at most ten seconds of it, and the
sync timeout is a positive integral number of seconds within that request's
remaining budget. A run may therefore take up to the number of selected
requests times the configured timeout. Sync exit zero is not evidence of a
usable copy:
only successful identity inspection establishes usability. The identity read
first applies the storage checks described under the status predicate. Any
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
request a fresh `--timeout` budget (default 180 seconds). A request left
pending by a failure is retried after one minute, and an unverified add still
expires after seven days. Requests not yet attempted are taken before any
retry, and requests that keep failing take turns, least recently attempted
first, so they cannot hold up newer requests even when an attempt lasts longer
than the minute. The attempt history and cool-downs live in the process's
memory and start empty after a restart.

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
list for an otherwise valid status request. These reads need no child process;
inability to execute a required Git verification command is an operational
failure reported by target verification.

A `StatusQuery` carries an optional `Target`; the CLI loads it from `--target`.
It must name the requested RID and satisfy the schema below. Status evaluates
the verification predicate against local data and stores no receipt. Target
verification is `verified` with null `error_code`, or `failed` with the
predicate failure code; an interrupted verification stops the command. When
`public_host` is supplied, it must be a lowercase hostname without scheme,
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

## Status target document

`TARGET.json` is UTF-8 JSON no larger than 16 KiB and contains exactly these
members:

```json
{
  "schema_version": 1,
  "rid": "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c",
  "creator_nid": "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj",
  "branch": "refs/heads/main",
  "initial_commit": "0123456789abcdef0123456789abcdef01234567"
}
```

The schema version is the integer `1` (not a Boolean). The other four members
are strings. RID and creator NID values use canonical Radicle encodings.
`branch` is a complete `refs/heads/...` ref accepted by `git check-ref-format`;
`initial_commit` is a lowercase, exactly 40-character hexadecimal object ID.
Unknown or duplicate members, wrong JSON types, nonstandard constants, invalid
UTF-8, and oversized documents are rejected. The target RID must equal the
status RID. The tuple `(creator_nid, branch, initial_commit)` selects what this
status call checks; neither the target nor a verification receipt is stored.

## Status verification predicate

Verification uses only the bare repository at
`PROFILE/storage/<RID without rad:>`, after checking its storage layout. It
captures the full OIDs of these four refs:

- `refs/namespaces/<creator_nid>/<branch>`;
- `refs/namespaces/<creator_nid>/refs/rad/root`;
- `refs/namespaces/<creator_nid>/refs/rad/sigrefs`; and
- the node's canonical `refs/rad/id`.

Each captured ref and the target OID must name a commit directly; annotated
tags are never peeled into verification evidence. The predicate requires:

1. The root commit's `embeds/radicle.json` blob OID equals the RID's decoded
   bytes, and the root is equal to or an ancestor of the captured identity
   commit. The identity that commit records must be readable through
   `radicle`, and public.
2. The target's `initial_commit` is equal to or an ancestor of the captured
   creator branch tip. Its tree is read separately from the branch tip's tree.
3. `git fsck --full --no-reflogs --no-dangling <initial_commit>` succeeds,
   establishing that the required local object graph is present and valid.

Missing refs, commits, trees, or required objects produce
`content-unavailable`; a root/RID or root/identity mismatch is
`identity-mismatch`; a private identity is `not-public`; and an initial commit
outside the creator branch is `target-not-in-branch`. Other invalid content
found by fsck is `content-invalid`. An identity document that `radicle` cannot
load, including one whose visibility is in a form Radicle does not write, is
`identity-inspection-failed`, and Git execution or ancestry-read failure is
`git-command-failed`. The status attempt supplies a 60-second monotonic budget;
timeout is `timeout`, and cancellation is `interrupted`.

This is an observation of local content. It does not fetch, require current
allow/all policy, or re-read all four refs for a receipt publication. The
separate `seeding` status reports the observed policy.

Storage checks reject symlinks at `storage`, the RID directory, or anywhere
below it; Git `commondir` redirection; grafts; shallow or promisor repositories
(including effective `extensions.partialclone` configuration); object
alternates; and effective Git/object paths redirected outside RID-local
storage. Shallow, promisor, and alternate object storage produce
`unsupported-external-objects`; the other refusals produce `unsafe-storage`.
A missing object directory or a repository Radicle cannot open is
`content-unavailable`. Single and split commit-graph files and multi-pack
indexes are accepted as native-maintenance caches, but must not establish
verification evidence.

Ref, blob, ancestry, and tree reads use the Rust libraries. The fsck child uses
explicit argument arrays, the repository as its working directory, and a
hardened environment: fixed `RAD_HOME` and `HOME`, no `RAD_SOCKET`, no inherited
Git repository/namespace/object/config redirections (including counted and
parameter configuration), isolated global/system Git configuration, and no
terminal prompts. It removes shallow-file, graft-file, `GIT_TEST_COMMIT_GRAPH`,
and `GIT_TEST_MULTI_PACK_INDEX` overrides, pins `GIT_GRAFT_FILE` to an impossible
path, and disables replacement objects, commit-graph reads, and multi-pack-index
reads. Diagnostics are captured with bounded retention while the full stream
is checked for missing content. The child leads its own process group with no
terminal input; deadline or cancellation kills that group and reaps the child.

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
  `registered`, `added_at`, `pending`, `seeding`, `delegates`, `target`, and `url`.
  Pending is null or exactly `{requested_at, unverified}`. Seeding is null or
  exactly `{policy, scope}`. Target is null when none was supplied.
  Each delegate contains exactly `nid` and `branches`; branches map complete
  `refs/heads/...` names to full lowercase Git OIDs. Target contains exactly
  `verification` and `error_code`.
- Reconcile and restore: `command`, `ok`, `rid` (null), `busy`, `outcomes`,
  `totals`, `error`. Each outcome contains exactly `rid`, `action`, `result`,
  and `error`; totals contain exactly `selected`, `completed`, `pending`, and
  `rejected`.
- Import: `command`, `ok`, `rid` (null), `imported`, `skipped`, `pending`,
  `error`.

Outcome actions are `add`, `restore`, or `remove`. Results are `verified`,
`policy-set`, `removed`, `rejected`, or `pending`.

## Closed errors

No error code outside this table is emitted. Predicate failure codes in the
last row occur only in `status.target.error_code`, not as the command error.
That member also reports `unsafe-storage`, `identity-inspection-failed`,
`git-command-failed`, and `operation-failed` from the predicate; an
interruption stops the status command instead.

| Code | Exit | Retryable | Meaning |
| --- | ---: | :---: | --- |
| `invalid-option`, `invalid-input`, `invalid-json`, `invalid-schema`, `invalid-rid`, `invalid-nid`, `invalid-target`, `invalid-host` | 2 | no | Caller input is malformed or inconsistent. |
| `unsupported-schema`, `corrupt-state` | 1 | no | Ledger schema/version or stored content is unsupported or corrupt. |
| `ledger-contention`, `ledger-failed`, `lock-failed` | 1 | yes | Ledger or reconcile lock storage could not be used safely. |
| `unverified-add`, `reconciliation-pending` | 1 | yes | Remove must wait for a pending add's verification or another pending effect; an add must wait for another signer's pending add. |
| `not-delegate` | 1 | no | The authenticated signer is not a current delegate. |
| `inspection-unavailable`, `identity-inspection-failed`, `policy-read-failed`, `policy-apply-failed`, `fetch-incomplete`, `radicle-command-failed`, `radicle-command-timeout`, `git-command-failed` | 1 | yes | Native state or a bounded child command was unavailable; retry after correcting it. |
| `superseded` | 1 | yes | A newer request replaced the observed one; the next run handles it. |
| `unsafe-storage` | 1 | no | Storage path safety checks refused deletion, or refused inspection during status verification. |
| `storage-failed`, `operation-failed` | 1 | yes | Safe local storage work or an otherwise unclassified operation failed. |
| `interrupted` | signal | yes | SIGINT or SIGTERM interrupted the command, which the signal then ends; repeat the operation. |
| `content-unavailable`, `content-invalid`, `unsupported-external-objects`, `identity-mismatch`, `target-not-in-branch`, `not-public`, `timeout` | n/a | n/a | Predicate result reported by status target verification. |

The reconciler uses the same codes inside per-RID outcome errors. Such an error
describes retained work and does not change the successful command exit. The
stopping lock, ledger, storage-deletion, and interruption errors described
above are command errors instead.
