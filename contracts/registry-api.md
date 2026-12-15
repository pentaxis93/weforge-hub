# Registry API contract

The registry API is WeForge's public interface for registering a repository
and removing it again, and for reading service nodes and entitlements. A
current delegate of the repository proves who they are by signing a one-time
challenge with their Radicle Ed25519 key. `registry serve` verifies that
signature and records the request in the registry's ledger. The registry's
worker then fetches and verifies the repository, or unseeds it and deletes
its storage.

This contract binds servers and clients. The [registry contract](registry.md)
defines the ledger, the operations the API calls, and the status and service
fields it returns. The [`weforge-registry-api`](../crates/registry-api/)
crate implements this contract's constants, paths, signed text,
`Authorization` header, signatures, reply bodies and codes, for `registry
serve` and the `weforge` client alike.

## Transport

Clients use `https://<host>/registry/v1`, where `<host>` is the seed's public
host; WeForge's is `seed.weforge.build`. A registry also answers its
discovery document at `https://<host>/registry`, outside the versioned prefix.
TLS ends at the host's reverse proxy, which holds a publicly trusted
certificate, so clients use their system trust roots. `registry serve` speaks
plain HTTP/1.1 on a loopback address. Requests from the internet must reach it
only through that proxy. Any local process can connect to the loopback address
and set `X-Forwarded-For` itself, so the listener must never be exposed beyond
the host, and local users are trusted.

Every response has a JSON object body and `Cache-Control: no-store`.

## Discovery

`GET /registry` answers `200` with the discovery document:

```json
{"service":"registry","version":"0.1.0-dev","commit":"1b7605c69ec770223971786978f7e85225016da1","contracts":["weforge-registry-v1"]}
```

- `service`, `version` and `commit` are those of the service's
  [version line](conventions.md#the-version-line). `commit` carries
  `-dirty` when the build did, and is null when the build knows no
  commit. They are for people and operators; a client decides nothing
  from them.
- `contracts` lists every wire contract the server serves, in no
  meaningful order. A client looks for its own by exact string.
- `services`, added after the first four, advertises the WeForge services
  that report on this seed's repositories:

  ```json
  {"service":"registry","version":"0.2.0","commit":"1b7605c69ec770223971786978f7e85225016da1","contracts":["weforge-registry-v1"],"services":{"pages":{"status":"https://pages.weforge.build/status/"},"releases":{"status":"https://releases.weforge.build/status/"}}}
  ```

  Each key is a service's name in WeForge: the stem of the
  `.weforge/<name>.toml` file that turns the service on: `pages` for WeForge
  Pages and `releases` for WeForge's releases service. Its value is an object of the service's public addresses.
  `status` is where the service publishes one status document per
  repository under the [service status contract](service-status.md), an
  `https://` URL ending in `/`. A seed that advertises no service omits
  `services`, and a client reads its absence as no service. A client
  ignores a service and an address it does not know, and nothing in
  `services` stops it reading the rest of the document: an entry it cannot
  read as a service's addresses, such as one whose `status` is not a string,
  is left out, and a `services` that is not an object reads as none.

The document lives outside `/registry/v1` so that it outlives v1, and it
has its own evolution rule, stricter than v1's: every client of every
future contract reads it, so its members are never renamed, removed or
retyped. Members may be added, and a client ignores members it does not
know. Only the exact path answers: `/registry/` is `404
invalid-request`, any method but `GET` and `HEAD` `405 invalid-request`,
and a query or a non-empty body `invalid-request`. It reads neither the
ledger nor the profile, so it answers while they cannot be read.

## Endpoints

| Request | Authentication | Purpose |
| --- | --- | --- |
| `POST /registry/v1/challenges` | none | Issue a challenge. |
| `PUT /registry/v1/repositories/{rid}` | signed | Add the repository. |
| `DELETE /registry/v1/repositories/{rid}` | signed | Remove the repository. |
| `GET /registry/v1/repositories/{rid}` | none | Report the repository's status. |
| `GET /registry/v1/services/{service}` | none | Report the service's node and entitled repositories. Added within v1. |

`{rid}` is the canonical `rad:z…` RID; a percent-encoded colon is decoded
first. Every other path answers `404` and every other method `405`, both with
`invalid-request`. The `GET` endpoints, discovery included, also answer
`HEAD` as they answer `GET`, with the same status and headers and no body;
on the challenges path, which has no `GET`, `HEAD` is `405`. Challenge, add
and remove requests have no body; a non-empty body is `invalid-request`.

### Issue a challenge

`POST /registry/v1/challenges` answers `201`:

```json
{"challenge": "<64 lowercase hexadecimal digits>", "expires_in": 60}
```

The challenge is 32 random bytes. It is valid for 60 seconds and for exactly
one signed request. The server bounds the number of outstanding challenges
and answers `503 busy` when the challenge store is full. A restart forgets
every outstanding challenge.

### Add and remove

A signed `PUT` answers `200` with `{"rid", "signer", "registered", "added"}`,
and a signed `DELETE` answers `200` with
`{"rid", "signer", "registered", "removed"}`. `signer` is the NID that signed.
`registered` is true when the repository's registration is complete, so a new
add answers `registered: false`: the seed has not yet verified it. `added` and
`removed` report whether this request changed the ledger, so adding a
registered repository, repeating one's own pending add, or removing an
unregistered repository succeeds without change.

The registry accepts an add without checking delegation. The seed later
fetches the repository and completes the registration only if the signer is one
of its current delegates and the repository is public. It verifies only the
signer of the pending add, so while one signer's add of a repository is
unverified, an add by any other signer fails with `409 unverified-add`. Without
that refusal, a non-delegate's pending add would turn a delegate's add into a
no-op, and the seed would then reject the registration when it rejected the
non-delegate. The refused client polls the status until `pending` is null, then
sends the add again with a new challenge. A repeated add by the signer whose
add is pending succeeds without change.

A remove is authorized immediately, against the delegates in the seed's own
copy of the repository's identity. For a repository with a ledger row, pending
work is checked first: while an add is unverified the remove fails with
`409 unverified-add`, and while other work is pending with
`409 reconciliation-pending`. Otherwise a signer who is not a current delegate
gets `403 not-delegate`.

An accepted request returns before the seed has fetched or deleted anything.
Poll the status until `pending` is null:

- `registered: true` after an add that answered `added: true`: the add was
  verified. The seed fetched the repository, and the identity document in its
  copy names the signer as a delegate and makes the repository public.
  Verification does not show which branches or commits arrived; the status's
  `delegates` lists the branch tips the seed holds for each delegate;
- `registered: false` and `added_at: null` after an add: the add was rejected,
  because the signer was not a delegate or the repository was not public, or
  because it was still unverified seven days after it was requested. A rejected
  add is unseeded and its storage deleted;
- `registered: false` after a remove: the seed has deleted it.

An add that answered `added: false` found the repository already registered,
or its registration already pending. It changed nothing and checked nothing
about its signer. Unless the registration is that signer's own earlier add,
still pending, the status that follows says nothing about whether the signer is
a delegate.

### Status

`GET /registry/v1/repositories/{rid}` answers `200` with exactly `registered`,
`added_at`, `pending`, `seeding`, `delegates` and `url`, shaped as in
the registry contract's [status envelope](registry.md#result-envelopes).
`url` is the repository's page on the public Explorer,
`<explorer>/nodes/<host>/<rid>`, where `<explorer>` is the service's configured
Explorer origin and defaults to `https://<host>`. WeForge's is
`https://weforge.build/nodes/seed.weforge.build/<rid>`.

Status takes no query; a request with a non-empty query is `invalid-request`.
Status and service reads share a bounded pool of concurrent slots. When the
pool is full, the server answers `503 busy`.

### Services endpoint

`GET /registry/v1/services/{service}` answers `200` for `ci` with:

```json
{"service":"ci","node":"did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","repositories":["rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr"]}
```

`node` is always present: a `did:key:` string carrying a canonical NID, or
null when unset. `repositories` lists the entitled RIDs whose registration
is complete, in RID order: the `Rid` type's own ordering by the identifier's
bytes. This differs from text order when two RIDs encode to different
lengths. The list is empty when none qualifies.

A `{service}` other than the known name `ci` is `404 invalid-request`.
A non-empty query is `invalid-request`, and any method but `GET` and
`HEAD` is `405 invalid-request`, as for status. The response carries
`Cache-Control: no-store`. Service reads share the status read pool and
answer `503 busy` when all its slots are occupied. Each request opens the
existing ledger through a read-only connection.

## Signed requests

### Authorization header

```text
Authorization: WeForge-SSHSIG challenge="<hex>", signature="<base64>"
```

The grammar is exact: this scheme, then these two parameters in this order,
each once, separated by a comma and one space, with quoted values. `challenge`
is the issued challenge. `signature` is the canonical padded base64 of the
binary SSHSIG signature, which is the text between the armour lines of the PEM
that `ssh-keygen -Y sign` writes, joined without line breaks. The value is at
most 2 KiB. A missing, repeated or malformed header is `invalid-request`.

### Signed text

The client signs five lines of ASCII, each ending in one LF:

```text
weforge-registry-v1
host seed.weforge.build
action add
rid rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c
challenge 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08
```

`host` is the seed's public host, `action` is `add` for `PUT` and `remove` for
`DELETE`, `rid` is the path's RID, and `challenge` is the header's challenge.
The server builds `host` from its own configuration, never from the request,
so a signature made for another deployment does not verify.

### Signature

The signature is an OpenSSH SSHSIG signature in namespace
`registry-v1@weforge.build` with hash SHA-512, made by an Ed25519 key. The
signer's NID is that key; no separate NID is sent. The decoded signature must
be exactly one SSHSIG structure in its canonical encoding, as `ssh-keygen`
writes it; trailing bytes or any other encoding is `bad-signature`. A client
can sign with its Radicle key through
`ssh-keygen -Y sign -n registry-v1@weforge.build`, and anyone can check a
request with `ssh-keygen -Y verify`.

### Server order

For a signed request the server, in order:

1. validates the body, the RID and the header grammar (`invalid-request`,
   `invalid-rid`);
2. reserves a slot in the bounded pool shared by add and remove, or answers
   `503 busy`
   without spending the challenge;
3. spends the challenge; an unknown, spent or expired challenge is
   `invalid-challenge`, and the three cases are indistinguishable;
4. verifies the signature over the text it rebuilds (`bad-signature`); the
   challenge stays spent;
5. calls the registry's add or remove with the verified signer.

## Errors

A failure answers with:

```json
{"error": {"code": "not-delegate", "message": "…", "retryable": false}}
```

A server sends as `code` one of the registry contract's
[closed codes](registry.md#closed-errors) or one of the API's own
`invalid-request`, `invalid-challenge`, `bad-signature` and `busy`. A client
also accepts a code it does not know, since later servers may add codes (see
[Evolution](#evolution)). `message` is for people. Clients act on `code`, or
on the HTTP status for a code they do not know, and on `retryable`.

| HTTP | Codes | Retryable |
| --- | --- | --- |
| 400 | `invalid-request`, `invalid-rid` | no |
| 401 | `invalid-challenge` | yes, with a new challenge |
| 401 | `bad-signature` | no |
| 403 | `not-delegate` | no |
| 404, 405 | `invalid-request` | no |
| 409 | `unverified-add`, `reconciliation-pending` | yes |
| 503 | `busy`, `migration-pending` and every other retryable registry contract code | yes |
| 500 | every other non-retryable registry contract code | no |

A code in its own row takes that row's status. A `401` also carries
`WWW-Authenticate: WeForge-SSHSIG`.

## Evolution

The seed and installed clients are released independently, in either order,
so the contract evolves within `/registry/v1` only in ways that break neither:

- **Servers.** A server sends exactly the members its version of this contract
  lists.
- **Baseline members.** Every member of this contract's replies belongs to the
  v1 baseline unless this contract marks it as added within `/registry/v1`;
  no member is marked so far. That includes the members of the status's
  parts, which the registry contract lists. Baseline members stay required. A
  nullable one, such as `pending`, `seeding` or `added_at`, is always present,
  as `null` or a value.
- **Added members.** A member added within `/registry/v1` is marked as added
  in this contract, even one inside a status part the registry contract
  defines, and is optional to clients. A client accepts its absence, which
  means the server predates it.
- **Added endpoints.** An endpoint added within `/registry/v1` is marked as
  added in the endpoint table. A server that predates it answers `404`, and a
  client that requests it accepts that. Its reply's members arrived with it
  and are its baseline. `GET /registry/v1/services/{service}` is added
  within v1; its three reply members, `service`, `node` and `repositories`,
  are its baseline, fixed in `service-ci.json` and `service-ci-unset.json`.
- **Codes are open.** `error.code` is an open value space, and a server may
  add codes within `/registry/v1`. A client acts on an unknown error code by
  its HTTP status and `retryable`.
- **Other enumerations are closed.** `policy`, `scope` and the signed text's
  `action` are closed. A new value for any of them needs a new version.
- **Breaking changes.** Renaming or removing a member, changing its type or
  meaning, or making an added member required needs a new version.
- **Unknown members.** A client ignores members it does not know.

The v1 baseline is fixed as literal replies in
[`crates/registry-api/tests/v1/`](../crates/registry-api/tests/v1/), one
reply per file, which `tests/v1.rs` holds the server's and the client's
types to. `cargo xtask check-versions` fails a patch that edits or deletes
a file already on `main`; a new file is how an addition fixes its own
baseline. The rest of the contract is held by these tests:

| Part of the contract | Tests |
| --- | --- |
| The signed text, byte for byte | `request.rs`: `signed_text_matches_the_contract_example_byte_for_byte` |
| The signature and its interoperation with `ssh-keygen` | `signature.rs`'s tests; `tests/ssh_keygen.rs` |
| The `Authorization` header's grammar and limit | `authorization.rs`'s tests |
| Each code's HTTP status and retryability, and unknown codes | `code.rs`'s tests; `v1.rs`'s `an_unknown_error_code_is_kept` |
| The service reply, with a node and with an unset node | `v1/service-ci.json`, `v1/service-ci-unset.json` and `v1.rs` |
| Each reply's members and their order | `reply.rs`: `every_reply_serializes_exactly_the_contracts_members_in_order` |
| Paths, methods, statuses, bodies and `Cache-Control` as served | the registry's `src/http/api.rs` tests and `tests/http.rs` |
| The client against the server's own router | `crates/weforge/tests/registry_contract.rs` |

A breaking change these cannot see, a change of meaning with the same
shape, is caught only in review.

## Audit line

Each signed request writes one compact JSON line to the service's stderr once
the request has been fully handled, including a request whose client
disconnected before the response could be sent. The line has exactly these
members:

- `event`: `registry-request`;
- `via`: `http` for this service's requests, and `cli` for the `registry`
  program's `add` and `remove` commands;
- `action`: `add` or `remove`;
- `rid`: the path's RID as given, or null when it is longer than 128 bytes or
  the path cannot be decoded, so a client cannot make the line large;
- `signer_nid`: the signer's NID, or null unless the signature verified;
- `ok` and `error_code`: the request's result;
- `client`: the address in the `X-Forwarded-For` header the proxy set, when
  that header holds exactly one IP address, and otherwise null; always null
  for `via` `cli`;
- `user_agent`: the request's `User-Agent` header when it is one header of
  1 to 128 bytes of printable ASCII, and otherwise null, so a client cannot
  make the line large; always null for `via` `cli`.

Both paths write these members in this order, so one journal query finds every
request and `via` says which path it came through.

## Service

```text
registry --ledger PATH --rad-home PROFILE serve --listen ADDR --public-host HOST [--explorer-url URL] [--pages-status-url URL] [--releases-status-url URL]
```

Every path is explicit; `RAD_HOME` is ignored. The ledger must already exist.
A version-1 ledger awaiting `registry migrate` is the one ledger error the
service starts through: it writes `registry-listening` and answers every
request that opens the ledger with `503 migration-pending` until the
operator migrates. Discovery and challenges remain available. Every other
ledger error stops it before it listens.

`PROFILE` must be a directory, and `HOST` must be a lowercase hostname.
`--explorer-url` is the Explorer origin for status links: exactly `https://`
and a lowercase hostname, with no port, path (not even `/`), query or
fragment. Without it, status links use `https://HOST`. The signed text always
uses `HOST`, never the Explorer. `--pages-status-url` is WeForge Pages' status
address, which the discovery document advertises as
`{"services":{"pages":{"status":URL}}}`: exactly `https://`, a lowercase
hostname and a path that starts and ends in `/`, such as
`https://pages.weforge.build/status/`, whose segments are non-empty runs of
letters, digits, `-`, `.`, `_` and `~` other than `.` and `..`, with no port,
userinfo, query or fragment. `--releases-status-url` is the releases
service's status address, such as `https://releases.weforge.build/status/`,
under the same rules, advertised as `{"services":{"releases":{"status":URL}}}`.
Each is advertised only when given, and without either the discovery document
has no `services`.

A command-line error for a command line that names `serve`, such as an
unknown or missing option or a value that does not parse as its type (`ADDR`
must be a socket address), writes a plain error message beginning `error: ` to
stderr, with usage for an unknown or missing option, and exits 2 without a
JSON line. Once the arguments parse,
every failure before the service listens, including a missing ledger, a host
or URL that fails validation and an address it cannot bind, writes
`{"event":"registry-failed","error":"<message>"}` to stderr and exits 1. Once
listening, the service writes
`{"event":"registry-listening","address":"<addr>","version":"<version>","commit":"<commit>"|null}`
to stderr, with the version and commit `GET /registry` reports. SIGTERM or
SIGINT ends it with exit status 0. It is a service in the
[program conventions](conventions.md)' sense: it handles both signals before
anything can fail, so a signal that follows a failure does not replace the
`registry-failed` event and its exit status 1. A signal that arrives during
a startup that succeeds stops the service as soon as it would have begun
serving. The service reads the profile and writes
only the ledger; a ledger removed while it runs is refused with
`ledger-failed` and never recreated. It never runs `rad`. `--rad`, which the
program's other commands use, is accepted and ignored.
