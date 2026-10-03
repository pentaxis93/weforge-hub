# Read-only Node Status Bridge Contract

## Boundary

`radicle-status-bridge`, built by the `status-bridge` package, connects one
AF_UNIX client on file descriptor `0` to an administrator-selected Radicle node
control socket. It serves one request and then exits. The bridge exposes only
the native `status` and `config` RPCs; native repository browsing and every
other node operation remain outside this socket.

The bridge's isolation claim is deliberately bounded. The helper validates and
reconstructs protocol messages, while operating-system permissions isolate the
node control socket, bridge socket, keys, configuration, and repository data.
Operators configure the service accounts, installation paths, socket ownership,
modes, and access-control lists at the installation boundary.

## Request protocol

The client sends one newline-terminated JSON frame. The bridge reads at most
1,025 bytes and requires the first frame to end within the 1,024-byte request
limit. The JSON value must be an object containing exactly one member named
`command`, whose value is exactly `status` or `config`. Duplicate members,
malformed JSON, other JSON types, unknown or additional members, other command
values, oversized frames, and frames without a newline are rejected.

The accepted object is serialized into a fresh JSON message and terminated with
one newline before it is sent upstream. Client bytes are never passed through.
This reconstruction prevents trailing client data from becoming another native
command. A valid first frame may succeed; any trailing frames are discarded
when the one-request helper exits and are never forwarded.

`--upstream PATH` is an administrator option selecting the node control socket.
It is fixed in the installed service configuration and is never accepted as a
request member or selected by a client.

## Response protocol

For an allowed request, the bridge opens one AF_UNIX connection to the configured
upstream, sends the reconstructed request, and reads one newline-terminated JSON
response of no more than 65,536 bytes. Malformed JSON, a missing newline, or a
response longer than 65,536 bytes is rejected. A valid response is returned to
the client byte-for-byte, including its terminating newline.

## Timeouts, failures, and lifetime

Client reads and upstream connect, send, and receive I/O use two-second socket
timeouts. These are per-I/O bounds, not a promise that the installed service's
total process lifetime is two seconds. Service lifetime and any stronger total
deadline are operator-controlled installation concerns.

Validation happens before the upstream connection. Rejected client requests do
not contact the node. Protocol violations, timeouts, and socket errors produce
no successful response and no reply on the connection. The CLI writes one
line, `radicle-status-bridge: <reason>`, to standard error and exits `1`; a
successful native response is written on the connected socket and the CLI
exits `0`. An unknown option, or `--upstream` without a path, writes the same
form of line and exits `2`. `--help` writes usage to standard output and
exits `0`.

The bridge is a responder in the [program conventions](conventions.md)'
sense. It keeps the default signal dispositions: SIGINT or SIGTERM ends it by
that signal, with nothing written and no reply sent.

## Installation boundary

Build the bridge in release mode and install it at the stable service entry
point. It is independently installable and has no runtime dependency on the
registry:

```sh
CARGO_BUILD_JOBS=2 cargo build --locked --release --bin radicle-status-bridge
install -d -o root -g root -m 0755 /usr/local/libexec/weforge-seed
install -o root -g root -m 0755 target/release/radicle-status-bridge \
  /usr/local/libexec/weforge-seed/radicle-status-bridge
/usr/local/libexec/weforge-seed/radicle-status-bridge --help
```

The operator chooses the bridge account, client account, profile location,
bridge socket, node socket, units, and permissions. For example, an installation
might use accounts `radicle-node-example` and `radicle-http-example`, profile
`/srv/radicle-example`, and bridge socket
`/run/radicle-status-example/control.sock`. The installation section of the
[status bridge guide](../docs/status-bridge.md#target-system-installation)
documents the accounts, units, and ACLs that enforce this boundary.
