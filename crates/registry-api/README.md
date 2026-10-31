# weforge-registry-api

The [WeForge](https://weforge.build) registry API as a Rust library: the
language the registry service and its clients share.

The registry API is WeForge's public interface for registering a repository
with the WeForge seed and removing it again. A delegate of the repository
proves who they are by signing a one-time challenge with their Radicle
Ed25519 key. The
[registry API contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/registry-api.md)
is the authority, and this crate implements it.

Two programs use the crate: `registry serve`, the service, and the `weforge`
command, a client. Its Rust interface is not yet a public API. Version 0.1.0
is released with the `weforge` command and is not published on crates.io.

## What the crate holds

- `CONTRACT`, the wire contract this crate speaks, and `DISCOVERY_PATH`
  and `Discovery`, the document at `GET /registry` in which a server names
  the contracts it serves and, in `ServiceAddresses`, the WeForge services
  the seed advertises; a client reads it before its first request;
- the constants and paths of `/registry/v1`;
- `signed_text`, the exact bytes a client signs;
- `sign` and `verify`, for the SSHSIG signature in the registry's namespace;
- `Authorization`, the `WeForge-SSHSIG` header;
- the reply bodies, such as `Status`, `Added` and `ErrorReply`; and
- `ErrorCode`, the closed set a server emits, and `ReceivedCode`, what a
  client reads.

It holds no HTTP client or server. Sending requests, asking for a new
challenge, polling and classifying replies belong to the client; routing and
challenge storage belong to the service.

## Example

A client asks the service for a challenge, signs the text that names the
action, and sends the signature in the `Authorization` header. The key stays
with the caller: `sign` passes the bytes to sign to a function the caller
supplies.

```rust
use weforge_registry_api::{
    Action, Authorization, Challenge, SignError, canonical_rid, repository_path, sign,
    signed_text,
};

/// The path and `Authorization` header of a request to add `rid`.
fn add_request<E>(
    rid: &str,
    challenge: Challenge,
    public_key: [u8; 32],
    signer: impl FnOnce(&[u8]) -> Result<[u8; 64], E>,
) -> Result<(String, String), SignError<E>> {
    let rid = canonical_rid(rid).expect("a repository ID of the form rad:z…");
    let text = signed_text("seed.weforge.build", Action::Add, &rid, &challenge);
    let signature = sign(public_key, &text, signer)?;
    let header = Authorization {
        challenge,
        signature,
    }
    .to_header();
    Ok((repository_path(&rid), header))
}
```

The client sends `PUT` to that path with that header. `signer` returns the
Ed25519 signature of the bytes it is given, made by the key whose public half
is `public_key`.

## Evolution

The seed and its clients are released independently, so the contract changes
within `/registry/v1` only in ways that break neither. A client must:

- ignore reply members it does not know;
- require every member of the v1 baseline, where `null` is a value and
  absence is not;
- accept the absence of a member the contract marks as added later; and
- act on an error code it does not know by the reply's HTTP status and
  `retryable`.

The reply types read this way, and `ReceivedCode` keeps an unknown code. The
contract's [Evolution section](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/registry-api.md#evolution)
gives the full rule.

## Versions

The crate's version describes its Rust interface. It is not the wire
version: the wire contract is `weforge-registry-v1`, and a new version of the
crate may speak the same wire contract. The
[changelog](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/crates/registry-api/CHANGELOG.md)
says which wire contract each version speaks.

## Licence

[MIT](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/LICENSE).
