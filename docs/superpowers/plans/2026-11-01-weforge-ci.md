# Registry CI entitlements and the service node endpoint: implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The registry's ledger says which repositories are entitled to the
`ci` service and which node serves it, operators set both on the host, and
`GET /registry/v1/services/ci` publishes the answer.

**Architecture:** Ledger version 2 adds `entitlements` and `services`, with
the entitlement rule enforced by a foreign key with `ON DELETE CASCADE` and
`PRAGMA foreign_keys = ON` on every connection. The ledger opens strictly:
version 2 is accepted, version 1 is the retryable `migration-pending`, and
`registry migrate` moves one to the other under the reconcile lock. The
operator commands and the endpoint are new `Registry` operations in
`registry-core`, translated in the `registry` program; the wire types live in
`weforge-registry-api` with two new v1 fixtures.

**Tech Stack:** Rust 2024, `sqlite` 0.37 (bundled), `clap` 4, `axum` 0.8,
`serde`, `radicle-core` 0.4 (API crate), `radicle` 0.25 via `seed-radicle`.

**Spec:** `docs/superpowers/specs/2026-11-01-weforge-ci-design.md`

## Global Constraints

- Branch and worktree are named `weforge-ci`; one patch resolves issue
  `ad5fb8f1360f7cc712061eb5a5eff601e646bb4e`. Create the worktree with
  `git worktree add --no-track -b weforge-ci <path> main` and push with
  explicit refspecs.
- Build outside the worktree quota: every `cargo` command runs with
  `export CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=/tmp/weforge-ci-target`.
- No fixture already on `main` under `crates/registry-api/tests/v1/` changes;
  `cargo xtask check-versions` fails otherwise. The status reply gains no
  member.
- The registry API evolves within `/registry/v1` only by added endpoints,
  added optional members and added error codes.
- No program migrates the ledger on its own; only `registry migrate` does.
- Every closed error code is kebab-case. New codes, exits and retryability:
  `invalid-service` 2 no, `unregistered` 1 no, `migration-pending` 1 yes.
- Operator commands do not authenticate their caller and write no audit line.
- No native test; nothing here runs `rad` or touches the profile.
- Checks before the patch opens, from the repository root: `cargo fmt --check`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  `cargo xtask check-versions`, `cargo xtask check-macos`.
- Fixture identifiers used throughout: `RID` =
  `rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c`; `LAST_RID` =
  `rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr`; `RID_B` =
  `rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb`; `NID` =
  `z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj`; `OTHER_NID` =
  `z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t`; `DID` =
  `did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj`; `OTHER_DID` =
  `did:key:z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t`; `NOW` =
  `2026-09-24T12:00:00Z`.

## Review Focus

Inputs the spec implies but its test list does not name, most likely to bite
first. Each has its test in the task that owns the code.

1. `registry work` started against a version-1 ledger: it must exit 1 with
   its `work` envelope and `migration-pending`, and leave no `<ledger>.lock`,
   so a restarting unit never holds the lock against `migrate` (Task 5).
2. `registry migrate` on a path with no ledger: `ledger-failed`, and no file
   is created, since the lock is taken first and the lock file is created
   beside the ledger path (Task 2).
3. `service set --node` given a bare NID or `did:key:` plus a non-canonical
   NID: `invalid-nid`, exit 2, before the ledger is opened (Task 5).
4. `GET /registry/v1/services/ci/`, `/registry/v1/services` and
   `/registry/v1/services/CI`: all `404 invalid-request`, as unknown paths
   are, never `invalid-service` (Task 6).
5. A repository removed and added again: the cascade dropped its entitlement
   with the old row, so the new registration is not entitled until an
   operator entitles it again (Task 3).

The spec also lists "validation on open reads under one transaction". No
test can observe a transaction from outside the connection without hooks the
`sqlite` crate lacks; Task 2 states the requirement as code and the reviewer
reads `layout()` for it.

---

### Task 1: Closed codes and the `Service` and `NodeDid` types

**Files:**
- Modify: `crates/registry-core/src/error.rs`
- Modify: `crates/registry-core/src/model.rs`
- Modify: `crates/registry-core/src/lib.rs` (re-exports, tests)
- Modify: `crates/registry-api/src/code.rs`
- Modify: `crates/registry/src/translate.rs`

**Interfaces:**
- Produces: `registry_core::ErrorCode::{InvalidService, Unregistered,
  MigrationPending}` and `Error::{InvalidService, Unregistered,
  MigrationPending}(String)`; `registry_core::Service` (`Copy`, `Eq`,
  `Hash`) with `Service::Ci`, `const fn as_str(self) -> &'static str`,
  `Display`, `FromStr<Err = Error>`; `registry_core::NodeDid` (`Copy`, `Eq`,
  `Hash`) with `fn new(nid: Nid) -> Self`, `fn nid(&self) -> &Nid`,
  `Display` printing `did:key:<nid>`, `FromStr<Err = Error>`;
  `registry_api::ErrorCode::{InvalidService, Unregistered, MigrationPending}`.

- [ ] **Step 1: Write the failing tests**

In `crates/registry-core/src/lib.rs` tests, extend
`error_codes_and_retryability_are_closed` with three cases:

```rust
(Error::InvalidService("x".to_owned()), "invalid-service", false),
(Error::Unregistered("x".to_owned()), "unregistered", false),
(Error::MigrationPending("x".to_owned()), "migration-pending", true),
```

Add to the same module:

```rust
#[test]
fn service_names_are_closed() {
    assert_eq!(Service::from_str("ci").unwrap(), Service::Ci);
    assert_eq!(Service::Ci.as_str(), "ci");
    assert_eq!(Service::Ci.to_string(), "ci");
    for value in ["", "CI", "pages", " ci", "ci ", "ci\n"] {
        assert_eq!(
            Service::from_str(value).map_err(|error| error.code()),
            Err(ErrorCode::InvalidService),
            "{value:?}"
        );
    }
}

#[test]
fn a_node_did_is_did_key_and_a_canonical_nid() {
    let did = format!("did:key:{NID}");
    let parsed = NodeDid::from_str(&did).unwrap();
    assert_eq!(parsed.to_string(), did);
    assert_eq!(parsed.nid(), &parse_nid(NID).unwrap());
    assert_eq!(NodeDid::new(parse_nid(NID).unwrap()), parsed);
    for value in [
        NID,
        "",
        "did:key:",
        &format!("did:key:{}", &NID[1..]),
        &format!("DID:KEY:{NID}"),
        &format!("did:key:{NID} "),
        &format!(" did:key:{NID}"),
    ] {
        assert_eq!(
            NodeDid::from_str(value).map_err(|error| error.code()),
            Err(ErrorCode::InvalidNid),
            "{value:?}"
        );
    }
}
```

In `crates/registry-api/src/code.rs`'s
`every_code_has_the_contracts_status_and_retryability`, add
`"migration-pending"` to the 503 row and `"invalid-service"`,
`"unregistered"` to the 500 row.

In `crates/registry/src/translate.rs`'s `every_error()`, append
`Error::InvalidService(message())`, `Error::Unregistered(message())`,
`Error::MigrationPending(message())`.

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p registry-core --lib` and
`cargo test -p weforge-registry-api --lib code`
Expected: compile errors naming `Service`, `NodeDid`, `InvalidService`.

- [ ] **Step 3: Add the codes**

`crates/registry-core/src/error.rs`: append `InvalidService`,
`Unregistered`, `MigrationPending` to `ErrorCode` after `Interrupted`, with
`as_str` texts `invalid-service`, `unregistered`, `migration-pending`; add
the three `errors!` rows; add `ErrorCode::MigrationPending` to
`retryable()`.

`crates/registry-api/src/code.rs`: append the same three to `codes!` after
`Interrupted`, in that order; add `Self::MigrationPending` to `retryable()`.
`http_status` needs no change: the retryable arm gives 503 and the default
500.

`crates/registry/src/translate.rs`: add the three arms to `error_code`.

- [ ] **Step 4: Add the types in `crates/registry-core/src/model.rs`**

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service { Ci }
impl Service { #[must_use] pub const fn as_str(self) -> &'static str }
impl fmt::Display for Service
impl FromStr for Service { type Err = Error; }
    // exact "ci" only; otherwise
    // Error::InvalidService(format!("unknown service: '{value}'"))

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeDid(Nid);
impl NodeDid {
    #[must_use] pub const fn new(nid: Nid) -> Self
    #[must_use] pub const fn nid(&self) -> &Nid
}
impl fmt::Display for NodeDid   // "did:key:{nid}"
impl FromStr for NodeDid { type Err = Error; }
    // strip_prefix("did:key:") then parse_nid; any failure is
    // Error::InvalidNid(format!("invalid node DID: '{value}'"))
```

Re-export both from `lib.rs` beside `Host`.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p registry-core --lib`,
`cargo test -p weforge-registry-api --lib`,
`cargo test -p registry --lib translate`
Expected: PASS, including `every_library_code_keeps_its_name_and_retryability`
(`errors.len() + 4 == ErrorCode::ALL.len()` still holds).

- [ ] **Step 6: Commit**

```bash
git add crates/registry-core/src crates/registry-api/src/code.rs crates/registry/src/translate.rs
git commit -m "registry: add the invalid-service, unregistered and migration-pending codes and the Service and NodeDid types"
```

---

### Task 2: Ledger version 2, foreign keys, strict opening and `migrate`

**Files:**
- Modify: `crates/registry-core/src/ledger.rs`
- Modify: `crates/registry-core/src/fixture.rs`
- Modify: `crates/registry-core/src/operations.rs` (constructors)
- Modify: `crates/registry/tests/cli.rs:891-918`
  (`status_refuses_unsupported_or_corrupt_ledgers_without_repair`)

**Interfaces:**
- Consumes: `Error::MigrationPending` (Task 1).
- Produces: `Registry::open_for_migrate(path) -> Result<Self, Error>`
  (locks first; `lock-failed` when held; never creates a ledger);
  `Registry::migrate(&self, cancellation: &CancellationToken) ->
  Result<bool, Error>` (true when this call moved version 1 to 2);
  `Registry::open`, `open_existing`, `open_for_reconcile`, `open_for_import`
  answer `migration-pending` on a version-1 ledger. Fixture helpers
  `fixture::VERSION1_SQL`, `fixture::version1_ledger(&Path)`,
  `fixture::user_version(&Path) -> i64`, `fixture::table_names(&Path) ->
  Vec<String>`.

- [ ] **Step 1: Add the fixture helpers to `crates/registry-core/src/fixture.rs`**

```rust
/// Version 1 exactly as `Ledger::open` created it before version 2.
pub(crate) const VERSION1_SQL: &str = "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL); \
     CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL); \
     PRAGMA user_version = 1";
pub(crate) fn version1_ledger(ledger: &Path)   // sqlite::open + execute(VERSION1_SQL)
pub(crate) fn user_version(ledger: &Path) -> i64
pub(crate) fn table_names(ledger: &Path) -> Vec<String>  // sqlite_master tables, not sqlite_%, ORDER BY name
```

- [ ] **Step 2: Write the failing ledger tests in `crates/registry-core/src/ledger.rs`**

Rewrite `open_creates_and_accepts_only_the_exact_v1_schema` as
`open_creates_and_accepts_only_the_exact_v2_schema`:

```rust
Ledger::open(&path).unwrap();
assert_eq!(user_version(&path), 2);
assert_eq!(table_names(&path), ["entitlements", "pending", "repositories", "services"]);
Ledger::open(&path).unwrap();
// newer: PRAGMA user_version = 3 → UnsupportedSchema
// extra table beside the exact version-1 layout, version 1 → CorruptState
// version 2 whose entitlements table lacks REFERENCES … ON DELETE CASCADE → CorruptState
// version-2 tables with PRAGMA user_version = 1 → CorruptState
```

Add:

```rust
#[test]
fn a_version_1_ledger_awaits_migration_from_every_constructor() {
    // version1_ledger(&path); insert one repository row
    for error in [
        Ledger::open(&path).unwrap_err(),
        Ledger::open_existing(&path).unwrap_err(),
        Registry::open(&path).unwrap_err(),
        Registry::open_existing(&path).unwrap_err(),
        Registry::open_for_reconcile(&path).unwrap_err(),
        Registry::open_for_import(&path).unwrap_err(),
    ] {
        assert_eq!(error.code(), ErrorCode::MigrationPending);
        assert!(error.retryable());
    }
    assert_eq!(user_version(&path), 1);
    assert_eq!(table_names(&path), ["pending", "repositories"]);
}

#[test]
fn migrate_moves_version_1_to_2_once_and_keeps_its_rows() {
    // version1_ledger; INSERT INTO repositories VALUES (RID, NOW)
    let registry = Registry::open_for_migrate(&path).unwrap();
    assert!(registry.migrate(&CancellationToken::new()).unwrap());
    assert_eq!(user_version(&path), 2);
    assert_eq!(table_names(&path), ["entitlements", "pending", "repositories", "services"]);
    assert_eq!(ledger_rows(&path).0, [(RID.to_owned(), NOW.to_owned())]);
    assert!(!registry.migrate(&CancellationToken::new()).unwrap());
    drop(registry);
    Registry::open(&path).unwrap();
}

#[test]
fn migrate_refuses_every_other_ledger_and_never_creates_one() {
    // missing path → LedgerFailed, and !path.exists() afterwards
    // version 1 plus an extra table → CorruptState, user_version stays 1
    // version 2 exact → Ok(false)
    // PRAGMA user_version = 3 on an empty database → UnsupportedSchema
    // version-2 tables with user_version 1 → CorruptState
}

#[test]
fn migrate_fails_lock_failed_while_the_reconcile_lock_is_held() {
    // version1_ledger; hold crate::operations::lock_path(&path) with try_lock()
    let held = Registry::open_for_migrate(&path).unwrap_err();
    assert_eq!(held.code(), ErrorCode::LockFailed);
    assert!(held.retryable());
    assert_eq!(user_version(&path), 1);
}

#[test]
fn removal_and_rejection_cascade_to_entitlements_on_every_connection() {
    // Ledger::open; ledger_sql: INSERT repositories (RID, NOW);
    //   INSERT entitlements (RID, 'ci', NOW)
    // ledger.mark_remove(&rid, at(LATER)) → Deregistering
    // SELECT count(*) FROM entitlements == 0
    // again: repositories + pending (RID, NID, NOW) + entitlement;
    //   begin_rejection(&request) → true; entitlements empty
    // control: repositories + entitlement, then ledger_sql("DELETE FROM repositories")
    //   on a raw connection leaves the entitlement row: the schema alone
    //   does not cascade, the pragma does
}
```

Also `a_cancelled_migrate_changes_nothing`: cancel the token first;
`migrate` is `Interrupted`; `user_version` stays 1.

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p registry-core --lib ledger`
Expected: compile errors on `open_for_migrate`, `migrate`, the fixture
helpers.

- [ ] **Step 4: Implement the schema and strict opening in `ledger.rs`**

- `const SCHEMA_VERSION: i64 = 2;`
- `const VERSION2_TABLES: &str` holding exactly the spec's two `CREATE
  TABLE` statements (`entitlements` with `rid TEXT NOT NULL REFERENCES
  repositories(rid) ON DELETE CASCADE, service TEXT NOT NULL, granted_at
  TEXT NOT NULL, PRIMARY KEY (rid, service)`; `services` with `service TEXT
  NOT NULL PRIMARY KEY, node TEXT NOT NULL`). `Ledger::open`'s initialization
  runs the two version-1 statements, `VERSION2_TABLES` and `PRAGMA
  user_version = 2` in its existing `BEGIN IMMEDIATE … COMMIT`.
- `fn configure(connection: &mut Connection) -> Result<(), Error>`: the busy
  timeout, `PRAGMA foreign_keys = ON`, then read `PRAGMA foreign_keys`; a
  value other than 1 is `Error::LedgerFailed("cannot enforce foreign keys in
  registry ledger")`. Called in `open` right after `Connection::open` and in
  `connection()`, before any transaction.
- `pub(crate) enum Layout { Version1, Version2 }`.
- `fn inspect_layout(connection: &Connection) -> Result<Layout, Error>`: the
  reads and classification. `user_version` not 1 or 2 is
  `UnsupportedSchema("unsupported registry schema version: {version}")`;
  version 1 with tables `["pending", "repositories"]` and the existing exact
  columns is `Version1`; version 2 with tables `["entitlements", "pending",
  "repositories", "services"]`, the existing columns, `entitlements` columns
  `[("rid","TEXT",1,1), ("service","TEXT",1,2), ("granted_at","TEXT",1,0)]`,
  `services` columns `[("service","TEXT",1,1), ("node","TEXT",1,0)]` and
  `PRAGMA foreign_key_list(entitlements)` giving exactly one row whose
  `table`, `from`, `to`, `on_delete` (indices 2, 3, 4, 6) are
  `("repositories", "rid", Some("rid"), "CASCADE")` is `Version2`; a known
  version with any other layout is `CorruptState`. Extend `columns()` with
  the two table arms.
- `fn layout(connection) -> Result<Layout, Error>`: `BEGIN`, then
  `inspect_layout`, then `COMMIT` (`ROLLBACK` on error). The reads happen in
  one deferred transaction so a `migrate` committing meanwhile cannot be
  seen half-way; a read-only connection may `BEGIN`.
- `fn validate_schema(connection)`: `Version2` is `Ok(())`; `Version1` is
  `Err(Error::MigrationPending("registry ledger is schema version 1; run
  registry migrate"))`.
- `pub(crate) fn open_for_migrate(path) -> Result<Self, Error>`: absolute
  path; `!path.is_file()` is `LedgerFailed("registry ledger does not exist:
  …")`; open a read-write connection and `configure` it to prove it opens;
  no validation.
- `fn raw_connection(&self) -> Result<Connection, Error>`: read-write,
  configured, not validated.
- `pub(crate) fn migrate(&self) -> Result<bool, Error>`: `raw_connection`;
  `BEGIN IMMEDIATE`; `inspect_layout` inside it; `Version2` rolls back and
  returns `false`; `Version1` executes `VERSION2_TABLES` and `PRAGMA
  user_version = 2`, commits, returns `true`; any error rolls back.

- [ ] **Step 5: Add the constructors in `operations.rs`**

```rust
/// Acquire the reconcile lock, then open the ledger without the version
/// check, for `migrate`. Contention is `lock-failed`; a missing ledger is
/// `ledger-failed` and is never created.
pub fn open_for_migrate(path: impl AsRef<Path>) -> Result<Self, Error>
/// Move a version-1 ledger to version 2 in one transaction; `Ok(false)` on
/// a ledger already at version 2.
pub fn migrate(&self, cancellation: &CancellationToken) -> Result<bool, Error>
```

Update the doc comments of `open` and `open_existing` from "version-one" to
"version-two" and name `migration-pending`.

- [ ] **Step 6: Update the CLI test that pinned version 2 as newer**

In `crates/registry/tests/cli.rs`,
`status_refuses_unsupported_or_corrupt_ledgers_without_repair`: the newer
version is `PRAGMA user_version = 3` and the assertion reads 3; the
corrupt-row step sets `PRAGMA user_version = 2`.

- [ ] **Step 7: Run the tests to verify they pass**

Run: `cargo test -p registry-core` and `cargo test -p registry --test cli
status_refuses`
Expected: PASS. Every existing ledger, reconciler and worker test still
passes on the version-2 ledger.

- [ ] **Step 8: Commit**

```bash
git add crates/registry-core/src crates/registry/tests/cli.rs
git commit -m "registry-core: ledger version 2 with foreign keys, strict opening and migrate"
```

---

### Task 3: Entitlement and service operations

**Files:**
- Modify: `crates/registry-core/src/ledger.rs`
- Modify: `crates/registry-core/src/operations.rs`
- Modify: `crates/registry-core/src/fixture.rs`
- Modify: `crates/registry-core/src/lib.rs` (re-exports)

**Interfaces:**
- Consumes: `Service`, `NodeDid`, `Error::Unregistered` (Task 1); the
  version-2 schema (Task 2).
- Produces, all `pub` in `registry_core`:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entitled { Granted, AlreadyEntitled }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Revoked { Revoked, NotEntitled }
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceStatus { pub node: Option<NodeDid>, pub repositories: Vec<Rid> }
impl Registry {
    pub fn entitle(&self, rid: &Rid, service: Service, cancellation: &CancellationToken) -> Result<Entitled, Error>;
    pub fn revoke(&self, rid: &Rid, service: Service, cancellation: &CancellationToken) -> Result<Revoked, Error>;
    pub fn set_service_node(&self, service: Service, node: &NodeDid, cancellation: &CancellationToken) -> Result<bool, Error>;
    pub fn service(&self, service: Service) -> Result<ServiceStatus, Error>;
}
```

  Fixture helpers `fixture::entitlement_rows(&Path) -> Vec<(String, String,
  String)>` (`rid, service, granted_at` ordered by `rid, service`) and
  `fixture::service_rows(&Path) -> Vec<(String, String)>`.

- [ ] **Step 1: Write the failing tests in `ledger.rs`'s test module**

```rust
#[test]
fn entitle_refuses_a_repository_the_registry_does_not_hold() {
    // empty ledger → Err(Unregistered), not retryable, entitlement_rows empty
    // deregistering: INSERT INTO pending VALUES (RID, NULL, NOW) only → Unregistered
}

#[test]
fn entitle_accepts_pending_and_registered_repositories_and_reports_repeats() {
    // for each of: repository row alone; repository + pending (RID, NID, NOW);
    //   repository + pending (RID, NULL, NOW):
    //   entitle(rid, Ci, at(NOW)) == Granted
    //   entitlement_rows == [(RID, "ci", NOW)]
    //   entitle(rid, Ci, at(LATER)) == AlreadyEntitled and rows unchanged
}

#[test]
fn revoke_reports_whether_it_removed_an_entitlement() {
    // empty → NotEntitled; repository without entitlement → NotEntitled;
    // after entitle → Revoked and rows empty; again → NotEntitled
}

#[test]
fn a_repositorys_entitlements_end_with_its_removal_and_its_rejection() {
    // entitle a registered RID, mark_remove → entitlement_rows empty
    // entitle a pending RID (add then entitle), begin_rejection → empty
    // then add the RID again: Added::Requested and entitlement_rows still
    // empty (Review Focus 5)
}

#[test]
fn set_service_node_reports_whether_the_stored_node_changed() {
    // first set DID → true, service_rows == [("ci", DID)]
    // same DID → false, rows unchanged
    // OTHER_DID → true, rows == [("ci", OTHER_DID)]
}

#[test]
fn service_lists_entitled_complete_registrations_in_rid_order_and_reads_an_absent_node_as_null() {
    // repositories: RID, RID_B, restoring (rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5),
    //   unverified (rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9), unentitled
    //   (rad:z42hL2jL4XNk6K8oHQaSWfMgCL7ji); pending: (restoring, NULL, NOW),
    //   (unverified, NID, NOW); entitlements for RID, RID_B, restoring, unverified
    let status = ledger.service(Service::Ci).unwrap();
    assert_eq!(status.node, None);
    let mut expected = vec![rid(RID), rid(RID_B), rid(restoring)];
    expected.sort();
    assert_eq!(status.repositories, expected);
    // the order is the Rid type's, not the text's: RID_B's 28 base58 digits
    // make it the larger identifier although "z2…" sorts before "z6…" as text
    let text: Vec<String> = status.repositories.iter().map(ToString::to_string).collect();
    let mut text_sorted = text.clone();
    text_sorted.sort();
    assert_ne!(text, text_sorted);
    // after set_service_node(Ci, DID): status.node == Some(DID)
    // ledger_rows unchanged throughout
}

#[test]
fn malformed_service_rows_are_corrupt() {
    // three ledgers, each read with service(Ci) → CorruptState, rows unchanged:
    //   INSERT INTO services VALUES ('ci', NID)                 (bare NID, no did:key:)
    //   repositories (RID, NOW); INSERT INTO entitlements VALUES (RID, 'deploy', NOW)
    //   repositories (RID, NOW); INSERT INTO entitlements VALUES (RID, 'ci', 'yesterday')
}
```

If the `assert_ne!` on text order fails, `RID_B` is not the identifier
expected; pick another fixture RID with 28 base58 digits and keep the
assertion.

In `operations.rs` tests: `entitle_revoke_and_service_set_observe_cancellation`
(a cancelled token gives `Interrupted` and leaves `entitlement_rows` and
`service_rows` empty).

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p registry-core --lib`
Expected: compile errors on the new operations.

- [ ] **Step 3: Implement in `ledger.rs`**

```rust
fn parse_service(value: &str) -> Result<Service, Error>   // CorruptState "ledger contains an invalid service name"
fn parse_node(value: &str) -> Result<NodeDid, Error>      // CorruptState "ledger contains an invalid service node"
impl LedgerTx<'_> {
    fn entitlement(&self, rid: &Rid, service: Service) -> Result<Option<Timestamp>, Error>;
    fn service_node(&self, service: Service) -> Result<Option<NodeDid>, Error>;
}
impl Ledger {
    pub(crate) fn entitle(&self, rid: &Rid, service: Service, now: Timestamp) -> Result<Entitled, Error>;
    pub(crate) fn revoke(&self, rid: &Rid, service: Service) -> Result<Revoked, Error>;
    pub(crate) fn set_service_node(&self, service: Service, node: &NodeDid) -> Result<bool, Error>;
    pub(crate) fn service(&self, service: Service) -> Result<ServiceStatus, Error>;
}
```

- `entitle`: one `immediate("entitle repository in", …)`: `tx.repository(rid)?`
  absent is `Error::Unregistered("the registry holds nothing for the
  repository")`; `tx.entitlement` present is `AlreadyEntitled`; otherwise
  `INSERT INTO entitlements (rid, service, granted_at) VALUES (?, ?, ?)` and
  `Granted`. A constraint failure is an ordinary ledger error.
- `revoke`: `immediate("revoke entitlement in", …)`: `DELETE FROM
  entitlements WHERE rid = ? AND service = ?`; `change_count() == 1` is
  `Revoked`, else `NotEntitled`.
- `set_service_node`: `immediate("set service node in", …)`: read
  `tx.service_node(service)?`, then `INSERT INTO services (service, node)
  VALUES (?, ?) ON CONFLICT(service) DO UPDATE SET node = excluded.node`;
  return `previous.as_ref() != Some(node)`.
- `service`: a read-only `connection(true)`; `service_node` through a
  `LedgerTx`; then `SELECT e.rid, e.service, e.granted_at, r.added_at,
  p.rid, p.requested_by, p.requested_at FROM entitlements e JOIN
  repositories r ON r.rid = e.rid LEFT JOIN pending p ON p.rid = e.rid
  ORDER BY e.rid`. For each row parse the RID (`parse_repository`), the
  service (`parse_service`), `granted_at` (`Timestamp::from_str`) and the
  pending columns as `registered()` does; keep the RID when the service
  equals the one asked for and `Registration::from_rows(Some(added_at),
  pending).is_registered()`. Sort the RIDs with `sort()`, as `registered()`
  does, and return `ServiceStatus`.

- [ ] **Step 4: Implement in `operations.rs` and export**

The four `Registry` methods check `cancellation.is_cancelled()` first (the
read-only `service` takes no token) and call the ledger with
`Timestamp::now()` where a time is needed. Re-export `Entitled`, `Revoked`,
`ServiceStatus` from `lib.rs`.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p registry-core`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/registry-core/src
git commit -m "registry-core: entitle, revoke, set the service node and read a service"
```

---

### Task 4: The API crate's service reply, `NodeDid` and fixtures

**Files:**
- Create: `crates/registry-api/src/did.rs`
- Modify: `crates/registry-api/src/lib.rs`
- Modify: `crates/registry-api/src/reply.rs`
- Create: `crates/registry-api/tests/v1/service-ci.json`
- Create: `crates/registry-api/tests/v1/service-ci-unset.json`
- Modify: `crates/registry-api/tests/v1.rs`

**Interfaces:**
- Produces in `weforge_registry_api`: `pub const CI: &str = "ci"`;
  `pub fn service_path(service: &str) -> String` giving
  `/registry/v1/services/<service>`; `pub struct NodeDid(NodeId)` (`Copy`,
  `Eq`, `Hash`) with `From<NodeId>`, `fn nid(&self) -> &NodeId`, `Display`
  (`did:key:<nid>`), `FromStr<Err = InvalidNodeDid>`, `Serialize` and
  `Deserialize` as that string; `pub struct InvalidNodeDid` (`Display`,
  `Error`); `pub struct Service { pub service: String, pub node:
  Option<NodeDid>, pub repositories: Vec<RepoId> }` serializing in that
  order, `node` read through `nullable`, `repositories` read and written in
  canonical RID form.

- [ ] **Step 1: Write the fixtures**

`crates/registry-api/tests/v1/service-ci.json`, one line, exactly:

```json
{"service":"ci","node":"did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj","repositories":["rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c","rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr"]}
```

`crates/registry-api/tests/v1/service-ci-unset.json`, one line, exactly:

```json
{"service":"ci","node":null,"repositories":[]}
```

Both end in one newline, as the existing fixtures do (check with `tail -c1`).

- [ ] **Step 2: Write the failing tests**

`crates/registry-api/tests/v1.rs`:
- constants `SERVICE_CI: &str = "service-ci.json"`, `SERVICE_CI_UNSET`,
  `DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj"`,
  `LAST_RID`.
- `ADDED` gains `("service", &[])`, with a comment: `GET
  /registry/v1/services/{service}` was added within v1; its reply's members
  are its baseline and these two files fix it.
- `readers()` gains `("service", SERVICE_CI, reads::<Service>)` and
  `("service", SERVICE_CI_UNSET, reads::<Service>)`.
- `the_client_types_read_every_fixture` asserts
  `serde_json::from_str::<Service>(&fixture(SERVICE_CI)) == Service { service: "ci".into(), node: Some(DID.parse().unwrap()), repositories: vec![canonical_rid(RID), canonical_rid(LAST_RID)] }`
  and the unset file reads as `Service { service: "ci".into(), node: None,
  repositories: vec![] }`.
- `a_server_sends_the_baseline_and_only_declared_additions`: the array
  becomes `[…; 9]` with both service replies serialized from those values.
- `closed_enumerations_and_member_types_are_enforced`: a `refused_service`
  closure over `Service` asserting `/node` as `json!(NID)` (bare) is
  refused, `/node` as `json!("did:key:z6Mk")` is refused,
  `/repositories/0` as the bare multibase RID is refused, and
  `/service` as `Value::Null` is refused.

`crates/registry-api/src/reply.rs`,
`every_reply_serializes_exactly_the_contracts_members_in_order`: add the
`Service` value above serializing to the `service-ci.json` line and the
unset value to the `service-ci-unset.json` line.

`crates/registry-api/src/lib.rs`, `paths_are_built_under_the_prefix`:
`assert_eq!(service_path(CI), "/registry/v1/services/ci")`.

`crates/registry-api/src/did.rs` tests: `DID` round-trips through `FromStr`
and `Display`; `NID`, `""`, `"did:key:"`, `"did:key:z6Mk"`,
`"DID:KEY:<NID>"` and `"did:key:<NID> "` are `Err(InvalidNodeDid)`;
`serde_json::from_value::<NodeDid>(json!(NID))` is an error and
`to_value(NodeDid::from(nid))` is `json!(DID)`.

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p weforge-registry-api`
Expected: compile errors naming `Service`, `NodeDid`, `service_path`, `CI`;
`every_fixture_file_is_read` would fail on the two unread files.

- [ ] **Step 4: Implement**

`did.rs`: the newtype with `FromStr` doing `strip_prefix("did:key:")` then
`crate::canonical_nid`, `Display` writing `did:key:{nid}`, and `Serialize`
/ `Deserialize` through the string form. `InvalidNodeDid` displays "not
`did:key:` and a canonical node identifier".

`reply.rs`: `Service` with `#[serde(deserialize_with = "nullable")]` on
`node` and `#[serde(with = "canonical_rids")]` on `repositories`, where the
`canonical_rids` module serializes each RID with `collect_str` semantics
(`serialize_seq`) and deserializes `Vec<String>` through
`crate::canonical_rid`, refusing any element that is not canonical.

`lib.rs`: `mod did;`, `pub use did::{InvalidNodeDid, NodeDid};`, `pub use
reply::Service;`, `pub const CI`, `pub fn service_path`.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p weforge-registry-api` and `cargo xtask check-versions`
Expected: PASS; check-versions reports the two new fixtures as new, not
changed.

- [ ] **Step 6: Commit**

```bash
git add crates/registry-api
git commit -m "registry-api: the service reply, NodeDid and the service-ci fixtures"
```

---

### Task 5: The `entitle`, `revoke`, `service set` and `migrate` commands

**Files:**
- Modify: `crates/registry/src/main.rs`
- Modify: `crates/registry-testing/src/lib.rs`
- Modify: `crates/registry/tests/cli.rs`
- Modify: `crates/registry/tests/conformance.rs`

**Interfaces:**
- Consumes: `Registry::{entitle, revoke, set_service_node,
  open_for_migrate, migrate}`, `Service`, `NodeDid` (Tasks 1 to 3).
- Produces: `registry_testing::VERSION1_SCHEMA: &str` and
  `registry_testing::version1_ledger(path: &Path)` (the version-1 ledger a
  release before this one created, for tests in `registry` and later
  crates); the four commands and envelopes below.

Envelopes, members in this order:

| Command word | `command` | Members |
| --- | --- | --- |
| `entitle RID SERVICE` | `entitle` | `command, ok, rid, service, entitled, error` |
| `revoke RID SERVICE` | `revoke` | `command, ok, rid, service, revoked, error` |
| `service set SERVICE --node DID` | `service-set` | `command, ok, rid (null), service, node, set, error` |
| `migrate` | `migrate` | `command, ok, rid (null), version, migrated, error` |

Parse order is RID, service, DID; a member is echoed when it parsed and null
when it did not or was never reached. `version` is 2 on success and null on
failure. The three operator commands open the ledger with
`Registry::open_existing`, so a missing ledger is `ledger-failed` and is
never created. `migrate` uses `Registry::open_for_migrate`.

- [ ] **Step 1: Add the version-1 helper to `crates/registry-testing/src/lib.rs`**

```rust
/// The ledger a registry before version 2 created: exactly version 1.
pub const VERSION1_SCHEMA: &str = "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL); \
     CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL); \
     PRAGMA user_version = 1";
/// Create a version-1 ledger at `path`, which must not exist.
pub fn version1_ledger(path: &Path)
```

- [ ] **Step 2: Write the failing unit tests in `main.rs`**

In `every_failure_envelope_has_exact_field_order_and_neutral_values`, with
the same `ledger-failed` error:

```rust
assert_eq!(json(&entitle_failure(Some("rid"), None, &error)).unwrap(),
    "{\"command\":\"entitle\",\"ok\":false,\"rid\":\"rid\",\"service\":null,\"entitled\":false,\"error\":{\"code\":\"ledger-failed\",\"message\":\"ledger unavailable\",\"retryable\":true}}");
assert_eq!(json(&revoke_failure(Some("rid"), Some("ci"), &error)).unwrap(),
    "{\"command\":\"revoke\",\"ok\":false,\"rid\":\"rid\",\"service\":\"ci\",\"revoked\":false,\"error\":{…}}");
assert_eq!(json(&service_set_failure(Some("ci"), None, &error)).unwrap(),
    "{\"command\":\"service-set\",\"ok\":false,\"rid\":null,\"service\":\"ci\",\"node\":null,\"set\":false,\"error\":{…}}");
assert_eq!(json(&migrate_failure(&error)).unwrap(),
    "{\"command\":\"migrate\",\"ok\":false,\"rid\":null,\"version\":null,\"migrated\":false,\"error\":{…}}");
```

`{…}` stands for the same `error` object the first assertion spells out.

In `the_command_is_the_first_command_word_that_is_not_an_option_value`, add
`(&["service", "set", "ci", "--node", "add"], "service")` and
`(&["--ledger", "l", "migrate"], "migrate")`.

In `exit_statuses_are_owned_by_the_cli`:
`exit_for(&Error::InvalidService(…)) == Exit::Usage`,
`exit_for(&Error::Unregistered(…)) == Exit::Failed`,
`exit_for(&Error::MigrationPending(…)) == Exit::Failed`.

- [ ] **Step 3: Write the failing CLI tests in `crates/registry/tests/cli.rs`**

Add to `Site`: `fn version1(&self)` (calls
`registry_testing::version1_ledger(&self.ledger)`), `fn entitlements(&self)
-> Vec<(String, String)>` (`SELECT rid, service FROM entitlements ORDER BY
rid, service`), `fn service_node(&self) -> Option<String>` (`SELECT node
FROM services WHERE service = 'ci'`), `fn user_version(&self) -> i64`.
Constants `DID` and `OTHER_DID`.

```rust
#[test]
fn entitle_and_revoke_envelopes_are_exact_and_report_their_change() {
    let site = Site::new("entitle");
    site.recorded(RID);
    let granted = site.run(&["entitle", RID, "ci"]);
    assert_eq!(granted.code, Some(0), "{}", granted.stdout);
    assert_eq!(granted.stdout, format!("{{\"command\":\"entitle\",\"ok\":true,\"rid\":\"{RID}\",\"service\":\"ci\",\"entitled\":true,\"error\":null}}\n"));
    assert!(granted.stderr.is_empty());
    assert_eq!(site.entitlements(), [(RID.to_owned(), "ci".to_owned())]);
    let repeated = site.run(&["entitle", RID, "ci"]);
    assert_eq!(repeated.code, Some(0));
    assert_eq!(repeated.envelope["entitled"], false);
    let revoked = site.run(&["revoke", RID, "ci"]);
    assert_eq!(revoked.stdout, format!("{{\"command\":\"revoke\",\"ok\":true,\"rid\":\"{RID}\",\"service\":\"ci\",\"revoked\":true,\"error\":null}}\n"));
    assert!(site.entitlements().is_empty());
    let again = site.run(&["revoke", RID, "ci"]);
    assert_eq!((again.code, &again.envelope["revoked"]), (Some(0), &serde_json::Value::Bool(false)));
    assert!(site.rad_calls().is_empty());
}

#[test]
fn entitle_refuses_an_unregistered_repository_and_accepts_a_pending_one() {
    // site.run(add OTHER_RID --no-reconcile) creates the ledger with a pending row
    // entitle RID → code 1; error("unregistered", false, &run); rid RID, service "ci", entitled false
    // entitle OTHER_RID → code 0, entitled true
    // revoke RID (unregistered) → code 0, revoked false
}

#[test]
fn entitle_revoke_and_service_set_input_errors_exit_two_before_the_ledger_is_opened() {
    // (&["entitle", "not-a-rid", "ci"], "invalid-rid", rid "not-a-rid", service null)
    // (&["entitle", RID, "pages"], "invalid-service", rid RID, service null)
    // (&["revoke", RID, "CI"], "invalid-service", rid RID, service null)
    // (&["service", "set", "ci", "--node", NID], "invalid-nid", service "ci", node null)
    // (&["service", "set", "ci", "--node", &format!("did:key:{}", &NID[1..])], "invalid-nid", service "ci", node null)
    // (&["service", "set", "pages", "--node", DID], "invalid-service", service null, node null)
    // each: code Some(2), error(code, false, &run), stderr empty; afterwards !site.ledger.exists()
}

#[test]
fn entitle_revoke_and_service_set_never_create_a_ledger() {
    // on a site with no ledger: each → code 1, error("ledger-failed", true), !site.ledger.exists()
}

#[test]
fn service_set_records_the_node_and_reports_whether_it_changed() {
    // ledger via add --no-reconcile
    // set DID → code 0, stdout exactly
    //   {"command":"service-set","ok":true,"rid":null,"service":"ci","node":"<DID>","set":true,"error":null}\n
    // set DID again → set false; set OTHER_DID → set true; site.service_node() == Some(OTHER_DID)
}

#[test]
fn migrate_moves_a_version_1_ledger_to_2_and_is_idempotent() {
    // site.version1(); migrate → code 0, stdout exactly
    //   {"command":"migrate","ok":true,"rid":null,"version":2,"migrated":true,"error":null}\n
    // migrate again → ok true, version 2, migrated false; site.user_version() == 2
    // a second Site with no ledger: migrate → code 1, error("ledger-failed", true),
    //   version null, migrated false, !ledger.exists()
}

#[test]
fn migrate_fails_lock_failed_while_a_reconciler_holds_the_lock() {
    // site.version1(); hold ledger.sqlite3.lock as busy_reconcile_and_restore… does
    // migrate → code 1, error("lock-failed", true), site.user_version() == 1
}

#[test]
fn a_version_1_ledger_refuses_every_command_and_the_worker_until_migrated() {
    let site = Site::new("migration-pending");
    site.version1();
    for arguments in [
        &["add", RID, "--signer", NID, "--no-reconcile"][..],
        &["remove", RID, "--signer", NID, "--no-reconcile"],
        &["status", RID],
        &["reconcile"],
        &["restore"],
        &["import"],
        &["entitle", RID, "ci"],
        &["revoke", RID, "ci"],
        &["service", "set", "ci", "--node", DID],
    ] {
        let refused = site.run(arguments);
        assert_eq!(refused.code, Some(1), "{arguments:?}: {}", refused.stdout);
        error("migration-pending", true, &refused);
    }
    assert_eq!(site.user_version(), 1);
    let _ = fs::remove_file(site.root.0.join("ledger.sqlite3.lock"));
    let worker = site.work();
    let envelope = worker.line();
    let (code, rest, _) = worker.finish();
    assert_eq!(code, Some(1));
    assert!(rest.is_empty());
    assert_eq!(envelope["command"], "work");
    assert_eq!(envelope["error"]["code"], "migration-pending");
    assert!(!site.root.0.join("ledger.sqlite3.lock").exists());
    assert!(site.rad_calls().is_empty());
}
```

(`reconcile`, `restore` and `import` take the lock before opening, so the
lock file exists after them; the worker check removes it first and asserts
`work` itself created none.)

Extend `parser_failures_keep_each_recognizable_command_envelope` with:

```rust
(&["entitle", RID], &["command", "ok", "rid", "service", "entitled", "error"], "entitle"),
(&["revoke"], &["command", "ok", "rid", "service", "revoked", "error"], "revoke"),
(&["service", "set", "ci"], &["command", "ok", "rid", "service", "node", "set", "error"], "service-set"),
(&["service"], &["command", "ok", "rid", "service", "node", "set", "error"], "service-set"),
(&["migrate", "--unexpected"], &["command", "ok", "rid", "version", "migrated", "error"], "migrate"),
```

Extend `help_prints_usage_without_an_envelope_or_journal`'s command list
with `"entitle"`, `"revoke"`, `"service"`, `"migrate"` and its help
invocations with `&["service", "set", "--help"]` and `&["migrate", "-h"]`.

- [ ] **Step 4: Write the failing conformance tests in `crates/registry/tests/conformance.rs`**

- `help_goes_to_stdout_and_exits_zero`: add `"entitle"`, `"revoke"`,
  `"service"`, `"migrate"` to the loop.
- `a_usage_failure_exits_two_in_the_commands_own_envelope`: add
  `"entitle"`, `"revoke"`, `"migrate"` to the loop; after it, run
  `site.command(&["service", "--no-such-option"])` and assert exit 2,
  `envelope["command"] == "service-set"`, `error.code == "invalid-option"`.
- `a_result_that_cannot_be_written_fails_a_command_that_succeeded`: add
  `&["entitle", RID, "ci"]`, `&["service", "set", "ci", "--node", DID]`
  and `&["migrate"]` (each on a site with `site.registered()`), and assert
  afterwards that the entitlement was recorded by running `entitle` again
  and reading `entitled: false`.

- [ ] **Step 5: Run the tests to verify they fail**

Run: `cargo test -p registry --test cli entitle` and `cargo test -p registry
--lib`
Expected: compile errors on the envelope constructors; CLI runs fail with
`invalid-option` because clap knows no `entitle`.

- [ ] **Step 6: Implement in `crates/registry/src/main.rs`**

```rust
enum Command { …,
    Entitle { rid: String, service: String },
    Revoke { rid: String, service: String },
    Service { #[command(subcommand)] command: ServiceCommand },
    Migrate,
}
#[derive(Subcommand)]
enum ServiceCommand { Set { service: String, #[arg(long)] node: String } }

#[derive(Serialize)] struct EntitleEnvelope { command: &'static str, ok: bool, rid: Option<String>, service: Option<String>, entitled: bool, error: Option<ErrorJson> }
#[derive(Serialize)] struct RevokeEnvelope { command: &'static str, ok: bool, rid: Option<String>, service: Option<String>, revoked: bool, error: Option<ErrorJson> }
#[derive(Serialize)] struct ServiceSetEnvelope { command: &'static str, ok: bool, rid: Option<String>, service: Option<String>, node: Option<String>, set: bool, error: Option<ErrorJson> }
#[derive(Serialize)] struct MigrateEnvelope { command: &'static str, ok: bool, rid: Option<String>, version: Option<i64>, migrated: bool, error: Option<ErrorJson> }

fn entitle_failure(rid: Option<&str>, service: Option<&str>, error: &Error) -> EntitleEnvelope
fn revoke_failure(rid: Option<&str>, service: Option<&str>, error: &Error) -> RevokeEnvelope
fn service_set_failure(service: Option<&str>, node: Option<&str>, error: &Error) -> ServiceSetEnvelope
fn migrate_failure(error: &Error) -> MigrateEnvelope
fn execute_entitle(ledger: &Path, rid: &str, service: &str, cancel: &CancellationToken) -> Output
fn execute_revoke(ledger: &Path, rid: &str, service: &str, cancel: &CancellationToken) -> Output
fn execute_service_set(ledger: &Path, service: &str, node: &str, cancel: &CancellationToken) -> Output
fn execute_migrate(ledger: &Path, cancel: &CancellationToken) -> Output
```

- Each `execute_*` parses in the stated order, tracking which inputs parsed
  for the echo rule, opens the ledger, calls the library and uses `finish`
  (no stderr line). `entitled` is `Entitled::Granted`; `revoked` is
  `Revoked::Revoked`; `set` is the library's `bool`; `version` is `Some(2)`
  on success.
- `exit_for`: `ErrorCode::InvalidService` joins the `Exit::Usage` arm.
- `parse_failure`: arms `"entitle"`, `"revoke"`, `"migrate"`, and
  `"service"` producing the `service-set` envelope with every echo null.
  `detected_command` already returns `service` for the nested command
  because `find_subcommand` finds the top-level word.
- `execute`: the new arms; `Command::Service { command: ServiceCommand::Set
  { service, node } }` calls `execute_service_set`.

- [ ] **Step 7: Run the tests to verify they pass**

Run: `cargo test -p registry` (the whole crate; `cli` and `conformance`
take minutes)
Expected: PASS.

- [ ] **Step 8: Commit**

```bash
git add crates/registry/src/main.rs crates/registry/tests crates/registry-testing/src/lib.rs
git commit -m "registry: entitle, revoke, service set and migrate commands"
```

---

### Task 6: `GET /registry/v1/services/{service}` and `serve` on a version-1 ledger

**Files:**
- Modify: `crates/registry/src/http/api.rs`
- Modify: `crates/registry/src/http/serve.rs`
- Modify: `crates/registry/src/translate.rs`
- Modify: `crates/registry/tests/http.rs`

**Interfaces:**
- Consumes: `Registry::service`, `ServiceStatus`, `Service` (Task 3);
  `registry_api::{Service as reply, NodeDid}` (Task 4);
  `registry_testing::version1_ledger` (Task 5).
- Produces: `translate::service(service: Service, status: ServiceStatus) ->
  api::Service`; the route; `serve` starting through `migration-pending`.

- [ ] **Step 1: Write the failing router tests in `api.rs`'s test module**

Helpers: `fn service_uri(query: &str) -> String` giving
`/registry/v1/services/ci{query}`; `fn fixture(name: &str) -> Value`
parsing `include_str!("../../../registry-api/tests/v1/<name>")`.

```rust
#[tokio::test]
async fn the_ci_service_answers_the_v1_fixture_exactly() {
    // harness; SQL on harness.site.ledger: INSERT INTO repositories VALUES
    //   (RID, NOW), (LAST_RID, NOW); INSERT INTO entitlements VALUES
    //   (RID, 'ci', NOW), (LAST_RID, 'ci', NOW); INSERT INTO services VALUES ('ci', DID)
    let (status, headers, body) = send(&harness.router, Method::GET, &service_uri(""), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(body, fixture("service-ci.json"));
    assert!(harness.audit.0.lock().expect("audit lock").is_empty());
}

#[tokio::test]
async fn an_unset_service_node_answers_the_unset_fixture() {
    // fresh harness → body == fixture("service-ci-unset.json")
}

#[tokio::test]
async fn the_ci_service_lists_only_complete_registrations_in_rid_order() {
    // repositories RID, RID_B, restoring, unverified; pending (restoring, NULL, NOW),
    //   (unverified, NID, NOW); entitlements for all four
    // body["repositories"] == json!(sorted Rid order of [RID, RID_B, restoring])
}

#[tokio::test]
async fn only_a_known_service_path_answers() {
    for uri in ["/registry/v1/services/pages", "/registry/v1/services/CI",
                "/registry/v1/services/ci/", "/registry/v1/services"] {
        // GET → assert_error(status, &body, NOT_FOUND, "invalid-request", false)
    }
    // PUT service_uri("") → METHOD_NOT_ALLOWED invalid-request
    // GET service_uri("?x=1") and service_uri("?=") → BAD_REQUEST invalid-request
    // GET service_uri("?") → OK
}

#[tokio::test]
async fn the_service_shares_the_status_limit() {
    // Limits { statuses: 0, .. } → SERVICE_UNAVAILABLE busy, retryable
}

#[tokio::test]
async fn a_version_1_ledger_answers_migration_pending_until_migrated() {
    let harness = harness(Limits::default());
    std::fs::remove_file(&harness.site.ledger).expect("remove ledger");
    registry_testing::version1_ledger(&harness.site.ledger);
    // GET service_uri("") → 503 "migration-pending" retryable true
    // GET status_uri("") → 503 "migration-pending"
    // PUT with harness.header(&key(1), Action::Add, RID) → 503 "migration-pending"
    // GET /registry → 200; POST /registry/v1/challenges → 201
    // Registry::open_for_migrate(&harness.site.ledger).unwrap().migrate(&CancellationToken::new()).unwrap()
    // GET service_uri("") → 200 and body == fixture("service-ci-unset.json")
}
```

Extend `library_errors_map_to_their_http_status` with
`(Error::MigrationPending(String::new()), StatusCode::SERVICE_UNAVAILABLE)`
and `every_refusal_is_never_cached` with `(Method::GET,
"/registry/v1/services/pages")`.

- [ ] **Step 2: Write the failing service tests in `crates/registry/tests/http.rs`**

In `serves_on_the_reported_address_until_sigterm`, after the status check:

```rust
let service = http(address, "GET", "/registry/v1/services/ci", &[]);
assert_eq!(service.status, 200, "{}", service.body);
assert_eq!(service.header("cache-control"), Some("no-store"));
assert_eq!(service.json(), serde_json::json!({"service": "ci", "node": null, "repositories": []}));
assert_eq!(http(address, "GET", "/registry/v1/services/pages", &[]).status, 404);
```

Add:

```rust
#[test]
fn serve_starts_on_a_version_1_ledger_and_answers_migration_pending() {
    // registry_testing::version1_ledger(&ledger); spawn serve; first stderr line is
    //   registry-listening; GET /registry/v1/services/ci → 503 with
    //   json()["error"]["code"] == "migration-pending" and ["retryable"] == true;
    //   GET /registry/v1/repositories/RID → 503 migration-pending;
    //   GET /registry → 200; POST /registry/v1/challenges → 201;
    //   SIGTERM → wait_bounded success
}

#[test]
fn serve_stops_before_listening_on_every_other_ledger_error() {
    // a ledger created by Registry::open then `PRAGMA user_version = 3` → failed(&output)
    // a ledger with VERSION1_SCHEMA then `PRAGMA user_version = 2` → failed(&output)
    // each: the file still exists and its user_version is unchanged
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `cargo test -p registry --lib http::api::tests::the_ci_service` and
`cargo test -p registry --test http serve_starts_on_a_version_1`
Expected: 404 where 200 is expected; `serve` exits 1 on the version-1
ledger.

- [ ] **Step 4: Implement**

`translate.rs`:

```rust
/// The reply to `GET /registry/v1/services/{service}`.
#[must_use]
pub fn service(service: Service, status: ServiceStatus) -> api::Service
// service: service.as_str().to_owned(); node: status.node.map(|node| api::NodeDid::from(*node.nid()));
// repositories: status.repositories
```

`seed_radicle::Nid` and `radicle_core::NodeId` are the same type, as
`translate::added` already relies on for RIDs. Should `Nid` turn out not to
be `Copy`, drop `Copy` from both `NodeDid` types and clone here.

with a unit test `a_service_status_keeps_its_members` asserting the JSON for
a set node with two RIDs and for an unset node.

`api.rs`:
- `router`: `.route(&format!("{PREFIX}/services/{{service}}"),
  get(service_status))`.
- `async fn service_status(State(shared): State<Arc<Shared>>, service:
  Result<Path<String>, PathRejection>, RawQuery(query): RawQuery) ->
  Response` delegating to `async fn service_response(shared: &Arc<Shared>,
  service: Result<Path<String>, PathRejection>, query: Option<String>) ->
  Result<Response, ApiError>`: the path segment parses with
  `Service::from_str`, and a rejection or an unknown name is
  `ApiError::Unrouted(StatusCode::NOT_FOUND)`; `no_query(query, "a service
  takes no query")`; `acquire(&shared.statuses, "too many status requests
  are running")`; `blocking(permit, move |_| Registry::open_existing(&config.ledger)?.service(service))`;
  `ok(StatusCode::OK, translate::service(service, status))`. No audit line.

`serve.rs`, `config()`: replace the `open_existing` line with a match that
lets `Err(error) if error.code() == ErrorCode::MigrationPending` through
and maps every other error to its string as before. Document above it that
a ledger awaiting migration is the one error the service starts through, so
add, remove, status and the service endpoint answer `503 migration-pending`
until the operator migrates.

- [ ] **Step 5: Run the tests to verify they pass**

Run: `cargo test -p registry`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/registry/src crates/registry/tests/http.rs
git commit -m "registry: serve GET /registry/v1/services/{service} and start on a ledger awaiting migration"
```

---

### Task 7: Contracts, operator guide and changelog

**Files:**
- Modify: `contracts/registry.md`
- Modify: `contracts/registry-api.md`
- Modify: `docs/registry.md`
- Modify: `CHANGELOG.md`

The workspace README's package table describes the `registry` crate without
listing its commands, so it does not change.

- [ ] **Step 1: `contracts/registry.md`**

- Rust library API: `Registry::open` opens the version-2 ledger; a version-1
  ledger is `migration-pending` from every constructor but
  `open_for_migrate`, which locks first (`lock-failed` when held) and skips
  the version check for `migrate(cancellation)`, returning whether the call
  moved the ledger. New bullets for `Service` (closed; `ci`; `FromStr`
  refuses any other name as `invalid-service`), `NodeDid` (`did:key:` plus
  a canonical NID; `invalid-nid` otherwise; prints as stored),
  `entitle(rid, service, cancellation)` returning `Entitled` (`Granted`,
  `AlreadyEntitled`; a RID without a `repositories` row is `unregistered`;
  a pending registration may be entitled), `revoke(rid, service,
  cancellation)` returning `Revoked` (`Revoked`, `NotEntitled`, including
  for a RID the registry does not hold), `set_service_node(service, node,
  cancellation)` returning whether the stored node changed, and
  `service(service)` returning `ServiceStatus`: the node or null, and the
  entitled RIDs whose registration is complete, in RID order, through a
  read-only connection.
- CLI grammar: the four lines from the spec.
- Ledger: version 2 is version 1 plus the spec's two `CREATE TABLE`
  statements; `PRAGMA user_version = 2`; every connection runs `PRAGMA
  foreign_keys = ON` before any transaction and confirms it; validation on
  open runs its reads inside one transaction and accepts exactly version 2
  with the four tables, their exact column layouts and the foreign key read
  through `PRAGMA foreign_key_list`; version 1 with the exact version-1
  layout is `migration-pending`; any other version is `unsupported-schema`;
  a known version with another layout is `corrupt-state`. Removal and
  rejection drop entitlements by the cascade.
- New section "Entitlements and services" after "Add and remove": `entitle`
  and `revoke` validate RID and service before opening the ledger and open
  an existing ledger only; `service set` validates the DID likewise; the
  change rules above; `granted_at`, `service` and `node` are validated when
  read and a malformed value is `corrupt-state`; no audit line.
- New section "Migration" after "Status and import": `migrate` takes the
  reconcile lock first, validates the version-1 layout exactly, creates the
  two tables and sets the version in one `BEGIN IMMEDIATE` transaction, is
  a no-op on version 2, never creates a ledger; between a deploy and the
  migration every command and both services get `migration-pending`;
  `work` is refused before it touches the lock and its unit restarts it.
- Result envelopes: the four bullets from the task-5 table, with the echo
  rule ("`rid`, `service` and `node` are echoed when they parsed and null
  when they did not; on failure the flag is false and `version` null").
- Closed errors: the three rows from the spec's table, and `invalid-nid`'s
  row names a `--node` that is not a `did:key` of a canonical NID.

- [ ] **Step 2: `contracts/registry-api.md`**

- Endpoints table: `GET /registry/v1/services/{service}` | none | "Report
  the service's node and entitled repositories. Added within v1."
- New subsection "### Service" after "### Status": the spec's example reply;
  `node` is a string or null and always present; `repositories` lists the
  entitled RIDs whose registration is complete in RID order, the `Rid`
  type's own ordering by the identifier's bytes, which differs from text
  order when two RIDs encode to different lengths; empty when none. A
  `{service}` that is not a known service name is `404 invalid-request`; a
  non-empty query `invalid-request`; any other method `405`;
  `Cache-Control: no-store`; shares status's 32 slots and `busy`.
- Errors table: the 503 row reads "`busy`, `migration-pending` and every
  other retryable registry contract code".
- Evolution, "Added endpoints": replace "None has been added so far" with
  the endpoint's name and that its reply's three members are its baseline,
  fixed in `service-ci.json` and `service-ci-unset.json`.
- Test table: a row for the service reply's fixtures and `v1.rs`.
- Service section: after "The ledger must already exist", the exception: a
  ledger at version 1 awaiting `registry migrate` is the one ledger error
  the service starts through; it writes `registry-listening` and answers
  every request that opens the ledger with `503 migration-pending` until
  the operator migrates; every other ledger error stops it before it
  listens.

- [ ] **Step 3: `docs/registry.md`**

- New section "Entitle repositories to a service" after "Add and remove
  repositories": the three commands with the guide's paths, an example
  `service set ci --node did:key:…`, what `entitled`, `revoked` and `set`
  report, that entitling is possible while a registration is pending and
  the endpoint lists the repository once the seed verifies it, that
  removing or rejecting a repository drops its entitlements, and what the
  CI guest's poller does with `GET /registry/v1/services/ci`: it learns
  WeForge's CI node and the repositories it may serve from the seed's
  registry, never from a repository's own key list.
- Upgrade: after the install and restart commands, the migration step in
  order: install, restart the services, `registry migrate`, confirm. Say
  that between the restart and the migration both services answer
  `migration-pending` for about a minute, the worker exits and its unit
  restarts it after 60 seconds, and `registry migrate` with the guide's
  paths; then confirm with `registry status` and
  `curl -sS https://seed.weforge.build/registry/v1/services/ci`.
- Back up and restore: the backup carries entitlements and the service node
  as well.

- [ ] **Step 4: `CHANGELOG.md`, under 0.2.0**

Bullets: ledger version 2 with `entitlements` and `services`, and
`registry migrate`; `registry entitle`, `registry revoke` and `registry
service set`; `GET /registry/v1/services/{service}` with its two fixtures;
the codes `invalid-service`, `unregistered` and `migration-pending`, the
last retryable, and that `registry serve` starts on a ledger awaiting
migration; `weforge-registry-api` gains `CI`, `service_path`, `NodeDid` and
`Service`.

- [ ] **Step 5: Verify the documents against the code**

Run: `grep -n 'migration-pending\|services/{service}\|service set' contracts/registry.md contracts/registry-api.md docs/registry.md CHANGELOG.md`
Expected: each file names the parts Steps 1 to 4 assign it. Read each
changed section once as a stranger; a sentence that restates the previous
one goes.

- [ ] **Step 6: Run every check and commit**

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo xtask check-versions
cargo xtask check-macos
git add contracts docs/registry.md CHANGELOG.md
git commit -m "docs: the registry's entitlements, service node, migration and services endpoint"
```

Expected: every check passes; `check-versions` reports no changed fixture.
