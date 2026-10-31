# The service status contract and `weforge status` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the service status contract and its crate, the discovery document's `services` member with `registry serve --pages-status-url`, and the read-only `weforge status` command.

**Architecture:** `weforge-status-api` holds the status document's types, shared by the Pages poller (weforge-infra) and the command. The registry advertises Pages' status address in its discovery document from a serve option. `weforge status` reads the discovery document and registry status through the existing `flow::lookup`, then the advertised status document through the same client, and reports both in the client contract's report.

**Tech Stack:** Rust 2024 workspace; `serde`, `serde_json`, `time` 0.3 (its `formatting` and `parsing` features, already the workspace's), `reqwest` blocking, `axum` for the registry, `clap`.

**Spec:** `docs/superpowers/specs/2026-10-31-chosen-labels-design.md`, which records the builder's calls on weforge-infra's `docs/superpowers/specs/2026-10-30-chosen-labels-design.md` (branch `chosen-labels`), sections "The status document", "The contract" and "The `weforge status` command". Read both.

## Global Constraints

- Checks (from AGENTS.md), with `CARGO_BUILD_JOBS=2` and a target dir outside the worktree quota: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo xtask check-versions`, `cargo xtask check-macos`, `cargo xtask check-publish`.
- Versions: `weforge-status-api` `0.1.0-dev` (new), `weforge-registry-api` `0.2.0-dev`, `registry` `0.1.2-dev`; `weforge` stays `0.1.1-dev`. Each changelog's top heading follows `docs/release.md` "Versions"; `check-versions` names the exact value when it disagrees.
- No new error code in the client contract; `schema_version` of the report stays `1`.
- v1 fixtures under `crates/registry-api/tests/v1/` are never edited.
- Prose: positive statements, no stale phrasing; "a project joins WeForge", identities not people.

## Review Focus

- An advertised status address with a query, a fragment, no trailing `/`, or `http` to a non-loopback host: the command reports `public-unavailable`, never fetches it. Test in Task 3.
- A status document for another RID or with `schema_version` 2: `public-unavailable`, naming Pages, upgrade hint for a higher version. Test in Task 3.
- A RID given in non-canonical form (`z…` without `rad:`, lowercase): `invalid-input`, exit 2. Test in Task 3 (conformance table).
- A checkout with no `rad` remote: `invalid-input` naming `weforge status rad:…`, as `remove`. Test in Task 3.
- A document whose times carry fractional seconds or an offset: read, and the command still compares `stale_after` correctly. Test in Task 1 (read) and Task 3 (stale).

---

### Task 1: The status contract and `weforge-status-api`

**Files:**
- Create: `crates/status-api/{Cargo.toml,README.md,CHANGELOG.md,LICENSE,src/lib.rs,tests/document.rs,tests/fixtures/document.json}`
- Create: `contracts/service-status.md`
- Modify: `Cargo.toml` (member, `status-api = { package = "weforge-status-api", version = "0.1.0-dev", path = "crates/status-api" }`), `xtask/src/versions.rs` (`VERSIONED`), `xtask/src/publish.rs` (`PUBLISHED`, before `weforge`), `README.md` package table, `Cargo.lock`

**Interfaces:**
- Produces: `weforge_status_api::{SCHEMA_VERSION: u32 = 1, Document, Name, Kind, State}` with the fields the sub-issue names; `Document::file_name(rid: &str) -> String` giving `<rid>.json`; `weforge_status_api::rfc3339` (`format`, `serialize`, `deserialize`).

- [ ] **Step 1:** Write `tests/document.rs`: `every_kind_and_state_round_trips` (each `Kind` × `State` as a `Name`, through `serde_json`, equal; the JSON strings are `derived|label|domain` and `serving|pending|skipped|kept|failed`); `an_unknown_member_is_ignored` (extra member at document and name level reads equal); `times_are_written_in_utc_to_the_second` (`run` at `+02:00` with nanoseconds serialises as `…Z` without a fraction); `the_contract_example_reads` (the fixture, the design's example with full tips, reads with `schema_version` 1, three names, `reason` on the label); `a_missing_member_is_refused` (no `names` fails).
- [ ] **Step 2:** Run `cargo test -p weforge-status-api`; expect a compile failure.
- [ ] **Step 3:** Implement `src/lib.rs`: derives `Clone, Debug, PartialEq, Eq, Serialize, Deserialize`, enums `rename_all = "lowercase"`, times `#[serde(with = "rfc3339")]`, a public module whose `format` writes `to_offset(UTC)` with nanoseconds zeroed in RFC 3339 through `time`'s formatting and whose `deserialize` parses any RFC 3339 time; not `time`'s `serde` feature, which would turn on `deranged`'s and change a `Cargo.lock` entry the seed's programs build from. Dependencies: `serde`, `time`; dev: `serde_json`, `time` with `macros`. Manifest like `crates/registry-api/Cargo.toml`, `publish = true`.
- [ ] **Step 4:** Write `contracts/service-status.md`: what the document is (ADR 0011), the address `<status><rid>.json` with `rad:` and case kept, members table with meanings from the design (`declared`, `kind`, `state`, `tip` as the full `pages` commit, `reason` the service's journal reason word for word, `notes`, `run`, `stale_after` = `run` plus twice the poll interval), times UTC to the second, 404 means the service holds nothing, serving rules (`GET`/`HEAD`, `Cache-Control: no-store`, `Access-Control-Allow-Origin: *`), evolution rules as the registry API's, the crate and its tests.
- [ ] **Step 5:** Register the crate (workspace, `VERSIONED`, `PUBLISHED`, README table); run `cargo test -p weforge-status-api -p xtask`; expect pass.
- [ ] **Step 6:** Commit `status-api: add the service status contract and its crate`.

### Task 2: The discovery document's `services` and `--pages-status-url`

**Files:**
- Modify: `crates/registry-api/src/{reply.rs,lib.rs}`, `crates/registry-api/tests/v1.rs` (`ADDED` gains `"/services"` for `discovery`; a test that `services` reads and an unknown address is ignored), `crates/registry-api/{Cargo.toml,CHANGELOG.md}`
- Modify: `crates/registry/src/{main.rs,http/serve.rs,http/api.rs}` (`StatusUrl` in `api.rs`, so `registry-core`, which `observatory` builds from, is unchanged), `crates/registry-testing/src/lib.rs`, `crates/registry/tests/http.rs`, `crates/registry/{Cargo.toml,CHANGELOG.md}`
- Modify: `contracts/registry-api.md` (Discovery, Service), `docs/registry.md`, `examples/systemd/weforge-seed-registry.service` stays as is

**Interfaces:**
- Produces: `registry_api::Discovery { …, services: BTreeMap<String, ServiceAddresses> }` (`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`), `registry_api::ServiceAddresses { status: Option<String> }` (`skip_serializing_if = "Option::is_none"`, `default`), `registry_api::PAGES: &str = "pages"`; `api::Config { …, pages_status_url: Option<StatusUrl> }`.

- [ ] **Step 1:** Tests: in `api.rs`, `the_discovery_document_advertises_pages_status_when_configured` (body equals `{"service":"registry",…,"services":{"pages":{"status":"https://pages.example.com/status/"}}}` member) and the existing discovery test still sees no `services`; in `tests/http.rs`, `refuses_a_pages_status_url_that_is_not_an_https_directory` (`http://p.example/status/`, `https://p.example/status`, `https://p.example:8443/status/`, `https://p.example/status/?a`, `https://P.example/status/` each exit 1 with `registry-failed`), and serve with `--pages-status-url https://pages.example.com/status/` answers it.
- [ ] **Step 2:** Run `cargo test -p registry -p weforge-registry-api`; expect failures.
- [ ] **Step 3:** Implement `StatusUrl::from_str` (exactly `https://`, `Host`, then a path starting and ending in `/` of non-empty segments of unreserved characters; message `pages status URL must be https://, a lowercase hostname and a path ending in /, without port, query or fragment`), the serve option `--pages-status-url URL`, the config field, and the discovery handler filling `services` when set.
- [ ] **Step 4:** Raise versions: registry-api `0.2.0-dev` (root requirement too), registry `0.1.2-dev`; changelog entries; run `cargo xtask check-versions` and follow its named values.
- [ ] **Step 5:** Contract and docs: Discovery gains `services`, marked added within the document's rule, its keys the WeForge service names (the stem of `.weforge/<name>.toml`), each value an object of public addresses, `status` the directory of `contracts/service-status.md` documents; the Service section's synopsis and validation; `docs/registry.md`'s option paragraph.
- [ ] **Step 6:** Run the registry and registry-api tests; commit `registry: advertise Pages' status address in the discovery document`.

### Task 3: `weforge status`

**Files:**
- Create: `crates/weforge/src/status.rs`, `crates/weforge/tests/status.rs`
- Modify: `crates/weforge/src/{cli.rs,main.rs,lib.rs,report.rs,remove.rs,registry/transport.rs,registry/flow.rs}`, `crates/weforge/Cargo.toml` (`status-api`, `time`), `crates/weforge/tests/conformance.rs`
- Modify: `contracts/weforge.md`, `crates/weforge/README.md`, `crates/weforge/docs/product-spec.md`, `crates/weforge/CHANGELOG.md`

**Interfaces:**
- Consumes: Task 1's types; Task 2's `Discovery::services`, `ServiceAddresses`, `PAGES`.
- Produces: `cli::StatusRequest { rid: Option<String>, json: bool, timeout: Option<String> }`, `Invocation::Status`; `status::run(&StatusRequest, &mut Environment) -> Result<Report, Error>`; `remove::checkout_rid(env) -> Result<(String, PathBuf), Error>` shared, with `remove` keeping its storage check; `Client::discovered() -> Option<Discovery>` (the client keeps the document `compatible` read) and `Client::service_document(url, processes, deadline) -> Result<Response, Failure>`, with `flow::service_document` retrying it; `Report { registered: Option<bool>, services: Option<Services> }` both skipped when `None`; `status::Services { pages: Option<Option<ServiceStatus>> }`.

- [ ] **Step 1:** Tests in `tests/status.rs` against `StubRegistry` serving `/status/<rid>.json` on its own address: `a_held_label_is_reported_serving` (JSON: `status` `ready`, `registered` true, `services.pages.names[1].state` `serving`, no `rid`/`schema_version` inside `pages`, exit 0); `a_refused_label_gives_its_reason_and_the_next_step` (reason word for word; a `next_steps` entry names `.weforge/pages.toml` and another label); `an_unregistered_repository_reports_not_registered` (`status` `not_registered`, exit 0, step names `weforge init`); `a_seed_without_pages_reports_registration_alone` (`services` `{}`, warning, one status request, no status-document request); `a_missing_document_gives_both_readings` (`services.pages` null, steps name `.weforge/pages.toml` and one poll); `an_unreachable_pages_ends_at_the_timeout` (`--timeout 2s`, `tool-failed`); `a_stale_document_warns` (`stale_after` in the past → warning naming `run`, `ready`); `an_answer_outside_the_contract_is_public_unavailable` (malformed body, other RID, `schema_version` 2, advertised address with a query); `the_text_form_has_one_line_per_name`; `a_checkout_gives_the_rid` (git checkout with `remote.rad.url`, no profile storage, `path` set); `without_a_checkout_or_rid_it_is_not_git`. Conformance: `status --help`, `status --no-such-option` exit 2, `(["status","--json"],"not-git")`, `(["status","not-a-rid","--json"],"invalid-input")`.
- [ ] **Step 2:** Run `cargo test -p weforge --test status`; expect a compile failure.
- [ ] **Step 3:** Implement: the `Status` subcommand (`about` "Report how WeForge sees a repository: its registration and what each WeForge service reports for it."), `status::run` (timeout and config as `remove`; RID or checkout; `flow::lookup`; the Pages read with retries; report), the text renderer branch for a report with `services`, next steps and warnings as the spec's "The report" call.
- [ ] **Step 4:** Run `cargo test -p weforge`; expect pass.
- [ ] **Step 5:** Docs: `contracts/weforge.md` (synopsis, commands list, `not_registered` exit, `registered` and `services` rows, `not-git` for `status`, failure codes for status); client README "Status" section; product spec's Commands and a `status` section; changelog entry.
- [ ] **Step 6:** Full checks; commit `status: add weforge status, reading registration and Pages' status document`.
