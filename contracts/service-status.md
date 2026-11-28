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
it. WeForge Pages is the first service to report. WeForge's releases service,
`releases` in the discovery document, reports a repository's releases in the
same document, with the added member [`releases`](#releases).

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
| `declared` | Whether the repository's files at its canonical default head turn the service on: for Pages, `.weforge/config.toml` and `.weforge/pages.toml` with `enabled = true`; for releases, `.weforge/config.toml` and `.weforge/releases.toml` with `enabled = true`. `false` while `names` still lists what the service holds explains a site that stays up while its removal is held back. |
| `names` | Every name the repository asks for or holds, as below. |
| `notes` | The repository-level lines that are about no single name, such as an unusable `pages.toml` or a missing canonical `pages` branch, each the service's journal line. |
| `releases` | The repository's releases, written by the releases service alone, as [below](#releases). A Pages document has no such member. |

Each name:

| Member | Value |
| --- | --- |
| `name` | The host name. |
| `kind` | `derived`, the name every declaring repository has from its repository ID; `label`, the label the repository chose; or `domain`, a domain it declared. |
| `state` | `serving` for a name deployed or unchanged; `pending` while the service is still updating it; `skipped`, not served, with the reason; `kept`, left as it was, with the reason; `failed`, with the reason. |
| `tip` | The full commit the name serves, or null: for Pages, of the `pages` branch. |
| `reason` | Why the name is not served as declared, or null. It is the service's journal reason, word for word, so the journal and the document never disagree. |

A held label serves its holder's derived site, so it carries the derived
name's `state`, `tip` and `reason`.

Times are RFC 3339, written in UTC to the second, as `2026-10-30T18:20:11Z`;
a reader accepts any RFC 3339 time. `tip` and `reason` are always present,
as null or a string.

The document carries only what is already public: the repository's files,
the seed's list of repositories and what the service serves. Anything else
stays in the service's journal.

## Releases

The releases service serves a repository's release files at
`https://releases.weforge.build/<project>/<version>/<file>`, where
`<project>` is the repository ID without `rad:` or a label the repository
holds, from the repository's Radicle Artifact record, as weforge-commons
(`rad:z4AwmzGV2fgzyck7sCvy8cwNqeJpY`) records in
`docs/adr/0038-a-hub-release-is-the-forge-s-own-release-record.md`. Its
document has `names` empty and adds the member `releases`; `notes` also
carries each release a delegate made that the service does not take for one,
as `release <id>: <reason>`, and each rename of a served file that the service
ignores.

```json
{
  "schema_version": 1,
  "rid": "rad:z3V6mdzcLjXgLXF8PJ9e7HXZFkLJw",
  "run": "2026-11-28T12:05:00Z",
  "stale_after": "2026-11-28T12:15:00Z",
  "declared": true,
  "names": [],
  "notes": [
    "release 4e4b162c26be946bd7732ede961d88d7d03a902a: its tag refs/tags/v0.3.0 is not canonical"
  ],
  "releases": {
    "latest": "0.1.0",
    "held": [
      {"version": "0.2.0", "reason": "linux-arm64 is pending"}
    ],
    "bytes": 12584330,
    "quota_bytes": 1073741824,
    "file_quota_bytes": 268435456,
    "versions": [
      {"version": "0.2.0", "candidate": false,
       "tag": "7d86d871880a8d7145f9cd8867f5bb8292f29166",
       "refs": ["refs/tags/v0.2.0"],
       "commit": "54563f95fefa691baa82a522156322c21f7d6df3",
       "files": [
         {"name": "linux-arm64", "cid": "bafkr4iax2rwutens5xk6irjufjzludfxz4e6jbe3l2mmczaizyi6axdtra",
          "size": 6029312, "state": "pending",
          "reason": "the bytes from https://example.org/linux-arm64 did not arrive in 1800 seconds"},
         {"name": "linux-x86_64", "cid": "bafkr4ibqbucrgqnpzatvwflagxoaiuvaqwkb72vki5vuacrq6pjcp5qhfa",
          "size": 6291456, "state": "serving", "reason": null},
         {"name": "version", "cid": "bafkr4ic4utzykdgmgmnk7crfpvqinzjguo2cuy7brsyr2aqii6mfwmorra",
          "size": 418, "state": "serving", "reason": null},
         {"name": "version.sig", "cid": "bafkr4iditbsgqcapi3qfghnsih47rx27bn2fqwttbujzout3kagqr33k6q",
          "size": 294, "state": "serving", "reason": null}
       ]},
      {"version": "0.2.0-rc.1", "candidate": true,
       "tag": "3382932fe664e5e70f226d0f3cc6757638f9847d",
       "refs": ["refs/tags/v0.2.0-rc.1", "refs/tags/releases/0.2.0-rc.1"],
       "commit": "ba61dd761c5c281bad4a7301eadb63f1d53643f9",
       "files": [
         {"name": "notes.txt", "cid": "bafkr4ihdsu4op4t2pp2xttm3qwqqhqhqxbvwbn4iknbjku4nama2tro44y",
          "size": null, "state": "skipped", "reason": "the record states no size for notes.txt"}
       ]},
      {"version": "0.1.0", "candidate": false,
       "tag": "ef68b39be83b1314a52ad11d9f6d1d4c91967239",
       "refs": ["refs/tags/v0.1.0"],
       "commit": "ec0b4f0b5c90ed0fa911a2972ccc452641b31563",
       "files": [
         {"name": "linux-x86_64", "cid": "bafkr4ige2c4clzkuqhyracfhrinsgyzjfh3psomq5qstmbfekjch3snz7y",
          "size": 6291456, "state": "serving", "reason": null},
         {"name": "version", "cid": "bafkr4igrb7nb3kdu2zxoxnrob5hpgkdiuzg27mga2ydqsyg5mxwgoucr74",
          "size": 412, "state": "serving", "reason": null},
         {"name": "version.sig", "cid": "bafkr4igyamj7umhk43akp7l6so44u2llf6mblj4j25rp5ywzp6yiw3erz4",
          "size": 294, "state": "serving", "reason": null}
       ]}
    ]
  }
}
```

`releases`:

| Member | Value |
| --- | --- |
| `latest` | The highest final version, by semantic-version precedence, whose every registered file, other than a folder or a withdrawn file, is served; the address `<project>/latest/<file>` redirects to it. Null when no final version is served complete. |
| `held` | Each final version higher than `latest`, or every final version while `latest` is null, that is not served complete, as below. |
| `bytes` | The bytes the service serves for the repository, each content counted once, whatever its names and versions. |
| `quota_bytes` | The most the repository's served files may hold together. |
| `file_quota_bytes` | The most one file may hold. |
| `versions` | Every version the service takes a release for, as below. |

Each held version:

| Member | Value |
| --- | --- |
| `version` | The version, with no `v`. |
| `reason` | Why it is not served complete, the service's journal reason, word for word. |

Each version:

| Member | Value |
| --- | --- |
| `version` | The semantic version the canonical tag references give, with no `v` and no build metadata. |
| `candidate` | `true` for a pre-release, such as `0.2.0-rc.1`, which never moves `latest`. |
| `tag` | The ID of the annotated tag object the version's releases are bound to. |
| `refs` | The repository's canonical references that point at the tag and give the version, such as `refs/tags/v0.1.0`. |
| `commit` | The full commit the tag points at. |
| `files` | Every file the version's releases register, as below. |

Each file:

| Member | Value |
| --- | --- |
| `name` | The record's name for the file. Once the file is served, the name it had when first served: it keeps that name whatever later rename the record holds, and `notes` carries the service's line saying the record renamed it. |
| `cid` | The record's content ID for the file. |
| `size` | The size in bytes the record states, or null when it states none. |
| `state` | One of the contract's states, as below. |
| `reason` | Why the file is not served, or null, as for a name. |

A file's `state`:

| State | When |
| --- | --- |
| `serving` | The file answers at its address. |
| `pending` | The file is admitted and not yet fetched: queued, in flight, or backing off, with the last attempt's reason, or null before the first attempt. |
| `skipped` | The service refused it before any fetch, with the reason, such as a size the record does not state or one past the quota. |
| `failed` | Bytes arrived and did not match the record's content ID or stated size. The service tries again only from a location it has not tried. |
| `kept` | Left as it was, with the reason: a fault that held the repository, or a project that has left, whose files are held unserved through their 30 days. |

`latest`, `size` and `reason` are always present, as null or a value.

## Evolution

The services and installed commands are released independently, in either
order, so the document evolves as the [registry API](registry-api.md#evolution)
does. A member may be added, and is optional to readers: a reader accepts
its absence and ignores a member it does not know. `kind` and `state` are
closed: a new value is a breaking change. Renaming or removing a member,
changing its type or meaning, or making an added member required is a
breaking change, and the only reason `schema_version` changes. A reader
refuses a document with a `schema_version` it does not know.

Members added within `schema_version` 1:

- `releases`, on 2026-11-28. A reader that does not know it reads a
  releases document as one with no names. The members under it are its
  shape as it was added, required as the document's own are; a member added
  under it later is optional to readers, as any added member is.

The crate's tests, `crates/status-api/tests/document.rs`, hold the shape:
every kind and state round-trips, members are written in this contract's
order with nulls, an unknown member is ignored, a missing one is refused,
times are written in UTC to the second, this contract's examples read, a
releases document round-trips, and a Pages document writes no `releases`
member.
