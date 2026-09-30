# Observatory contract

The observatory publishes WeForge's public read models: one command per view,
each writing one public file. It is a read-only projection. It reads the
registry and the seed's Radicle storage, keeps no state of its own, and can be
rerun from scratch at any time. This version has one view, `stats`.

## The binary

```text
observatory stats --ledger PATH --rad-home PROFILE --output FILE
```

Every path is explicit and resolved from the working directory; `RAD_HOME` is
ignored. `--ledger` must name the registry's existing ledger, `--rad-home` an
existing profile directory, and `FILE`'s directory must exist.

A run reads the registered repositories through the `weforge-registry`
library, reads each one's storage and the profile's COB cache
(`PROFILE/cobs/cache.db`) read-only, and runs `git rev-list` from `PATH`. It
never runs `rad`, never opens the profile's keys, and writes only `FILE`,
through a temporary file in `FILE`'s directory that is renamed over it. A
reader therefore always sees a complete file, created with mode `0666` less
the umask.

On success it writes nothing to stdout or stderr and exits 0. On any failure it
writes one line, `observatory: <reason>`, to stderr, exits 1 and leaves any
existing `FILE` unchanged. Invalid arguments or an unknown command exit 2
with usage on stderr. A failure includes a missing ledger, a registered
repository whose storage or COB cache entry cannot be read, and a commit count
that takes longer than 60 seconds. A run never publishes a count that omits a
repository it could not read.

## `stats`: usage statistics

```json
{"version":1,"generatedAt":"2026-09-27T08:05:00Z","stats":{"identities":1,"repositories":1,"issues":2,"commits":90,"patches":20,"releases":0}}
```

The file is one line of compact JSON followed by a newline.

- `version` is integer `1` and changes only when the shape of the file
  changes.
- `generatedAt` is the UTC time the counts were taken, `YYYY-MM-DDTHH:MM:SSZ`.
- `stats` maps each statistic's key to a non-negative integer. A later
  version may add keys; readers ignore keys they do not know. Key order
  carries no meaning, although this version always writes the keys in the
  same order.

The file carries numbers only; wording and order on a page belong to its
reader.

Every statistic is a current count over the registered repositories: a
ledger row with no add awaiting verification, as `registered(ledger)` in
the [registry contract](registry.md) defines them.

| Key | Counts |
| --- | --- |
| `identities` | Distinct keys with a signed namespace (`refs/namespaces/<nid>/refs/rad/sigrefs`) in any registered repository. |
| `repositories` | Registered repositories. |
| `issues` | Issues in any state, from the COB cache. |
| `commits` | Commits reachable from each repository's canonical default branch head, summed. |
| `patches` | Patches in any state, from the COB cache. |
| `releases` | Objects of COB type `dev.radicle.artifact`, each counted once per repository. |

A key named in an identity document that has never signed anything in a
registered repository is not counted. Summed commits count shared history
twice when one registered repository contains another's history.
