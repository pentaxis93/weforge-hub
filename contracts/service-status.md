# Service status contract

A WeForge service reports how it sees a repository in one public JSON
document per repository, which it rewrites after every run. weforge-commons
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records the convention in
`docs/adr/0011-a-service-reports-a-repository-s-status-in-a-document-the-seed-advertises.md`.
This contract is the document's shape, binding the service that writes it and
every reader: `weforge status`, and later the Explorer.

The [`weforge-status-api`](../crates/status-api/) crate implements the shape.
A service writes its documents with it, pinned by the commit of this
repository it was built against, and the `weforge` command reads them with
it. WeForge Pages is the first service to report.

## Address

The seed's [discovery document](registry-api.md#discovery) advertises each
service under `services`, by the service's name, with its `status` address:
an `https://` URL ending in `/`. A repository's document is
`<status><rid>.json`, where `<rid>` is the repository ID in full, `rad:` and
its case kept:

```text
https://pages.weforge.build/status/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr.json
```

The service answers `GET` and `HEAD` only, with `Cache-Control: no-store` and
`Access-Control-Allow-Origin: *`, and serves no index of the directory. A
repository the service holds nothing for answers `404`.

## The document

```json
{
  "schema_version": 1,
  "rid": "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr",
  "run": "2026-10-30T18:20:11Z",
  "stale_after": "2026-10-30T18:30:11Z",
  "declared": true,
  "names": [
    {"name": "zyt4ocmuv2yx1at2b9cqvwtvofzr.weforge.page", "kind": "derived",
     "state": "serving", "tip": "8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7", "reason": null},
    {"name": "docs.weforge.page", "kind": "label",
     "state": "skipped", "tip": null,
     "reason": "the label docs is held by rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c"},
    {"name": "pentaxis93.dev", "kind": "domain",
     "state": "serving", "tip": "8fa0b0e5b1f3c0d4e6a7b8c9d0e1f2a3b4c5d6e7", "reason": null}
  ],
  "notes": []
}
```

| Member | Value |
| --- | --- |
| `schema_version` | Integer `1`. It changes only for a breaking change, under [Evolution](#evolution). |
| `rid` | The repository ID, as in the address. |
| `run` | When the run that wrote the document took place. |
| `stale_after` | `run` plus twice the service's poll interval. A reader that finds the time past knows the service has not run since `run`; the document's facts still stand as of `run`. |
| `declared` | Whether the repository's files at its canonical default head turn the service on: for Pages, `.weforge/config.toml` and `.weforge/pages.toml` with `enabled = true`. `false` while `names` still lists what the service holds explains a site that stays up while its removal is held back. |
| `names` | Every name the repository asks for or holds, as below. |
| `notes` | The repository-level lines that are about no single name, such as an unusable `pages.toml` or a missing canonical `pages` branch, each the service's journal line. |

Each name:

| Member | Value |
| --- | --- |
| `name` | The host name. |
| `kind` | `derived`, the name every declaring repository has from its repository ID; `label`, the label the repository chose; or `domain`, a domain it declared. |
| `state` | `serving` for a name deployed or unchanged; `pending` while the service is still updating it; `skipped`, not served, with the reason; `kept`, left as it was, with the reason; `failed`, with the reason. |
| `tip` | The full commit of the `pages` branch the name serves, or null. |
| `reason` | Why the name is not served as declared, or null. It is the service's journal reason, word for word, so the journal and the document never disagree. |

A held label serves its holder's derived site, so it carries the derived
name's `state`, `tip` and `reason`.

Times are RFC 3339, written in UTC to the second, as `2026-10-30T18:20:11Z`;
a reader accepts any RFC 3339 time. `tip` and `reason` are always present,
as null or a string.

The document carries only what is already public: the repository's files,
the seed's list of repositories and what the service serves. Anything else
stays in the service's journal.

## Evolution

The services and installed commands are released independently, in either
order, so the document evolves as the [registry API](registry-api.md#evolution)
does. A member may be added, and is optional to readers: a reader accepts
its absence and ignores a member it does not know. `kind` and `state` are
closed: a new value is a breaking change. Renaming or removing a member,
changing its type or meaning, or making an added member required is a
breaking change, and the only reason `schema_version` changes. A reader
refuses a document with a `schema_version` it does not know.

The crate's tests, `crates/status-api/tests/document.rs`, hold the shape:
every kind and state round-trips, members are written in this contract's
order with nulls, an unknown member is ignored, a missing one is refused,
times are written in UTC to the second, and this contract's example reads.
