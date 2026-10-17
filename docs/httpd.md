# radicle-httpd on the seed node

The seed serves Radicle's read-only HTTP API, radicle-httpd, alongside its
node. [weforge.build](https://weforge.build) reads repositories through it, and
anyone can read them at `seed.weforge.build/api/v1`. HTTPD is part of the seed
node: it runs as the node runs, opens the node's profile and asks the node for
its status over the node's own control socket. It has no identity of its own.

## Why HTTPD runs as part of the node

A Radicle profile is a key pair and the storage beside it, and the node writes
that storage for itself. Packs it fetches from other nodes are readable only by
their owner. A service that reads the profile as anything other than the node
cannot read what the node fetched, so it fails on every repository the node
updates after the service was set up. Running HTTPD as the node removes that
boundary: it reads whatever the node stores, whatever modes the node gives its
files, and needs no grants, no Git safe-directory list and no status relay.

Running as the node also gives HTTPD the node's reach on the host, and two
limits contain it. The first is the sandbox's mounts: the systemd sandbox
mounts the profile read-only and masks the private key file, so HTTPD reads
repositories, configuration and the public key but writes nothing to the
profile itself. A mask hides a path, not a file. On an OSTree host, such as
Fedora CoreOS, `/var`, and `/srv` with it, is mounted from the physical root
at `/sysroot`, where the key appears again, so the unit masks `/sysroot` as
well.

The second is a user namespace. `PrivateUsers=yes` runs HTTPD in one of its
own, with the node's account mapped to itself. Its file access is unchanged,
but the kernel refuses it every ptrace-checked access to processes outside
that namespace, the node and the worker included. HTTPD therefore cannot open
the key through the running node's `/proc/PID/root`, the node's own view of
the filesystem, or read the node's memory through `/proc/PID/mem`. The
registry and observatory run the same way.

HTTPD reaches the node's control socket, which it needs for the node's status.
That socket also accepts commands, so a compromised HTTPD could make the node
seed, unseed, connect, fetch or stop, and running as the node it can signal it.
An operator who finds the seed changed re-applies what is registered with
[`registry restore`](registry.md#back-up-and-restore). The registry and
observatory are kept off the socket, which they do not need; the worker uses it
to seed and fetch.

## Installation

This example targets Radicle 1.10.3 and radicle-httpd 0.28.0 on the
[supported environment](compatibility.md#supported-environment). Perform the
procedure as root in a disposable VM before adapting it to a host. Install the
Radicle executables as `/opt/radicle/bin/{rad,radicle-node,git-remote-rad}` and
the HTTP daemon as `/opt/radicle-httpd/bin/radicle-httpd`, each from its
[pinned archive](compatibility.md#pinned-public-prerequisites), verified as
that section describes.

The example units use these deliberately non-production values:

- `radicle-node-example`, which the node and HTTPD run as;
- profile `/srv/radicle-example`; and
- HTTP listen address `127.0.0.1:8080`.

WeForge's seed runs as `seed` with profile `/var/lib/radicle`, as the
[registry guide](registry.md#install) describes. Substitute values consistently
in both units. This guide does not configure a firewall, TLS, a reverse proxy,
backups or repository policy, and it leaves the node listener on TCP 8776 to
the operator.

Create `radicle-node-example` and the node's profile, then initialize only that
profile. This creates the node's key pair and configuration:

```sh
useradd --system --user-group --home-dir /nonexistent \
  --shell /usr/sbin/nologin radicle-node-example
install -d -o radicle-node-example -g radicle-node-example -m 0700 \
  /srv/radicle-example
runuser -u radicle-node-example -- env \
  RAD_HOME=/srv/radicle-example RAD_PASSPHRASE= \
  /opt/radicle/bin/rad auth --alias radicle-example
```

Install the two example units unchanged, verify them, and start the node, then
HTTPD:

```sh
install -o root -g root -m 0644 examples/systemd/radicle-node.service \
  examples/systemd/radicle-httpd.service /etc/systemd/system/
systemctl daemon-reload
systemd-analyze verify --man=no /etc/systemd/system/radicle-node.service \
  /etc/systemd/system/radicle-httpd.service
systemctl enable --now radicle-node.service
until test -S /srv/radicle-example/node/control.sock; do sleep 0.2; done
systemctl enable --now radicle-httpd.service
```

A queued systemd start is not proof that a service initialized; also check
`systemctl is-active radicle-node.service radicle-httpd.service` and their
journals. `curl -s http://127.0.0.1:8080/api/v1/node` reports the node's ID
and `"state": "running"`. HTTPD must run in a user namespace other than the
host's:

```sh
pid=$(systemctl show -P MainPID radicle-httpd.service)
test "$pid" -gt 0 &&
  test "$(readlink "/proc/$pid/ns/user")" != "$(readlink /proc/1/ns/user)" &&
  echo 'HTTPD runs in a user namespace of its own'
```

## Native test

`cargo test -p seed-httpd --test httpd -- --ignored` runs HTTPD on a
disposable node's profile with the pinned binaries named by `WEFORGE_RAD_BIN`
and `WEFORGE_HTTPD_BIN`. The node fetches a repository from a second node after
HTTPD started; HTTPD must serve it and a later update, report the node and its
configuration, and follow the node through a stop and restart.

## Upgrade and removal

For an upgrade, stage the new HTTPD binary and the reviewed units, run
`systemd-analyze verify`, replace the installed files, run
`systemctl daemon-reload` and restart HTTPD. Restart the node only when its
binary or configuration changed. Rehearse the upgrade on a disposable VM
installed from this example before making it on a host.

To remove HTTPD without touching the node or its data:

```sh
systemctl disable --now radicle-httpd.service
rm -f /etc/systemd/system/radicle-httpd.service
systemctl daemon-reload
```

Do not remove `/srv/radicle-example`, its repositories, configuration or keys
as part of removing HTTPD.
