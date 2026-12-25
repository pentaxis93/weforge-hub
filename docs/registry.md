# Registry operations

The registry records which repositories belong to WeForge and has the seed
carry out the result: it seeds every registered repository and stops seeding
a repository once it is removed. One program, `registry`, does all of it.
Delegates add and remove repositories over HTTPS through `registry serve`,
signing with their Radicle keys. The worker, `registry work`, carries out
each accepted request, starting within about a second when no other request
is ahead of it. Operators use the program's other commands on the host. The
[registry contract](../contracts/registry.md) defines the library, the
ledger and the command line, and the
[registry API contract](../contracts/registry-api.md) the HTTP interface.

## How the pieces fit

- Caddy terminates TLS for the seed's host and forwards `/registry` and
  `/registry/v1/*` to `registry serve` on `127.0.0.1:8081`.
- `registry serve` verifies each signed request and writes the ledger. It
  can read the Radicle profile but not change it, and it cannot read the
  seed's secret key.
- `registry work` runs as a long-lived service. It holds the reconcile lock,
  takes new pending rows one at a time in arrival order, and fetches,
  verifies, unseeds or deletes. A row that stays pending retries after a
  minute, taking turns with other failing rows and never ahead of a new
  request.

## Install

Use the [supported environment](compatibility.md#supported-environment),
including the reviewed Radicle 1.10.3 CLI/node pair. The registry runs as the
node does, in a user namespace of its own that keeps the running node's key and
memory out of its reach, as the
[HTTPD guide](httpd.md#why-httpd-runs-as-part-of-the-node) explains. From the
checkout, build both of the seed's programs together, as the
[seed guide](seed.md#quick-start) explains, and install the `registry` binary
at its stable entry point:

```sh
cargo build --locked --release -p registry -p observatory
sudo install -d -o root -g root -m 0755 /usr/local/libexec/weforge-seed
sudo install -o root -g root -m 0755 target/release/registry \
  /usr/local/libexec/weforge-seed/registry
```

On shared hosts, set `CARGO_BUILD_JOBS=2` for the Cargo build to limit
concurrency.

Both services execute `/usr/local/libexec/weforge-seed/registry`. The same
directory holds the seed's other operator binary, `observatory`, which the
[observatory guide](observatory.md) installs.

`/usr/local/libexec/weforge-seed/registry --version` names the commit the
installed binary was built from. To name it in a build from a source without
`.git`, set `WEFORGE_COMMIT` as the [seed guide](seed.md#quick-start)
describes.

Reserve one initialized Radicle profile for the registry. Configure and start
its node with the peers it needs before reconciling. The commands and units in
this guide use this layout:

```text
service account: seed
profile:         /var/lib/radicle
ledger:          /var/lib/weforge-seed/ledger/registry.sqlite3
Radicle CLI:     /opt/radicle/bin/rad
```

Provision the existing seed service account's ledger directory as root:

```sh
sudo install -d -m 0755 -o root -g root /var/lib/weforge-seed
sudo install -d -m 0700 -o seed -g seed /var/lib/weforge-seed/ledger
```

The ledger directory holds only the ledger, SQLite's rollback journal beside
it, and the `<ledger>.lock` reconcile lock, so the services' sandboxes can
grant write access to exactly that directory and to nothing else under
`/var/lib/weforge-seed`. Run `registry` as that account, which must also own
the profile. The ledger lives outside the profile so losing the profile does
not erase which repositories are registered. The program creates a new SQLite
ledger when needed but never creates its parent directory. Select both paths
on every invocation; ambient `RAD_HOME` does not configure the program. Keep
the profile dedicated: other policy writers can make the node disagree with
the ledger.

## Import an existing node

The registry service and the worker refuse to start without a ledger;
importing creates it. For initial adoption, stop other policy writers for the
selected profile and review its native seeding policies. Import the explicit
allow policies once:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle import
```

Import treats those repositories as operator-vouched. It reports newly
`imported` RIDs, `skipped` RIDs already in the ledger, and non-all allow
policies in `pending` for upgrade to allow/all. Review all three lists and run
`reconcile` if pending work remains. Import needs the reconcile lock and fails
with retryable `lock-failed` while any reconciler holds it. The worker holds
it for as long as it runs, so stop `weforge-seed-worker.service` before
importing; a one-shot `reconcile` releases it when it finishes. Once adopted,
use the ledger to decide which repositories are registered; importing node
inventory is not a recovery procedure.

Ledger connections wait up to five seconds for SQLite to release a busy lock.

## Run the worker

The example [service](../examples/systemd/weforge-seed-worker.service) runs
`registry work`, a long-running reconciler that applies pending rows one at a
time, oldest first. When it is idle it picks up a new request within about a
second. Each row gets the full `--timeout` budget, 180 seconds in the example,
so a slow fetch delays the rows behind it by up to that long. A row that stays
pending is retried after ten seconds, but new rows go ahead of retries and failing
rows take turns, so a row that keeps failing never holds up a newer request.
The example's 180-second budget is also the default.

The worker never creates a ledger and refuses to start with `ledger-failed`
until one exists, so [import the node](#import-an-existing-node) first. A host
that still runs `seed-list` or the earlier reconcile timer follows
[Upgrade from the seed-list names](#upgrade-from-the-seed-list-names) instead.
Otherwise, review the unit's absolute paths and `seed` account against the
provisioned profile and ledger, then install and start it. The node must be
running:

```sh
sudo install -o root -g root -m 0644 \
  examples/systemd/weforge-seed-worker.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now weforge-seed-worker.service
journalctl -u weforge-seed-worker.service -f
```

Enabling the unit adds it to `radicle-node.service`'s wants, so it starts with
the node. With `PartOf=`, systemd stops or restarts the worker whenever it
stops or restarts the node. A node that crashes and stays down, for example
at its start limit, is not stopped by systemd, so the worker keeps running.
That is harmless: work that needs the node fails, stays pending and retries
each minute until the node is back. `Requisite=` keeps the worker from ever
starting a node an operator has stopped: while the node is stopped, starting
the worker fails instead. Each processed row writes one outcome line to the
journal. A stopping failure (ledger, storage deletion or unsafe storage)
writes an error envelope and exits; systemd restarts it after a minute.
[Restart and recovery](#restart-and-recovery) explains what to do when it
keeps stopping.

While the worker runs it holds the reconcile lock, so other reconciliation
defers to it. `registry reconcile`, and the reconciliation that
`registry add` and `registry remove` run after committing, report `busy` and
leave their rows to the worker. `registry restore` marks its rows and reports
`busy`, and the worker restores them. `registry import` needs the lock
itself: stop the worker before importing.

## Run the registry service

Review the paths, host, port and Explorer in the example unit, which runs
`registry serve`, then install it. `--public-host` is the name clients sign
for, so it must be the host they reach the registry at, written in lowercase.
`--explorer-url` is the origin of the Explorer that status links to, as
`<explorer>/nodes/<public host>/<rid>`; without it, status links to the public
host itself, which is right only when that site serves the Explorer.
A seed whose repositories WeForge Pages serves adds `--pages-status-url` with
the directory where Pages publishes its status documents, such as
`https://pages.weforge.build/status/`. The discovery document then advertises
it, and `weforge status` reads each repository's document there; the
[service status contract](../contracts/service-status.md) gives the shape.
A seed whose repositories WeForge's releases service serves adds
`--releases-status-url` in the same way, with the directory of that service's
status documents, such as `https://releases.weforge.build/status/`. Without
either flag the discovery document advertises no service.

Install and start the unit:

```sh
sudo install -o root -g root -m 0644 \
  examples/systemd/weforge-seed-registry.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now weforge-seed-registry.service
journalctl -u weforge-seed-registry.service -n 5
```

The service's own first line, which follows systemd's `Started` line, is
`{"event":"registry-listening",…}`, written once it listens. It names the
address and the version and commit of the build that is running.

The unit runs as `seed` in a user namespace of its own, with the profile
read-only, `keys/` and, on an OSTree host, `/sysroot` inaccessible, and write
access only to the ledger's directory, `/var/lib/weforge-seed/ledger`, which
holds the ledger, its rollback journal and the reconcile lock. If your ledger lives elsewhere, point both
`--ledger` and `ReadWritePaths=` at it. The service can reach only localhost,
and it can create only IPv4 and IPv6 sockets. It never runs `rad` and needs no
UNIX socket; allowing `AF_UNIX` would let it, as the profile's owner, connect
to the node's control socket and command the node, which the read-only profile
does not prevent. Running as the node, it can still signal the node, which a
restart undoes.

## Route it through Caddy

Give the seed host's site block the `@registry` matcher and the two `handle`
blocks of [the example](../examples/caddy/registry.caddy): `handle @registry`
for the registry, and a bare `handle` holding the site's existing directives.
The matcher names the discovery document, `/registry`, as well as
`/registry/v1/*`, which does not match it. Then reload Caddy. Sibling `handle`
blocks are mutually exclusive, and Caddy tries the one with a matcher before
the bare one wherever each appears in the file, so registry requests reach
only the registry and every other request reaches only the site's existing
routes.

Caddy 2.5 and later replace any `X-Forwarded-For` a client sends, which is
what makes the audit line's `client` trustworthy for requests from the
internet; do not configure `trusted_proxies` for this site. Any process on the
host can also reach the loopback listener directly and set the header itself,
so never expose the listener beyond the host, and treat local users as
trusted.

Check the route from outside:

```sh
curl -sS -X POST https://seed.weforge.build/registry/v1/challenges
```

The answer is a fresh challenge with `"expires_in":60`. The discovery
document names the build that is running and the wire contracts it serves:

```sh
curl -sS https://seed.weforge.build/registry
```

It answers
`{"service":"registry","version":"<version>","commit":"<commit>","contracts":["weforge-registry-v1"]}`,
with the version and commit of the installed binary.

## Add and remove repositories

Delegates normally add and remove repositories through the registry service,
which authenticates them. An operator can also make the change on the host;
the program does not authenticate its caller, so first authenticate the
requesting delegate yourself. Record an add as follows. The RID and signer
below illustrate the argument forms; use the repository and verified signer
from the request:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle --rad /opt/radicle/bin/rad \
  add rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c \
  --signer z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj
```

Add records the registration before running reconciliation. Use
`--no-reconcile` when a caller needs to commit the request and leave native
work to the worker. A new registration is pending until native fetch yields a
usable identity, the signer is one of its current delegates, and its
visibility is public; the envelope's `registered` is true once it is
complete, including when the add's own reconciliation completed it.
Unavailable content stays pending. Failed authorization or private visibility
rejects the registration: the repository is unseeded and deleted. Pending
registrations expire after seven days. While one signer's add is pending, an
add of the same repository by another signer fails with retryable
`unverified-add` and changes nothing; repeat it once `status` shows no
pending work.

The identity check deliberately follows native fetch: the program reads the
identity document the node recorded at `refs/rad/id`. Do not populate that ref
from a caller-supplied identity or raw Git bundle. The native identity suites
exercise both first and later fetches from a non-delegate and verify that the
node retains the creator's canonical identity.

Removal checks the signer against the seed's local identity before changing
the ledger. Successful reconciliation then unseeds the repository and deletes
its local storage:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle --rad /opt/radicle/bin/rad \
  remove rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c \
  --signer z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj
```

Removing an unregistered RID succeeds without changing it. A RID with pending
work refuses removal until that work settles. Storage deletion targets only
`PROFILE/storage/<RID without rad:>` after `rad unseed`; Radicle 1.10.3 has no
native repository-delete operation. The program refuses redirected storage
paths and retains pending work if a concurrent native fetch recreates the RID
directory.

Each command writes one compact JSON result to stdout. Add and remove also
write the registry's audit line to stderr, as [Read the audit](#read-the-audit)
describes. A stopping reconciliation failure makes the command fail even when
its ledger change committed; inspect the retained `added` or `removed` facts
before retrying. The
[contract's closed errors](../contracts/registry.md#closed-errors) define the
exit status and retryability of each error.

## Entitle repositories to a service

The operator records which repositories a service may serve and the key of
its node in the seed's registry. `ci` names WeForge CI. These commands use an
existing ledger and write one compact JSON result to stdout, with no audit
line; the operator authorizes each change on the host.

Entitle a repository the registry holds, using its RID:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle \
  entitle rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c ci
```

`entitled: true` means this call recorded the entitlement; repeating it
reports `entitled: false` and preserves the grant time. Entitling is possible
while registration is pending, and the service endpoint lists the repository
once the seed verifies it. An absent repository is `unregistered`. Removing
or rejecting a repository drops its entitlements; adding it again requires a
new entitlement.

Revoke that entitlement with:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle \
  revoke rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c ci
```

`revoked: true` means this call deleted the entitlement. An absent entitlement
succeeds with `revoked: false`, including for an absent repository.

Set the CI node to its `did:key:` DID; the example illustrates the form,
so substitute the CI node's key:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle \
  service set ci --node did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj
```

`set: true` means the stored node changed; repeating the same DID succeeds
with `set: false`. Before a node is set, the endpoint reports `node: null`.
The CI guest's poller reads `GET /registry/v1/services/ci` to learn WeForge's
CI node and the repositories it may serve. The seed's registry is the
authority for that key and those entitlements; a repository's own key list
cannot grant them.

## Reconcile and inspect

Run pending work directly with a fresh 180-second budget for each RID:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle --rad /opt/radicle/bin/rad \
  reconcile --timeout 180
```

One process holds `<ledger>.lock`. A second returns `busy: true` successfully
and leaves work to the next run; while the worker runs, every direct
`reconcile` does. Each selected row gets the full `--timeout` for its native
work, so a run can last up to the number of selected rows times that budget;
`rad seed` and `rad unseed` each get at most ten seconds of it. The reconciler
uses Radicle's peer selection; it has no `--seed` option. Native children run
in their own process group, so a terminal's interrupt, hangup or stop signal
reaches only `registry`. SIGINT or SIGTERM stops the running child, and the
command writes its envelope with the `interrupted` error and is then ended by
that signal: a shell shows 130 or 143, and a supervisor sees the signal, not
an exit status. A command ends within five seconds of the signal whatever it
was doing.

A native failure appears in that RID's outcome and leaves it pending without
stopping later rows. Ledger, lock, and storage safety or durability failures
stop the run. A run that a ledger or storage failure stops after selecting its
rows still reports the outcomes it completed, such as storage already deleted,
and counts every row it did not reach as pending. Inspect `outcomes` and
`totals.pending` even after exit 0; success can include work awaiting a retry.
Correct the reported cause and repeat the command. A `superseded` outcome means
a writer replaced the observed pending row during reconciliation; the newer
request remains for the next run.

Status reads whether the repository is registered, its pending state, the
explicit native seeding policy, and each current delegate's branch tips. It
can also include the public explorer URL:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle --rad /opt/radicle/bin/rad \
  status rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c \
  --public-host seed.weforge.build \
  --explorer-url https://weforge.build
```

An unavailable identity or branch listing yields an empty delegate list. The
public URL is the repository's Explorer page for the node at `--public-host`,
`<explorer>/nodes/<host>/<rid>`. `--explorer-url` names the Explorer's origin;
without it the URL uses `https://<host>`, which is right only when the seed's
own site runs the Explorer. WeForge runs its Explorer at
`https://weforge.build`, not on the seed's site. The URL's presence does not
prove that the repository is reachable over HTTP or fully replicated.

Status does not say whether a particular commit reached the seed. To check
one against a delegate's branch tip from the status, run
`git merge-base --is-ancestor COMMIT TIP` in the repository's storage,
`/var/lib/radicle/storage/<rid>` with the RID's `rad:` prefix removed.

## Read the audit

Every add or remove request writes one `registry-request` line: a signed
request to the registry service's journal, and an operator's `registry add`
or `registry remove` to that command's stderr. Each line has its action, RID,
verified signer, result, client address and the client's `User-Agent`, such as
`weforge/0.2.0-rc.1`, and `via` says which path it came through, `http` or
`cli`. The service writes its line once the request has finished, including a
request whose client disconnected before the response could reach it, so the
audit trail is complete even for connections that dropped:

```sh
journalctl -u weforge-seed-registry.service --since today | grep registry-request
```

Lines written before the rename to `registry` differ. The service's lines
have the same event without `via`. The admin program's lines have the event
`seed-list-request`, without `via`, `client` or `user_agent`. Search for both
when you read history from before the upgrade:

```sh
journalctl --since YYYY-MM-DD | grep -E 'registry-request|seed-list-request'
```

There are no automated limits beyond bounded concurrency: at most four adds
or removes and a shared pool of 32 status or service reads run at once, and
10,000 challenges can be outstanding. Requests beyond those bounds are
answered `503 busy` at once. Watch these lines and the disk for abuse.

## Back up and restore

Back up the ledger with SQLite's online `.backup` command, using the `sqlite3`
CLI or an equivalent SQLite backup API. Keep backups outside the Radicle
profile. A backup of the ledger preserves which repositories are registered
and the pending work, entitlements and service node; the profile's keys and
node configuration need their own backup.

To recover a lost profile, restore the ledger, initialize or recover the node
with its peer configuration, and start it. Then mark complete registrations
for reconciliation:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle --rad /opt/radicle/bin/rad \
  restore --timeout 180
```

Restore preserves existing pending requests and marks every other registered
RID pending before reconciling. The worker holds the reconcile lock, so while
it runs, restore reports `busy` after marking and the worker applies the rows.
For restore work, setting allow/all policy
settles the pending row even if the immediate fetch does not finish; native
replication can complete it later. Repeat reconciliation for remaining pending
work (the worker retries it on its own), then inspect repository status and
content. Zero pending rows alone does not prove that every restored repository
has finished replicating.

## Restart and recovery

Restarting the registry service forgets outstanding challenges; clients ask
for new ones. Restarting the worker loses only its cool-down timers and
attempt history, so failing rows retry once sooner. Neither holds state the
ledger does not. To recover the ledger or node, follow
[Back up and restore](#back-up-and-restore) with the worker running: restore
marks the rows and the worker applies them.

A stopping failure is not retried in the background like a row's failure.
The worker exits with an envelope such as
`{"command":"work","ok":false,…,"error":{"code":"unsafe-storage",…}}`, systemd
restarts it a minute later, and the restarted worker reaches the same row
again before any newer one. The journal shows the envelope once a minute, and
every request newer than that row waits, until an operator removes the cause.
The envelope names the failure but not the row, and no `registry` command
lists pending rows. To find the row, list them in the order the worker takes
them with a read-only query of the ledger. This needs either the `sqlite3`
command-line shell, which many server hosts do not install, or Python 3,
whose standard library includes SQLite:

```sh
sudo -u seed sqlite3 -readonly /var/lib/weforge-seed/ledger/registry.sqlite3 \
  'SELECT rid, requested_by, requested_at FROM pending ORDER BY requested_at, rowid'
```

```sh
sudo -u seed python3 - <<'EOF'
import sqlite3
ledger = sqlite3.connect(
    'file:/var/lib/weforge-seed/ledger/registry.sqlite3?mode=ro', uri=True)
for row in ledger.execute(
        'SELECT rid, requested_by, requested_at FROM pending'
        ' ORDER BY requested_at, rowid'):
    print(*row)
EOF
```

The row that stops the worker is the first one without an outcome line in the
journal since the latest restart. `registry status RID` reports its
registration and pending work. For `unsafe-storage` or `storage-failed`,
inspect `/var/lib/radicle/storage/<RID without rad:>`, then correct or move
aside what the safety check refused; for a ledger failure, check the ledger's
file and directory. The next restart finishes the row.

## Upgrade

Installing a new `registry` binary does not change the running services: the
worker and the registry service keep executing the code they started with
until they restart. After installing a new binary, and new unit files if the
release changed them, reload systemd and restart whichever of the two is
running:

```sh
sudo systemctl daemon-reload
sudo systemctl try-restart weforge-seed-worker.service weforge-seed-registry.service
```

When upgrading a version-1 ledger to version 2, the order is install,
restart the services, migrate, then confirm. Between the restart and
migration, both services encounter `migration-pending` for about a minute:
the registry service answers requests that open the ledger with
`503 migration-pending`, while discovery and challenges remain available;
the worker exits 1 before touching the reconcile lock, and its unit restarts
it after 60 seconds. An observatory timer run during this window exits 1
and leaves the published file in place; its next run after migration can
publish normally.

Before running `registry migrate`, back up the ledger as
[Back up and restore](#back-up-and-restore) describes. Until migration,
rolling back means reinstalling the previous release and restarting the
services. After migration, that release refuses the version-2 ledger with
`unsupported-schema`, stopping both services, so rollback also requires
restoring the backup; any ledger changes since the backup, including
entitlements and the service node, are lost.

Run the migration with the new binary:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle migrate
```

Success reports `version: 2`; `migrated` is true when this call moved the
ledger and false when it was already at version 2, which it reports even
while the worker runs. Migrating a version-1 ledger needs the reconcile lock:
if a reconciler holds it, such as a worker the restart did not reach, the
command reports retryable `lock-failed`; restart the worker, or wait for a
one-shot reconcile to finish, and run it again. Confirm the ledger and public
service reply:

```sh
sudo -u seed /usr/local/libexec/weforge-seed/registry \
  --ledger /var/lib/weforge-seed/ledger/registry.sqlite3 \
  --rad-home /var/lib/radicle \
  status rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c
curl -sS https://seed.weforge.build/registry/v1/services/ci
```

Status reports the repository's registration; the service reply reports the
node or null and the entitled repositories with complete registrations.

A command such as `registry status` runs the new binary as soon as it is
installed. Restarting the worker interrupts the row it is working on; the row
stays pending and the restarted worker takes it up again. Restarting the
registry service forgets outstanding challenges, so a client holding one gets
a retryable `invalid-challenge` and asks for a new one. Every add or remove
the registry has accepted is already in the ledger. A host that still runs
`seed-list` and `seed-registry` follows the next section instead.

The registry answers its discovery document at `/registry`, outside
`/registry/v1`, and `weforge` reads it before registering. A site block
whose matcher names only `/registry/v1` and `/registry/v1/*`, as earlier
versions of the example did, sends it to the site's other routes, and
`weforge` then stops with `incompatible-seed`. Give it the example's
`@registry` matcher, as in [Route it through Caddy](#route-it-through-caddy),
reload Caddy, and check the document from outside.

After an upgrade, check the deployment from any machine with a checkout of
this repository, read-only:

```sh
cargo xtask check-seed --expect releases/X.Y.Z
```

It checks that `GET /registry` names the version and commit of the release
tagged `releases/X.Y.Z` and serves `weforge-registry-v1`, that a challenge
is issued, that this repository is registered and that a shallow clone
through the public HTTPS path reaches a delegate's default-branch commit,
and that the stats document the [observatory](observatory.md) publishes on
the public site is one its contract describes. It prints one JSON summary
and exits 0 only when every step passed. `--expect` also takes a release
candidate's tag, `releases/X.Y.Z-rc.N`. It reads the release tags from the
seed over HTTPS, with `git` and no Radicle tool, and accepts only a release
tag the seed has that is annotated, on a commit carrying that version, and,
where the clone has a local tag of that name, annotated too and on the same
commit. It does not verify the tag's signature, which
`cargo xtask check-versions` does. Without `--expect` it
checks a seed running any build. `--url` names another seed's public origin,
`https://seed.weforge.build` by default, and `--rid` a repository it holds.
`--stats` names the stats document's full URL,
`https://weforge.build/stats.json` by default. An option it cannot use, or
an `--expect` tag it cannot accept, stops it before it reads the seed's
registry: it gives the reason on stderr, prints no summary and exits 2.

## Upgrade from the seed-list names

Before the registry had its name, the program was two binaries, `seed-list`
and `seed-registry`, and the ledger was `seed-list.sqlite3`. Rename that
ledger while every service that opens it is stopped, then follow the
version-1 migration in [Upgrade](#upgrade) after starting the new services.

Install `registry` as in [Install](#install), and review both example units'
paths, public host and Explorer against the host. A host that publishes
[observatory](observatory.md) views also needs the observatory's current
service unit, because its `--ledger` names the ledger file.

Then stop the registry service and the worker. A host from an earlier layout
that has no `weforge-seed-worker.service` stops only the registry service:

```sh
sudo systemctl stop weforge-seed-registry.service weforge-seed-worker.service
```

On a host that publishes observatory views, stop each view's timer and any
run it started. This version of the observatory has one view, `stats`:

```sh
sudo systemctl stop weforge-seed-observatory@stats.timer weforge-seed-observatory@stats.service
```

Until the registry service starts again, requests through Caddy fail with a
gateway error and clients retry. Stopping the worker interrupts the row it
was working on; the row stays pending for the new worker. A host from an
earlier layout follows [Earlier layouts](#earlier-layouts) at this point,
then continues here.

Rename the ledger, and SQLite's rollback journal if one exists, and remove
the old reconcile lock:

```sh
sudo mv /var/lib/weforge-seed/ledger/seed-list.sqlite3 \
  /var/lib/weforge-seed/ledger/registry.sqlite3
if sudo test -e /var/lib/weforge-seed/ledger/seed-list.sqlite3-journal; then
  sudo mv /var/lib/weforge-seed/ledger/seed-list.sqlite3-journal \
    /var/lib/weforge-seed/ledger/registry.sqlite3-journal
fi
sudo rm -f /var/lib/weforge-seed/ledger/seed-list.sqlite3.lock
```

A `-journal` file exists only when a writer stopped in the middle of a
transaction; it moves with the ledger so SQLite can roll that transaction
back. The reconcile lock holds no data, and `registry` creates a new one
beside the renamed ledger. Point anything else that names the old path, such
as a backup job, at the new one.

Install both units, then start them. The node must be running, because the
worker's `Requisite=` refuses to start without it:

```sh
sudo install -o root -g root -m 0644 \
  examples/systemd/weforge-seed-worker.service \
  examples/systemd/weforge-seed-registry.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now weforge-seed-worker.service
sudo systemctl start weforge-seed-registry.service
journalctl -u weforge-seed-registry.service -n 5
```

The `registry-listening` line shows that the service found the renamed
ledger, including one awaiting migration. Run `registry migrate` and the
confirmation commands in [Upgrade](#upgrade) before restarting observatory
timers. A unit that still names the old file fails to start, and its journal
names the path it could not use.

On a host that publishes observatory views, install the observatory's service
unit, which names the renamed ledger, and start its timers again:

```sh
sudo install -o root -g root -m 0644 \
  examples/systemd/weforge-seed-observatory@.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl start weforge-seed-observatory@stats.timer
```

Once the services run, remove the old binaries:

```sh
sudo rm -f /usr/local/libexec/weforge-seed/seed-list \
  /usr/local/libexec/weforge-seed/seed-registry
```

### Earlier layouts

Earlier examples kept the ledger directly in `/var/lib/weforge-seed`, ran
the worker as `weforge-seed-reconcile.service`, or reconciled from a
one-minute `weforge-seed-reconcile.timer` instead of a worker. With the
registry service and any worker stopped as above, retire whichever of these
the host has.

A reconcile timer: disabling it stops further runs, but a reconcile it
already started keeps running, so wait for that one-shot to finish before
removing its unit file. Stopping it instead would interrupt it mid-row; the
row would stay pending for the worker, but waiting is cleaner.

```sh
sudo systemctl disable --now weforge-seed-reconcile.timer
while test "$(systemctl show -P ActiveState weforge-seed-reconcile.service)" = activating; do
  sleep 5
done
sudo rm -f /etc/systemd/system/weforge-seed-reconcile.timer \
  /etc/systemd/system/weforge-seed-reconcile.service
sudo systemctl daemon-reload
sudo systemctl reset-failed weforge-seed-reconcile.service 2>/dev/null || true
```

A worker running as `weforge-seed-reconcile.service`:

```sh
sudo systemctl disable --now weforge-seed-reconcile.service
sudo rm /etc/systemd/system/weforge-seed-reconcile.service
sudo systemctl daemon-reload
```

A ledger directly in `/var/lib/weforge-seed`: move it into its own
directory, which is all the current units can write, so that the rename
above finds it:

```sh
sudo install -d -m 0700 -o seed -g seed /var/lib/weforge-seed/ledger
sudo mv /var/lib/weforge-seed/seed-list.sqlite3 /var/lib/weforge-seed/ledger/
if sudo test -e /var/lib/weforge-seed/seed-list.sqlite3-journal; then
  sudo mv /var/lib/weforge-seed/seed-list.sqlite3-journal /var/lib/weforge-seed/ledger/
fi
sudo rm -f /var/lib/weforge-seed/seed-list.sqlite3.lock
sudo install -d -m 0755 -o root -g root /var/lib/weforge-seed
```

The last command gives the parent directory the ownership a new host
provisions. Then continue with the rename above.

## Remove the registry service

```sh
sudo systemctl disable --now weforge-seed-registry.service
sudo rm /etc/systemd/system/weforge-seed-registry.service
```

Remove the Caddy route and reload Caddy. The ledger, the worker and the
`registry` binary are unaffected.

For development checks and native suites, see [CONTRIBUTING.md](../CONTRIBUTING.md).
