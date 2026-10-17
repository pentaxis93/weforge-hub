# Observatory operations

The observatory publishes WeForge's public read models, as the
[observatory contract](../contracts/observatory.md) defines. Each view is one
command and one file. A timer runs each view as a oneshot, as the `seed`
account, beside the registry. This version has one view,
`stats`.

## Install

Install the release-built `observatory` as
`/usr/local/libexec/weforge-seed/observatory` (root-owned, mode `0755`).
Create its output directory, owned by `seed` and readable by the web server:

```sh
sudo install -d -o seed -g seed -m 0755 /var/lib/weforge-seed/observatory
```

Install [`weforge-seed-observatory@.service`](../examples/systemd/weforge-seed-observatory@.service)
and [`weforge-seed-observatory@.timer`](../examples/systemd/weforge-seed-observatory@.timer)
under `/etc/systemd/system`, then enable one timer instance per view:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now weforge-seed-observatory@stats.timer
```

The timer starts a view one minute after boot and again five minutes after
each previous start, so `stats.json` is at most a few minutes old. It carries
the counts the [observatory contract](../contracts/observatory.md) defines.

The service mounts the ledger directory and the Radicle profile read-only,
hides the profile's keys and, on an OSTree host, `/sysroot`, and may write only
the output directory. It runs in a user namespace of its own, which keeps the
running node's key and memory out of its reach. It can create no sockets at
all: it needs no network, and it never runs `rad`, so it needs no UNIX socket
either. Allowing `AF_UNIX` would let it, as the profile's owner, connect to the
node's control socket and command the node, which the read-only profile does
not prevent. Running as the node, it can still signal the node, which a
restart undoes. `UMask=0022` leaves each file readable by the web server.

## Serve

Serve each view's file from `/var/lib/weforge-seed/observatory` on the public
site, one exact-path handler per file (for example `/stats.json`), outside the
Explorer release directory so a release does not remove it. An exact path
never serves the temporary file a run writes beside the output.
`Access-Control-Allow-Origin: *` lets other origins read the public data.

## Check

`sudo systemctl start weforge-seed-observatory@stats.service` runs a view at
once. A failed run exits 1 with `observatory: <reason>` in the journal
(`journalctl -u weforge-seed-observatory@stats.service`) and leaves the
previous file in place, so health checks should judge freshness by the
file's `generatedAt`, not by its presence alone. Stopping a run, or its
timeout, sends SIGTERM: the run leaves the previous file in place, writes
`observatory: interrupted` and is ended by the signal, unless it had already
committed to publishing, in which case it publishes and exits 0.
