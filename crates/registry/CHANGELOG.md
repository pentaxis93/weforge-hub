# Changelog

Changes to the `registry` program, newest first. The version describes the
program: before 1.0, a change that breaks the
[registry contract](../../contracts/registry.md) or the
[registry API contract](../../contracts/registry-api.md) raises the minor
version. The wire contract, `weforge-registry-v1`, evolves by its own rule.

## 0.1.1

Not yet released.

- Builds with the 0.1.0 releases of `weforge-conventions` and
  `weforge-registry-api`.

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
