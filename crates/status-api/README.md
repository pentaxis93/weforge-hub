# weforge-status-api

The [WeForge](https://weforge.build) service status document as a Rust
library: the shape a WeForge service writes and the `weforge` command reads.

A WeForge service, such as WeForge Pages, publishes one JSON document per
repository after every run, saying how it sees that repository: for Pages,
every name the repository asks for or holds and whether it is served; for
WeForge's releases service, every version and file of the repository's
releases and whether each is served. The
seed's discovery document advertises where each service's documents are,
and `weforge status` reads them. The
[service status contract](https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/service-status.md)
is the authority, and this crate implements its shape.

A service takes the crate as a Cargo git dependency pinned by the commit of
this repository it was built against, so the writer and the reader compile
against one definition. Its dependencies are `serde` and `time`. Its Rust
interface is not yet a public API. The crate is versioned and released with
the repository and is not published on crates.io.

## What the crate holds

- `Document`, the document, and `Name`, `Kind`, and `State`, the names it
  lists;
- `Releases`, the releases service's added member, with `Held`, `Version`,
  and `File`, the versions and files it lists;
- `SCHEMA_VERSION`, the shape version a document carries;
- `Document::file_name`, the document's name under the service's address;
  and
- `rfc3339`, the document's time format, for carrying its times into
  another shape with `#[serde(with = "weforge_status_api::rfc3339")]`.

Reading ignores members the crate does not know. Writing puts both times in
UTC to the second, whatever the value's offset and precision, and writes
`releases` only when it is set, so a Pages document is as it was.

## Example

```rust
use time::OffsetDateTime;
use weforge_status_api::{Document, Kind, Name, SCHEMA_VERSION, State};

let run = OffsetDateTime::now_utc();
let document = Document {
    schema_version: SCHEMA_VERSION,
    rid: "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr".to_owned(),
    run,
    stale_after: run + time::Duration::minutes(10),
    declared: true,
    names: vec![Name {
        name: "docs.weforge.page".to_owned(),
        kind: Kind::Label,
        state: State::Pending,
        tip: None,
        reason: None,
    }],
    notes: Vec::new(),
    releases: None,
};
assert_eq!(
    Document::file_name(&document.rid),
    "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr.json"
);
```

## Licence

MIT. See [LICENSE](LICENSE).
