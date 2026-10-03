# Read-only node status bridge

`radicle-status-bridge` lets radicle-httpd read the node's native `status` and
`config` RPCs without access to its administrative socket. A socket activator
supplies one connected AF_UNIX client socket as standard input; the helper
handles one request and exits. The `status-bridge` package builds this Rust
binary with only the standard library and `serde_json`. It can be installed
independently of the registry.

The exact behavior is specified in
[`contracts/node-status-bridge.md`](../contracts/node-status-bridge.md).

## Protocol and limits

A client sends one newline-terminated JSON object containing exactly one
`command` member:

```json
{"command":"status"}
```

`status` and `config` are the complete allowlist. The request must end within
1,024 bytes. The bridge rejects malformed JSON, duplicate members, additional
members, other JSON types, unrecognized commands, oversized requests, and
requests without a newline before it opens the node socket.

For an accepted request, the bridge constructs fresh JSON from the validated
object and forwards that reconstruction. It never passes client bytes through.
Only the first frame is handled: a valid first frame can succeed, while any
trailing frames are discarded when the helper exits and never reach the node.

The native node response must be newline-terminated JSON no longer than 65,536
bytes. A valid response is returned byte-for-byte. Invalid framing or JSON is a
failure and is not presented to the client as a successful reply.

Client and upstream socket I/O each have a two-second timeout. That is a
per-I/O timeout, not a two-second bound on the helper's entire service lifetime.
The service manager remains responsible for any total runtime limit.

## Administrator-selected upstream

The default node control socket is
`/var/lib/radicle/node/control.sock`. Administrators can select another path in
the installed service command:

```sh
/usr/local/libexec/weforge-seed/radicle-status-bridge \
  --upstream /srv/radicle-example/node/control.sock
```

`--upstream` is an administrator-fixed option. It is not a request field and
cannot be selected by a client. Invoke `--help` from a shell; normal operation
requires a connected AF_UNIX socket on file descriptor `0`.

Socket or protocol failures write `radicle-status-bridge: <reason>` to standard
error and exit `1`; search the journal for that prefix. An unknown option
exits `2`. A successful request sends the native response on the connected
socket and exits `0`.

## Security boundary

The bridge is a protocol filter, not a complete security boundary by itself.
Its bounded claim is that it reconstructs and forwards one exact `status` or
`config` request, with bounded frames and socket timeouts. Native repository
browsing, mutation RPCs, shell access, keys, configuration files, repository
storage, and the original node control socket are outside the bridge socket.

Operating-system permissions enforce the rest of the isolation. The deployed
accounts, parent-directory ownership, socket modes, service units, and ACLs must
allow the client account to reach only the bridge while the helper account can
reach the upstream node socket. For example, an operator might use
`radicle-node-example` for the node, `radicle-http-example` for the client,
`/srv/radicle-example` for the profile, and
`/run/radicle-status-example/control.sock` for the bridge.

## Isolated installation

Build only the bridge, install it into a temporary prefix, and verify its CLI
without the registry:

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --release --bin radicle-status-bridge
install_prefix=$(mktemp -d /tmp/weforge-seed-status.XXXXXX)
install -Dm755 target/release/radicle-status-bridge \
  "$install_prefix/libexec/weforge-seed/radicle-status-bridge"
test ! -e "$install_prefix/libexec/weforge-seed/registry"
"$install_prefix/libexec/weforge-seed/radicle-status-bridge" --help
```

That temporary-prefix example demonstrates that this one binary is independently
installable. The systemd installation below uses the project's stable,
root-owned entry point at
`/usr/local/libexec/weforge-seed/radicle-status-bridge`.

## Target system installation

This example targets Radicle 1.10.3 and `radicle-httpd` 0.28.0 on the
environments named in [`compatibility.md`](compatibility.md), which also
describes the qualification procedure. The example requires systemd
socket activation, Git, `runuser` from util-linux, and
`setfacl`/`getfacl` from the ACL tools package. Perform the procedure as root in
a disposable VM before adapting it to a host. Install verified Radicle
executables as `/opt/radicle/bin/{rad,radicle-node}` and the verified HTTP
daemon as `/opt/radicle-httpd/bin/radicle-httpd`. If an operator uses other
binary paths, edit the example units and commands consistently; no tool source
change is needed.

The example uses these deliberately non-production values throughout:

- node account `radicle-node-example`;
- HTTP account `radicle-http-example`;
- profile `/srv/radicle-example`;
- native node socket `/srv/radicle-example/node/control.sock`;
- bridge socket `/run/radicle-status-example/control.sock`;
- release-binary installation `/usr/local/libexec/weforge-seed`; and
- HTTP listen address `127.0.0.1:8080`.

You may substitute all of them, but keep the account, path, ACL, environment,
and unit values consistent. Decide separately whether and how the node listener
on TCP 8776 is exposed. This guide does not configure a firewall, TLS, a reverse
proxy, backups, repository policy, or SELinux/AppArmor policy.

### Install accounts, tools, and profile

From a reviewed checkout, create non-login service accounts and root-owned
installation directories:

```sh
useradd --system --user-group --home-dir /nonexistent \
  --shell /usr/sbin/nologin radicle-node-example
useradd --system --user-group --home-dir /nonexistent \
  --shell /usr/sbin/nologin radicle-http-example
install -d -o radicle-node-example -g radicle-node-example -m 0700 \
  /srv/radicle-example
install -d -o radicle-http-example -g radicle-http-example -m 0700 \
  /var/lib/radicle-http-example
CARGO_BUILD_JOBS=2 cargo build --locked --release --offline \
  --bin radicle-status-bridge
install -d -o root -g root -m 0755 /usr/local/libexec/weforge-seed
install -o root -g root -m 0755 target/release/radicle-status-bridge \
  /usr/local/libexec/weforge-seed/radicle-status-bridge
/usr/local/libexec/weforge-seed/radicle-status-bridge --help
```

If either account already exists, do not blindly run `useradd`; first verify
its primary group, non-login shell, and absence of privileged memberships.
Keep `/usr/local/libexec/weforge-seed` and every installed binary root-owned and not
group- or world-writable.

Initialize only the selected example profile. This creates the private/public
key pair and configuration; it must not point at another `RAD_HOME`:

```sh
runuser -u radicle-node-example -- env \
  RAD_HOME=/srv/radicle-example RAD_PASSPHRASE= \
  /opt/radicle/bin/rad auth --alias radicle-example
chmod 0600 /srv/radicle-example/keys/radicle
```

Install the complete example units, verify them, and start only the node so it
creates its state directories and native socket:

```sh
install -o root -g root -m 0644 examples/systemd/radicle-node.service \
  examples/systemd/radicle-httpd.service \
  examples/systemd/radicle-status.socket \
  'examples/systemd/radicle-status@.service' /etc/systemd/system/
systemctl daemon-reload
SYSTEMD_UNIT_PATH=/etc/systemd/system:/run/systemd/system:/usr/local/lib/systemd/system:/usr/lib/systemd/system \
  systemd-analyze verify --man=no radicle-node.service radicle-httpd.service \
  radicle-status.socket 'radicle-status@.service'
systemctl enable radicle-node.service radicle-status.socket \
  radicle-httpd.service
systemctl start radicle-node.service
```

Wait for `/srv/radicle-example/node/control.sock` to appear before continuing.
A queued systemd start is not proof that the node successfully initialized;
also check `systemctl is-active radicle-node.service` and its journal.

### Apply the filesystem boundary

The HTTP account receives traversal without directory listing at the profile
and keys directory, read access to the public key and configuration, and
read/traversal ACLs on repository storage and the indexes HTTPD consumes.
Default directory ACLs give newly created content the same read boundary. It
receives no write ACL, and other accounts lose all access to that data,
including content the node creates later:

```sh
setfacl -m u:radicle-http-example:--x \
  /srv/radicle-example /srv/radicle-example/keys
setfacl -m u:radicle-http-example:r-- \
  /srv/radicle-example/config.json \
  /srv/radicle-example/keys/radicle.pub
for path in storage cobs node; do
  setfacl -R -m u:radicle-http-example:r-X,o::--- \
    "/srv/radicle-example/$path"
  find "/srv/radicle-example/$path" -type d \
    -exec setfacl -m d:u:radicle-http-example:r-x,d:o::--- {} +
done
setfacl -b /srv/radicle-example/node/control.sock
chmod 0600 /srv/radicle-example/keys/radicle \
  /srv/radicle-example/node/control.sock
```

Do not add an HTTP ACL to the private key or native socket. The bridge helper
runs as the node account so it can connect upstream, while
`InaccessiblePaths=/srv/radicle-example/keys` prevents the helper process from
reading node keys. The HTTPD unit additionally mounts the complete profile
read-only and hides the private key.

HTTPD's Git library requires one exact safe-directory entry for every stored
repository owned by the node account. A wildcard is not sufficient for all Git
library versions. Regenerate the root-owned file after adding repositories:

```sh
safe_config=$(mktemp /tmp/radicle-http-example-gitconfig.XXXXXX)
while IFS= read -r repository; do
  git config --file "$safe_config" --add safe.directory "$repository"
done < <(find /srv/radicle-example/storage -mindepth 1 -maxdepth 1 \
  -type d -name 'z*' -print | sort)
install -o root -g root -m 0644 "$safe_config" \
  /var/lib/radicle-http-example/.gitconfig
rm -f "$safe_config"
```

`HOME` and `GIT_CONFIG_GLOBAL` in `radicle-httpd.service` both select that
file. An empty repository store may produce an empty file; populate and
regenerate it before serving a repository.

Start the socket before HTTPD, then verify all three services:

```sh
systemctl start radicle-status.socket
systemctl start radicle-httpd.service
systemctl is-active radicle-node.service radicle-status.socket \
  radicle-httpd.service
stat -c '%U:%G %a %n' /srv/radicle-example/keys/radicle \
  /srv/radicle-example/node/control.sock \
  /run/radicle-status-example /run/radicle-status-example/control.sock
getfacl -p /srv/radicle-example/keys/radicle \
  /srv/radicle-example/node/control.sock
```

The private key and native socket must be mode `0600` without an HTTP-account
ACL. The bridge directory must be root-owned mode `0755`, while the bridge
socket must be owned by `radicle-http-example` and mode `0600`.

### Verify allowed, denied, and bounded behavior

The VM integration suite uses real `runuser` calls. It first proves owner
access, then proves that the HTTP account cannot read the private key, write
configuration or repository storage, connect to the native socket, or
unlink/replace the bridge socket. It also proves HTTP repository/public
key/config reads, both allowed bridge commands, rejection without state change,
the five-second total helper lifetime, one upstream request, process cleanup,
and the live 32-connection ceiling.

While the node is stopped, HTTPD stays active but answers `/api/v1/node` with
HTTP 500. A clean node shutdown removes the SQLite write-ahead files beside
`node/node.db`, and the read-only HTTP account cannot recreate them. Treat that
response as the node being down; normal responses resume after the node
restarts. The suite verifies both the outage response and the recovery.

The test is intentionally opt-in:

```sh
CARGO_BUILD_JOBS=2 cargo test -p status-bridge --test installation
```

That command must report the installation test as ignored, explaining that
`WEFORGE_INSTALL_TEST=1`, root, and a disposable systemd VM are
required.
Release verification must treat that skip as failure, not success.

On a clean disposable systemd VM without outbound network access (see
[`compatibility.md`](compatibility.md)), before carrying out this installation,
run:

```sh
sudo env WEFORGE_INSTALL_TEST=1 \
  CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 \
  CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo test --locked --offline -p status-bridge --test installation \
  -- --ignored --exact documented_installation_boundary
```

It must fail because the example accounts, profile, units, and sockets do not
exist. After installation, the same command must report the one selected test
as passed.
The installation-boundary test includes client- and upstream-response
trickling; each accepted helper must be terminated by systemd within the
configured five seconds plus a two-second scheduling allowance even though
individual reads remain active. The helper's two-second socket timeout is only
a per-I/O bound and is not the total deadline.

Run the installed-unit verifier separately as evidence from the enforcing
environment:

```sh
sudo env \
  SYSTEMD_UNIT_PATH=/etc/systemd/system:/run/systemd/system:/usr/local/lib/systemd/system:/usr/lib/systemd/system \
  systemd-analyze verify --man=no radicle-node.service \
  radicle-httpd.service radicle-status.socket 'radicle-status@.service'
```

It must exit zero without diagnostics. For rejected clients, the helper exits
`1` and writes its reason to the journal. `SuccessExitStatus=1` prevents systemd
from classifying every invalid request as a broken service; it does not turn a
rejected request into a successful reply.

The node unit strips inherited ACLs from each newly created administrative
socket and restores mode `0600`. After any node restart, verify that enforced
result again before trusting HTTPD:

```sh
systemctl restart radicle-node.service
test -S /srv/radicle-example/node/control.sock
stat -c '%U:%G %a %n' /srv/radicle-example/node/control.sock
getfacl -p /srv/radicle-example/node/control.sock
systemctl restart radicle-status.socket radicle-httpd.service
sudo env WEFORGE_INSTALL_TEST=1 \
  CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 \
  CARGO_HOME=/root/.cargo RUSTUP_HOME=/root/.rustup \
  cargo test --locked --offline -p status-bridge --test installation \
  -- --ignored --exact documented_installation_boundary
```

The socket must still be node-owned mode `0600` with no HTTP ACL, the HTTP
account's native connect must still fail with permission denied, and the test
must pass again.

For diagnostics, inspect only local service state and journals:

```sh
systemctl status radicle-node.service radicle-status.socket \
  radicle-httpd.service
journalctl -u radicle-node.service -u radicle-httpd.service \
  --since '30 minutes ago'
journalctl -u 'radicle-status@*' --since '30 minutes ago'
ss -lntp
getfacl -p /srv/radicle-example /srv/radicle-example/storage \
  /srv/radicle-example/node/control.sock
```

### Upgrade and removal

For an upgrade, build and review the new release binary, stage it with the unit
files, run `systemd-analyze verify`, replace the installed files atomically, run
`systemctl daemon-reload`, and restart the bridge socket and HTTPD. Restart the
node only when its binary or configuration changed; whenever it is restarted,
repeat the native-socket ACL/mode check above. Regenerate exact Git
safe-directory entries after repository additions. Run the selected VM suite
before and after the service restarts.

To remove the integration without deleting durable state, stop and disable
HTTPD and the bridge first, then remove their units and installed bridge binary:

```sh
systemctl disable --now radicle-httpd.service radicle-status.socket
rm -f /etc/systemd/system/radicle-httpd.service \
  /etc/systemd/system/radicle-status.socket \
  '/etc/systemd/system/radicle-status@.service'
systemctl daemon-reload
rm -f /usr/local/libexec/weforge-seed/radicle-status-bridge
rmdir --ignore-fail-on-non-empty /usr/local/libexec/weforge-seed
```

Do not remove `/srv/radicle-example`, its repositories, configuration, or keys.
Remove the example node service or accounts only as a separate, reviewed data
retirement operation. Existing HTTP read ACLs and Git configuration are inert
after HTTPD is disabled, but may be removed separately if the node remains.
