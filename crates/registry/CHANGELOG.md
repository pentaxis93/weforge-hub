# Changelog

Changes to the `registry` program, newest first. The version describes the
program: before 1.0, a change that breaks the
[registry contract](../../contracts/registry.md) or the
[registry API contract](../../contracts/registry-api.md) raises the minor
version. The wire contract, `weforge-registry-v1`, evolves by its own rule.

## 0.1.2

Not yet released.

- `serve --pages-status-url URL` advertises WeForge Pages' status address in
  the discovery document as `{"services":{"pages":{"status":URL}}}`, under
  the [service status contract](../../contracts/service-status.md). Without
  it the member is omitted.
- Builds with `weforge-registry-api` 0.2.0.

## 0.1.1

2026-10-14.

- Builds with the 0.1.0 releases of `weforge-conventions` and
  `weforge-registry-api`.
- Verifying an add fetches with `--seed <requester> --replicas 1`, so the
  fetch is complete once the requester's copy has arrived. It used to inherit
  Radicle's default of three replicas, and a slow or unreachable third peer
  could consume the request's whole budget while the requester's copy had
  arrived seconds in; the client then saw `incomplete` for a registration
  that completed on the retry a minute later.

## 0.1.0

2026-10-12.

- The ledger of registered repositories, and the commands that change and
  read it: `add`, `remove`, `status`, `reconcile`, `restore`, `work` and
  `import`.
- `serve`: the registry API, `weforge-registry-v1`, for the seed host's
  reverse proxy.
- `GET /registry`: the discovery document, which names the build and every
  wire contract the service serves.
- An audit line for every add and remove, from the commands or the API; a
  request through the API also names the client's address and `User-Agent`.
- `--version`: the version line, with the commit the build came from.
