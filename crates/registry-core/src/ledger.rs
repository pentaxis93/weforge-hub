use std::path::{Path, PathBuf};

use seed_radicle::{Nid, Rid, Scope, SeedPolicy, SeedingPolicy};
use sqlite::{Connection, OpenFlags, State};

use crate::{
    Added, Entitled, Error, NodeDid, Registration, Removed, Request, Revoked, Service,
    ServiceStatus, Timestamp, parse_nid, parse_rid,
};

const SCHEMA_VERSION: i64 = 2;

const VERSION2_TABLES: &str = "CREATE TABLE entitlements (
         rid TEXT NOT NULL REFERENCES repositories(rid) ON DELETE CASCADE,
         service TEXT NOT NULL,
         granted_at TEXT NOT NULL,
         PRIMARY KEY (rid, service)
     );
     CREATE TABLE services (
         service TEXT NOT NULL PRIMARY KEY,
         node TEXT NOT NULL
     );";

pub(crate) enum Layout {
    Version1,
    Version2,
}

/// One request the seed has not finished.
#[derive(Clone, Debug)]
pub(crate) struct PendingWork {
    /// The request, which a settlement must match.
    pub(crate) request: Request,
    /// The state the repository is in while this work is due.
    pub(crate) registration: Registration,
}

type ImportSets = (Vec<Rid>, Vec<Rid>, Vec<Rid>);

#[derive(Debug)]
pub(crate) struct Ledger {
    path: PathBuf,
}

pub(crate) struct LedgerTx<'connection> {
    connection: &'connection Connection,
}

/// Whether a remove has a registration to end: `Ok(false)` when the
/// repository is unregistered or already deregistering.
pub(crate) fn removable(registration: &Registration) -> Result<bool, Error> {
    match registration {
        Registration::Unregistered | Registration::Deregistering { .. } => Ok(false),
        Registration::Pending { .. } => Err(Error::UnverifiedAdd(
            "repository add is not yet verified".to_owned(),
        )),
        Registration::Registered {
            restore_requested_at: Some(_),
            ..
        } => Err(Error::ReconciliationPending(
            "repository has unfinished reconciliation".to_owned(),
        )),
        Registration::Registered {
            restore_requested_at: None,
            ..
        } => Ok(true),
    }
}

fn ledger_error(action: &str, error: impl std::fmt::Display) -> Error {
    let detail = error.to_string();
    let message = format!("cannot {action} registry ledger: {detail}");
    if detail.to_ascii_lowercase().contains("locked")
        || detail.to_ascii_lowercase().contains("busy")
    {
        Error::LedgerContention(message)
    } else {
        Error::LedgerFailed(message)
    }
}

fn execute(connection: &Connection, sql: &str, action: &str) -> Result<(), Error> {
    connection
        .execute(sql)
        .map_err(|error| ledger_error(action, error))
}

fn configure(connection: &mut Connection) -> Result<(), Error> {
    connection
        .set_busy_timeout(5_000)
        .map_err(|error| ledger_error("open", error))?;
    execute(connection, "PRAGMA foreign_keys = ON", "configure")?;
    let mut statement = connection
        .prepare("PRAGMA foreign_keys")
        .map_err(|error| ledger_error("configure", error))?;
    if statement
        .next()
        .map_err(|error| ledger_error("configure", error))?
        != State::Row
        || statement
            .read::<i64, _>(0)
            .map_err(|error| ledger_error("configure", error))?
            != 1
    {
        return Err(Error::LedgerFailed(
            "cannot enforce foreign keys in registry ledger".to_owned(),
        ));
    }
    Ok(())
}

fn schema_names(connection: &Connection) -> Result<Vec<String>, Error> {
    let mut statement = connection
        .prepare(
            "SELECT name FROM sqlite_master \
             WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )
        .map_err(|error| ledger_error("inspect", error))?;
    let mut names = Vec::new();
    while statement
        .next()
        .map_err(|error| ledger_error("inspect", error))?
        == State::Row
    {
        names.push(
            statement
                .read::<String, _>(0)
                .map_err(|error| ledger_error("inspect", error))?,
        );
    }
    Ok(names)
}

fn columns(
    connection: &Connection,
    table: &'static str,
) -> Result<Vec<(String, String, i64, i64)>, Error> {
    let sql = match table {
        "repositories" => "PRAGMA table_info(repositories)",
        "pending" => "PRAGMA table_info(pending)",
        "entitlements" => "PRAGMA table_info(entitlements)",
        "services" => "PRAGMA table_info(services)",
        _ => return Err(Error::CorruptState("unknown ledger table".to_owned())),
    };
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| ledger_error("inspect", error))?;
    let mut columns = Vec::new();
    while statement
        .next()
        .map_err(|error| ledger_error("inspect", error))?
        == State::Row
    {
        columns.push((
            statement
                .read::<String, _>(1)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<String, _>(2)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<i64, _>(3)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<i64, _>(5)
                .map_err(|error| ledger_error("inspect", error))?,
        ));
    }
    Ok(columns)
}

fn validate_entitlements_foreign_key(connection: &Connection) -> Result<(), Error> {
    let mut statement = connection
        .prepare("PRAGMA foreign_key_list(entitlements)")
        .map_err(|error| ledger_error("inspect", error))?;
    let mut foreign_keys = Vec::new();
    while statement
        .next()
        .map_err(|error| ledger_error("inspect", error))?
        == State::Row
    {
        foreign_keys.push((
            statement
                .read::<String, _>(2)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<String, _>(3)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<Option<String>, _>(4)
                .map_err(|error| ledger_error("inspect", error))?,
            statement
                .read::<String, _>(6)
                .map_err(|error| ledger_error("inspect", error))?,
        ));
    }
    if foreign_keys
        != [(
            "repositories".to_owned(),
            "rid".to_owned(),
            Some("rid".to_owned()),
            "CASCADE".to_owned(),
        )]
    {
        return Err(Error::CorruptState(
            "entitlements table has an unexpected foreign key".to_owned(),
        ));
    }
    Ok(())
}

fn inspect_layout(connection: &Connection) -> Result<Layout, Error> {
    let mut version = connection
        .prepare("PRAGMA user_version")
        .map_err(|error| ledger_error("inspect", error))?;
    if version
        .next()
        .map_err(|error| ledger_error("inspect", error))?
        != State::Row
    {
        return Err(Error::CorruptState(
            "registry ledger has no schema version".to_owned(),
        ));
    }
    let version = version
        .read::<i64, _>(0)
        .map_err(|error| ledger_error("inspect", error))?;
    if version != 1 && version != SCHEMA_VERSION {
        return Err(Error::UnsupportedSchema(format!(
            "unsupported registry schema version: {version}"
        )));
    }
    let names = schema_names(connection)?;
    if (version == 1 && names != ["pending", "repositories"])
        || (version == SCHEMA_VERSION
            && names != ["entitlements", "pending", "repositories", "services"])
    {
        return Err(Error::CorruptState(
            "registry ledger has unexpected tables".to_owned(),
        ));
    }
    let repositories = vec![
        ("rid".to_owned(), "TEXT".to_owned(), 0, 1),
        ("added_at".to_owned(), "TEXT".to_owned(), 1, 0),
    ];
    if columns(connection, "repositories")? != repositories {
        return Err(Error::CorruptState(
            "repositories table has an unexpected schema".to_owned(),
        ));
    }
    let pending = vec![
        ("rid".to_owned(), "TEXT".to_owned(), 0, 1),
        ("requested_by".to_owned(), "TEXT".to_owned(), 0, 0),
        ("requested_at".to_owned(), "TEXT".to_owned(), 1, 0),
    ];
    if columns(connection, "pending")? != pending {
        return Err(Error::CorruptState(
            "pending table has an unexpected schema".to_owned(),
        ));
    }
    if version == 1 {
        return Ok(Layout::Version1);
    }
    let entitlements = vec![
        ("rid".to_owned(), "TEXT".to_owned(), 1, 1),
        ("service".to_owned(), "TEXT".to_owned(), 1, 2),
        ("granted_at".to_owned(), "TEXT".to_owned(), 1, 0),
    ];
    if columns(connection, "entitlements")? != entitlements {
        return Err(Error::CorruptState(
            "entitlements table has an unexpected schema".to_owned(),
        ));
    }
    let services = vec![
        ("service".to_owned(), "TEXT".to_owned(), 1, 1),
        ("node".to_owned(), "TEXT".to_owned(), 1, 0),
    ];
    if columns(connection, "services")? != services {
        return Err(Error::CorruptState(
            "services table has an unexpected schema".to_owned(),
        ));
    }
    validate_entitlements_foreign_key(connection)?;
    Ok(Layout::Version2)
}

fn layout(connection: &Connection) -> Result<Layout, Error> {
    execute(connection, "BEGIN", "inspect")?;
    let result = inspect_layout(connection).and_then(|layout| {
        execute(connection, "COMMIT", "inspect")?;
        Ok(layout)
    });
    if result.is_err() {
        let _ = connection.execute("ROLLBACK");
    }
    result
}

fn validate_schema(connection: &Connection) -> Result<(), Error> {
    match layout(connection)? {
        Layout::Version2 => Ok(()),
        Layout::Version1 => Err(Error::MigrationPending(
            "registry ledger is schema version 1; run registry migrate".to_owned(),
        )),
    }
}

fn parse_repository(rid: &str, added_at: &str) -> Result<(Rid, Timestamp), Error> {
    let rid = parse_rid(rid)
        .map_err(|_| Error::CorruptState("ledger contains an invalid repository ID".to_owned()))?;
    Ok((rid, added_at.parse()?))
}

fn parse_service(value: &str) -> Result<Service, Error> {
    value
        .parse()
        .map_err(|_| Error::CorruptState("ledger contains an invalid service name".to_owned()))
}

fn parse_node(value: &str) -> Result<NodeDid, Error> {
    value
        .parse()
        .map_err(|_| Error::CorruptState("ledger contains an invalid service node".to_owned()))
}

fn parse_pending(
    rid: &str,
    requested_by: Option<String>,
    requested_at: &str,
) -> Result<Request, Error> {
    let rid = parse_rid(rid)
        .map_err(|_| Error::CorruptState("ledger contains an invalid pending RID".to_owned()))?;
    let requested_by = requested_by
        .map(|value| {
            parse_nid(&value).map_err(|_| {
                Error::CorruptState("ledger contains an invalid requester NID".to_owned())
            })
        })
        .transpose()?;
    Ok(Request {
        rid,
        requested_by,
        requested_at: requested_at.parse()?,
    })
}

fn parse_pending_join(
    rid: Option<String>,
    requested_by: Option<String>,
    requested_at: Option<String>,
) -> Result<Option<Request>, Error> {
    match (rid, requested_at) {
        (Some(rid), Some(requested_at)) => {
            parse_pending(&rid, requested_by, &requested_at).map(Some)
        }
        (None, None) => Ok(None),
        _ => Err(Error::CorruptState(
            "ledger join is inconsistent".to_owned(),
        )),
    }
}

impl Ledger {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = &std::path::absolute(path.as_ref()).map_err(|error| {
            Error::LedgerFailed(format!("cannot resolve registry ledger path: {error}"))
        })?;
        if !path.parent().is_some_and(Path::is_dir) {
            return Err(Error::LedgerFailed(format!(
                "cannot open registry ledger: parent directory does not exist: {}",
                path.display()
            )));
        }
        let mut connection = Connection::open(path).map_err(|error| ledger_error("open", error))?;
        configure(&mut connection)?;
        execute(&connection, "PRAGMA journal_mode = DELETE", "configure")?;
        execute(&connection, "PRAGMA synchronous = FULL", "configure")?;
        execute(&connection, "BEGIN IMMEDIATE", "open")?;
        let names = schema_names(&connection)?;
        let mut version = connection
            .prepare("PRAGMA user_version")
            .map_err(|error| ledger_error("inspect", error))?;
        let state = version
            .next()
            .map_err(|error| ledger_error("inspect", error))?;
        let user_version = if state == State::Row {
            version
                .read::<i64, _>(0)
                .map_err(|error| ledger_error("inspect", error))?
        } else {
            -1
        };
        drop(version);
        if user_version == 0 && names.is_empty() {
            if let Err(error) = execute(
                &connection,
                &format!(
                    "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL);\
                     CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL);\
                     {VERSION2_TABLES}\
                     PRAGMA user_version = {SCHEMA_VERSION};\
                     COMMIT"
                ),
                "initialize",
            ) {
                let _ = connection.execute("ROLLBACK");
                return Err(error);
            }
        } else {
            execute(&connection, "ROLLBACK", "open")?;
        }
        validate_schema(&connection)?;
        Ok(Self {
            path: path.to_owned(),
        })
    }

    pub(crate) fn open_existing(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = std::path::absolute(path.as_ref()).map_err(|error| {
            Error::LedgerFailed(format!("cannot resolve registry ledger path: {error}"))
        })?;
        if !path.is_file() {
            return Err(Error::LedgerFailed(format!(
                "registry ledger does not exist: {}",
                path.display()
            )));
        }
        let ledger = Self { path };
        ledger.connection(true)?;
        Ok(ledger)
    }

    pub(crate) fn open_for_migrate(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = std::path::absolute(path.as_ref()).map_err(|error| {
            Error::LedgerFailed(format!("cannot resolve registry ledger path: {error}"))
        })?;
        if !path.is_file() {
            return Err(Error::LedgerFailed(format!(
                "registry ledger does not exist: {}",
                path.display()
            )));
        }
        let ledger = Self { path };
        ledger.raw_connection()?;
        Ok(ledger)
    }

    /// Whether the ledger is already the current version; an exact version 1
    /// is not, and every other layout is the open error.
    pub(crate) fn is_current(&self) -> Result<bool, Error> {
        Ok(matches!(layout(&self.raw_connection()?)?, Layout::Version2))
    }

    fn raw_connection(&self) -> Result<Connection, Error> {
        let mut connection =
            Connection::open_with_flags(&self.path, OpenFlags::new().with_read_write())
                .map_err(|error| ledger_error("open", error))?;
        configure(&mut connection)?;
        Ok(connection)
    }

    pub(crate) fn migrate(&self) -> Result<bool, Error> {
        let connection = self.raw_connection()?;
        execute(&connection, "BEGIN IMMEDIATE", "migrate")?;
        let result = (|| match inspect_layout(&connection)? {
            Layout::Version2 => {
                execute(&connection, "ROLLBACK", "migrate")?;
                Ok(false)
            }
            Layout::Version1 => {
                execute(&connection, VERSION2_TABLES, "migrate")?;
                execute(
                    &connection,
                    &format!("PRAGMA user_version = {SCHEMA_VERSION}"),
                    "migrate",
                )?;
                execute(&connection, "COMMIT", "migrate")?;
                Ok(true)
            }
        })();
        if result.is_err() {
            let _ = connection.execute("ROLLBACK");
        }
        result
    }

    fn connection(&self, read_only: bool) -> Result<Connection, Error> {
        let flags = if read_only {
            OpenFlags::new().with_read_only()
        } else {
            OpenFlags::new().with_read_write()
        };
        let mut connection = Connection::open_with_flags(&self.path, flags)
            .map_err(|error| ledger_error("open", error))?;
        configure(&mut connection)?;
        validate_schema(&connection)?;
        Ok(connection)
    }

    fn immediate<T>(
        &self,
        action: &str,
        operation: impl FnOnce(&LedgerTx<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let connection = self.connection(false)?;
        execute(&connection, "BEGIN IMMEDIATE", action)?;
        let tx = LedgerTx {
            connection: &connection,
        };
        match operation(&tx) {
            Ok(value) => {
                execute(&connection, "COMMIT", action)?;
                Ok(value)
            }
            Err(error) => {
                let _ = connection.execute("ROLLBACK");
                Err(error)
            }
        }
    }

    pub(crate) fn add(&self, rid: &Rid, signer: &Nid, now: Timestamp) -> Result<Added, Error> {
        self.immediate("add repository to", |tx| {
            let previous = tx.pending(rid)?;
            let added_at = tx.repository(rid)?.map(|(_, added_at)| added_at);
            match Registration::from_rows(added_at, previous.clone()) {
                Registration::Pending { requested_by, .. } if requested_by != *signer => {
                    return Err(Error::UnverifiedAdd(
                        "another signer's add of this repository is not yet verified".to_owned(),
                    ));
                }
                Registration::Pending { .. } => return Ok(Added::AlreadyPending),
                Registration::Registered { .. } => return Ok(Added::AlreadyRegistered),
                Registration::Unregistered | Registration::Deregistering { .. } => {}
            }
            let requested_at = if previous.as_ref().is_some_and(|pending| {
                pending.requested_by.as_ref() == Some(signer) && pending.requested_at == now
            }) {
                now.next_second()?
            } else {
                now
            };
            let (added_at, requested_at) = (now.to_string(), requested_at.to_string());
            let mut insert = tx
                .connection
                .prepare("INSERT INTO repositories (rid, added_at) VALUES (?, ?)")
                .map_err(|error| ledger_error("add repository to", error))?;
            insert
                .bind((1, rid.to_string().as_str()))
                .and_then(|()| insert.bind((2, added_at.as_str())))
                .and_then(|()| insert.next().map(|_| ()))
                .map_err(|error| ledger_error("add repository to", error))?;
            let mut pending = tx
                .connection
                .prepare(
                    "INSERT INTO pending (rid, requested_by, requested_at) VALUES (?, ?, ?) \
                 ON CONFLICT(rid) DO UPDATE SET requested_by=excluded.requested_by, \
                 requested_at=excluded.requested_at",
                )
                .map_err(|error| ledger_error("add repository to", error))?;
            let rid_text = rid.to_string();
            let signer_text = signer.to_string();
            pending
                .bind((1, rid_text.as_str()))
                .and_then(|()| pending.bind((2, signer_text.as_str())))
                .and_then(|()| pending.bind((3, requested_at.as_str())))
                .and_then(|()| pending.next().map(|_| ()))
                .map_err(|error| ledger_error("add repository to", error))?;
            Ok(Added::Requested)
        })
    }

    pub(crate) fn entitle(
        &self,
        rid: &Rid,
        service: Service,
        now: Timestamp,
    ) -> Result<Entitled, Error> {
        self.immediate("entitle repository in", |tx| {
            if tx.repository(rid)?.is_none() {
                return Err(Error::Unregistered(
                    "the registry holds nothing for the repository".to_owned(),
                ));
            }
            if tx.entitlement(rid, service)?.is_some() {
                return Ok(Entitled::AlreadyEntitled);
            }
            let mut insert = tx
                .connection
                .prepare("INSERT INTO entitlements (rid, service, granted_at) VALUES (?, ?, ?)")
                .map_err(|error| ledger_error("entitle repository in", error))?;
            let rid = rid.to_string();
            let granted_at = now.to_string();
            insert
                .bind((1, rid.as_str()))
                .and_then(|()| insert.bind((2, service.as_str())))
                .and_then(|()| insert.bind((3, granted_at.as_str())))
                .and_then(|()| insert.next().map(|_| ()))
                .map_err(|error| ledger_error("entitle repository in", error))?;
            Ok(Entitled::Granted)
        })
    }

    pub(crate) fn revoke(&self, rid: &Rid, service: Service) -> Result<Revoked, Error> {
        self.immediate("revoke entitlement in", |tx| {
            let mut delete = tx
                .connection
                .prepare("DELETE FROM entitlements WHERE rid = ? AND service = ?")
                .map_err(|error| ledger_error("revoke entitlement in", error))?;
            let rid = rid.to_string();
            delete
                .bind((1, rid.as_str()))
                .and_then(|()| delete.bind((2, service.as_str())))
                .and_then(|()| delete.next().map(|_| ()))
                .map_err(|error| ledger_error("revoke entitlement in", error))?;
            Ok(if tx.connection.change_count() == 1 {
                Revoked::Revoked
            } else {
                Revoked::NotEntitled
            })
        })
    }

    pub(crate) fn set_service_node(&self, service: Service, node: &NodeDid) -> Result<bool, Error> {
        self.immediate("set service node in", |tx| {
            let previous = tx.service_node(service)?;
            let mut insert = tx
                .connection
                .prepare(
                    "INSERT INTO services (service, node) VALUES (?, ?) \
                     ON CONFLICT(service) DO UPDATE SET node = excluded.node",
                )
                .map_err(|error| ledger_error("set service node in", error))?;
            let node_text = node.to_string();
            insert
                .bind((1, service.as_str()))
                .and_then(|()| insert.bind((2, node_text.as_str())))
                .and_then(|()| insert.next().map(|_| ()))
                .map_err(|error| ledger_error("set service node in", error))?;
            Ok(previous.as_ref() != Some(node))
        })
    }

    pub(crate) fn service(&self, service: Service) -> Result<ServiceStatus, Error> {
        let connection = self.connection(true)?;
        execute(&connection, "BEGIN", "read")?;
        let result = (|| {
            let tx = LedgerTx {
                connection: &connection,
            };
            let node = tx.service_node(service)?;
            let mut statement = connection
                .prepare(
                    "SELECT e.rid, e.service, e.granted_at, r.added_at, \
                     p.rid, p.requested_by, p.requested_at FROM entitlements e \
                     JOIN repositories r ON r.rid = e.rid LEFT JOIN pending p ON p.rid = e.rid \
                     ORDER BY e.rid",
                )
                .map_err(|error| ledger_error("read", error))?;
            let mut repositories = Vec::new();
            while statement
                .next()
                .map_err(|error| ledger_error("read", error))?
                == State::Row
            {
                let rid: String = statement
                    .read(0)
                    .map_err(|error| ledger_error("read", error))?;
                let service_name: String = statement
                    .read(1)
                    .map_err(|error| ledger_error("read", error))?;
                let granted_at: String = statement
                    .read(2)
                    .map_err(|error| ledger_error("read", error))?;
                let added_at: String = statement
                    .read(3)
                    .map_err(|error| ledger_error("read", error))?;
                let (rid, added_at) = parse_repository(&rid, &added_at)?;
                let row_service = parse_service(&service_name)?;
                let _: Timestamp = granted_at.parse()?;
                let pending_rid: Option<String> = statement
                    .read(4)
                    .map_err(|error| ledger_error("read", error))?;
                let requested_by: Option<String> = statement
                    .read(5)
                    .map_err(|error| ledger_error("read", error))?;
                let requested_at: Option<String> = statement
                    .read(6)
                    .map_err(|error| ledger_error("read", error))?;
                let pending = parse_pending_join(pending_rid, requested_by, requested_at)?;
                if row_service == service
                    && Registration::from_rows(Some(added_at), pending).is_registered()
                {
                    repositories.push(rid);
                }
            }
            repositories.sort();
            execute(&connection, "COMMIT", "read")?;
            Ok(ServiceStatus { node, repositories })
        })();
        if result.is_err() {
            let _ = connection.execute("ROLLBACK");
        }
        result
    }

    pub(crate) fn pending(&self) -> Result<Vec<PendingWork>, Error> {
        self.pending_ordered("p.rid")
    }

    /// Pending rows oldest first. `requested_at` has one-second precision,
    /// so rows recorded in the same second follow SQLite's `rowid`, the order
    /// in which they were recorded.
    pub(crate) fn pending_by_arrival(&self) -> Result<Vec<PendingWork>, Error> {
        self.pending_ordered("p.requested_at, p.rowid")
    }

    fn pending_ordered(&self, order: &'static str) -> Result<Vec<PendingWork>, Error> {
        let connection = self.connection(true)?;
        let mut statement = connection
            .prepare(format!(
                "SELECT p.rid, p.requested_by, p.requested_at, r.rid, r.added_at \
                 FROM pending p LEFT JOIN repositories r ON r.rid = p.rid ORDER BY {order}"
            ))
            .map_err(|error| ledger_error("read", error))?;
        let mut rows = Vec::new();
        while statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Row
        {
            let rid: String = statement
                .read(0)
                .map_err(|error| ledger_error("read", error))?;
            let requested_by = statement
                .read(1)
                .map_err(|error| ledger_error("read", error))?;
            let requested_at: String = statement
                .read(2)
                .map_err(|error| ledger_error("read", error))?;
            let request = parse_pending(&rid, requested_by, &requested_at)?;
            let repository_rid: Option<String> = statement
                .read(3)
                .map_err(|error| ledger_error("read", error))?;
            let added_at: Option<String> = statement
                .read(4)
                .map_err(|error| ledger_error("read", error))?;
            let added_at = match (repository_rid, added_at) {
                (Some(rid), Some(added_at)) => Some(parse_repository(&rid, &added_at)?.1),
                (None, None) => None,
                _ => {
                    return Err(Error::CorruptState(
                        "ledger join is inconsistent".to_owned(),
                    ));
                }
            };
            let registration = Registration::from_rows(added_at, Some(request.clone()));
            rows.push(PendingWork {
                request,
                registration,
            });
        }
        Ok(rows)
    }

    /// The registered repositories, in RID order: those whose
    /// [`Registration`] is registered.
    pub(crate) fn registered(&self) -> Result<Vec<Rid>, Error> {
        let connection = self.connection(true)?;
        let mut statement = connection
            .prepare(
                "SELECT r.rid, r.added_at, p.rid, p.requested_by, p.requested_at \
                 FROM repositories r LEFT JOIN pending p ON p.rid = r.rid ORDER BY r.rid",
            )
            .map_err(|error| ledger_error("read", error))?;
        let mut rids = Vec::new();
        while statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Row
        {
            let rid: String = statement
                .read(0)
                .map_err(|error| ledger_error("read", error))?;
            let added_at: String = statement
                .read(1)
                .map_err(|error| ledger_error("read", error))?;
            let (rid, added_at) = parse_repository(&rid, &added_at)?;
            let pending_rid: Option<String> = statement
                .read(2)
                .map_err(|error| ledger_error("read", error))?;
            let requested_by: Option<String> = statement
                .read(3)
                .map_err(|error| ledger_error("read", error))?;
            let requested_at: Option<String> = statement
                .read(4)
                .map_err(|error| ledger_error("read", error))?;
            let pending = parse_pending_join(pending_rid, requested_by, requested_at)?;
            if Registration::from_rows(Some(added_at), pending).is_registered() {
                rids.push(rid);
            }
        }
        rids.sort();
        Ok(rids)
    }

    /// The state of one repository's registration, read without writing.
    pub(crate) fn registration(&self, rid: &Rid) -> Result<Registration, Error> {
        let connection = self.connection(true)?;
        let tx = LedgerTx {
            connection: &connection,
        };
        tx.registration(rid)
    }

    pub(crate) fn mark_remove(&self, rid: &Rid, now: Timestamp) -> Result<Removed, Error> {
        let requested_at = now.to_string();
        self.immediate("remove repository from", |tx| {
            if !removable(&tx.registration(rid)?)? {
                return Ok(Removed::NotRegistered);
            }
            let rid_text = rid.to_string();
            let mut delete = tx
                .connection
                .prepare("DELETE FROM repositories WHERE rid = ?")
                .map_err(|error| ledger_error("remove repository from", error))?;
            delete
                .bind((1, rid_text.as_str()))
                .and_then(|()| delete.next().map(|_| ()))
                .map_err(|error| ledger_error("remove repository from", error))?;
            let mut insert = tx.connection.prepare(
                "INSERT INTO pending (rid, requested_by, requested_at) VALUES (?, NULL, ?) \
                 ON CONFLICT(rid) DO UPDATE SET requested_by=NULL, requested_at=excluded.requested_at",
            ).map_err(|error| ledger_error("remove repository from", error))?;
            insert
                .bind((1, rid_text.as_str()))
                .and_then(|()| insert.bind((2, requested_at.as_str())))
                .and_then(|()| insert.next().map(|_| ()))
                .map_err(|error| ledger_error("remove repository from", error))?;
            Ok(Removed::Deregistering)
        })
    }

    pub(crate) fn import(
        &self,
        policies: &[SeedPolicy],
        now: Timestamp,
    ) -> Result<ImportSets, Error> {
        let now = now.to_string();
        self.immediate("import native policies into", |tx| {
            let mut imported = Vec::new();
            let mut skipped = Vec::new();
            let mut pending = Vec::new();
            for policy in policies {
                if tx.repository(&policy.rid)?.is_some() {
                    skipped.push(policy.rid);
                } else {
                    let mut insert = tx.connection.prepare(
                        "INSERT INTO repositories (rid, added_at) VALUES (?, ?)",
                    ).map_err(|error| ledger_error("import native policies into", error))?;
                    let rid = policy.rid.to_string();
                    insert.bind((1, rid.as_str()))
                        .and_then(|()| insert.bind((2, now.as_str())))
                        .and_then(|()| insert.next().map(|_| ()))
                        .map_err(|error| ledger_error("import native policies into", error))?;
                    imported.push(policy.rid);
                }
                if !matches!(
                    policy.policy,
                    SeedingPolicy::Allow { scope: Scope::All }
                ) {
                    let _ = tx.pending(&policy.rid)?;
                    let mut insert = tx.connection.prepare(
                        "INSERT INTO pending (rid, requested_by, requested_at) VALUES (?, NULL, ?) \
                         ON CONFLICT(rid) DO UPDATE SET requested_by=NULL, requested_at=excluded.requested_at",
                    ).map_err(|error| ledger_error("import native policies into", error))?;
                    let rid = policy.rid.to_string();
                    insert.bind((1, rid.as_str()))
                        .and_then(|()| insert.bind((2, now.as_str())))
                        .and_then(|()| insert.next().map(|_| ()))
                        .map_err(|error| ledger_error("import native policies into", error))?;
                    pending.push(policy.rid);
                }
            }
            Ok((imported, skipped, pending))
        })
    }

    pub(crate) fn mark_restore(&self, now: Timestamp) -> Result<(), Error> {
        let now = now.to_string();
        self.immediate("mark restore work in", |tx| {
            let mut select = tx
                .connection
                .prepare(
                    "SELECT r.rid, r.added_at FROM repositories r \
                 LEFT JOIN pending p ON p.rid = r.rid WHERE p.rid IS NULL ORDER BY r.rid",
                )
                .map_err(|error| ledger_error("mark restore work in", error))?;
            let mut rids = Vec::new();
            while select
                .next()
                .map_err(|error| ledger_error("mark restore work in", error))?
                == State::Row
            {
                let rid_text: String = select
                    .read(0)
                    .map_err(|error| ledger_error("mark restore work in", error))?;
                let added_at: String = select
                    .read(1)
                    .map_err(|error| ledger_error("mark restore work in", error))?;
                let (rid, _) = parse_repository(&rid_text, &added_at)?;
                rids.push(rid);
            }
            drop(select);
            for rid in rids {
                let mut insert = tx
                    .connection
                    .prepare(
                        "INSERT INTO pending (rid, requested_by, requested_at) VALUES (?, NULL, ?)",
                    )
                    .map_err(|error| ledger_error("mark restore work in", error))?;
                let rid = rid.to_string();
                insert
                    .bind((1, rid.as_str()))
                    .and_then(|()| insert.bind((2, now.as_str())))
                    .and_then(|()| insert.next().map(|_| ()))
                    .map_err(|error| ledger_error("mark restore work in", error))?;
            }
            Ok(())
        })
    }

    pub(crate) fn settle(&self, request: &Request) -> Result<bool, Error> {
        self.immediate("settle pending work in", |tx| {
            let mut statement = tx
                .connection
                .prepare(
                    "DELETE FROM pending WHERE rid = ? AND requested_by IS ? AND requested_at = ?",
                )
                .map_err(|error| ledger_error("settle pending work in", error))?;
            let rid = request.rid.to_string();
            let requester = request.requested_by.as_ref().map(ToString::to_string);
            let requested_at = request.requested_at.to_string();
            statement
                .bind((1, rid.as_str()))
                .and_then(|()| statement.bind((2, requester.as_deref())))
                .and_then(|()| statement.bind((3, requested_at.as_str())))
                .and_then(|()| statement.next().map(|_| ()))
                .map_err(|error| ledger_error("settle pending work in", error))?;
            Ok(tx.connection.change_count() == 1)
        })
    }

    pub(crate) fn begin_rejection(&self, request: &Request) -> Result<bool, Error> {
        self.immediate("reject repository in", |tx| {
            let current = tx.pending(&request.rid)?;
            if current.as_ref() != Some(request) {
                return Ok(false);
            }
            let _ = tx.repository(&request.rid)?;
            let mut statement = tx
                .connection
                .prepare("DELETE FROM repositories WHERE rid = ?")
                .map_err(|error| ledger_error("reject repository in", error))?;
            let rid = request.rid.to_string();
            statement
                .bind((1, rid.as_str()))
                .and_then(|()| statement.next().map(|_| ()))
                .map_err(|error| ledger_error("reject repository in", error))?;
            Ok(true)
        })
    }
}

impl LedgerTx<'_> {
    fn registration(&self, rid: &Rid) -> Result<Registration, Error> {
        let added_at = self.repository(rid)?.map(|(_, added_at)| added_at);
        Ok(Registration::from_rows(added_at, self.pending(rid)?))
    }

    fn repository(&self, rid: &Rid) -> Result<Option<(Rid, Timestamp)>, Error> {
        let mut statement = self
            .connection
            .prepare("SELECT rid, added_at FROM repositories WHERE rid = ?")
            .map_err(|error| ledger_error("read", error))?;
        let rid = rid.to_string();
        statement
            .bind((1, rid.as_str()))
            .map_err(|error| ledger_error("read", error))?;
        if statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Done
        {
            return Ok(None);
        }
        let rid: String = statement
            .read(0)
            .map_err(|error| ledger_error("read", error))?;
        let added_at: String = statement
            .read(1)
            .map_err(|error| ledger_error("read", error))?;
        parse_repository(&rid, &added_at).map(Some)
    }

    fn entitlement(&self, rid: &Rid, service: Service) -> Result<Option<Timestamp>, Error> {
        let mut statement = self
            .connection
            .prepare("SELECT service, granted_at FROM entitlements WHERE rid = ? AND service = ?")
            .map_err(|error| ledger_error("read", error))?;
        let rid = rid.to_string();
        statement
            .bind((1, rid.as_str()))
            .and_then(|()| statement.bind((2, service.as_str())))
            .map_err(|error| ledger_error("read", error))?;
        if statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Done
        {
            return Ok(None);
        }
        let service: String = statement
            .read(0)
            .map_err(|error| ledger_error("read", error))?;
        let granted_at: String = statement
            .read(1)
            .map_err(|error| ledger_error("read", error))?;
        parse_service(&service)?;
        granted_at.parse().map(Some)
    }

    fn service_node(&self, service: Service) -> Result<Option<NodeDid>, Error> {
        let mut statement = self
            .connection
            .prepare("SELECT service, node FROM services WHERE service = ?")
            .map_err(|error| ledger_error("read", error))?;
        statement
            .bind((1, service.as_str()))
            .map_err(|error| ledger_error("read", error))?;
        if statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Done
        {
            return Ok(None);
        }
        let service: String = statement
            .read(0)
            .map_err(|error| ledger_error("read", error))?;
        let node: String = statement
            .read(1)
            .map_err(|error| ledger_error("read", error))?;
        parse_service(&service)?;
        parse_node(&node).map(Some)
    }

    fn pending(&self, rid: &Rid) -> Result<Option<Request>, Error> {
        let mut statement = self
            .connection
            .prepare("SELECT rid, requested_by, requested_at FROM pending WHERE rid = ?")
            .map_err(|error| ledger_error("read", error))?;
        let rid = rid.to_string();
        statement
            .bind((1, rid.as_str()))
            .map_err(|error| ledger_error("read", error))?;
        if statement
            .next()
            .map_err(|error| ledger_error("read", error))?
            == State::Done
        {
            return Ok(None);
        }
        let rid: String = statement
            .read(0)
            .map_err(|error| ledger_error("read", error))?;
        let requested_by = statement
            .read(1)
            .map_err(|error| ledger_error("read", error))?;
        let requested_at: String = statement
            .read(2)
            .map_err(|error| ledger_error("read", error))?;
        parse_pending(&rid, requested_by, &requested_at).map(Some)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    use seed_radicle::{CancellationToken, Nid, Rid};
    use sqlite::State;

    use crate::fixture::{
        OTHER, entitlement_rows, ledger_rows, ledger_sql, service_rows, table_names, user_version,
        version1_ledger,
    };
    use crate::{
        Added, DeregistrationCause, Entitled, ErrorCode, NodeDid, Registration, Registry, Removed,
        Request, Revoked, Service, Timestamp,
    };

    use super::Ledger;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
    const NOW: &str = "2026-09-24T12:00:00Z";
    const LATER: &str = "2026-09-24T12:00:09Z";

    fn at(value: &str) -> Timestamp {
        value.parse().unwrap()
    }

    fn temp(name: &str) -> PathBuf {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "registry-ledger-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        directory
    }

    const RID_B: &str = "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb";
    const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const OTHER_DID: &str = "did:key:z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";

    fn rid(value: &str) -> Rid {
        value.parse().unwrap()
    }

    #[test]
    fn entitle_refuses_a_repository_the_registry_does_not_hold() {
        let directory = temp("entitle-absent");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        for sql in [
            String::new(),
            format!("INSERT INTO pending VALUES ('{RID}', NULL, '{NOW}')"),
        ] {
            ledger_sql(&path, &sql);
            let error = ledger.entitle(&rid(RID), Service::Ci, at(NOW)).unwrap_err();
            assert_eq!(error.code(), ErrorCode::Unregistered);
            assert!(!error.retryable());
            assert!(entitlement_rows(&path).is_empty());
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn entitle_accepts_pending_and_registered_repositories_and_reports_repeats() {
        for pending in [None, Some(Some(OTHER)), Some(None)] {
            let directory = temp("entitle-held");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(
                &path,
                &format!("INSERT INTO repositories VALUES ('{RID}', '{NOW}')"),
            );
            if let Some(requester) = pending {
                let requester = requester.map_or("NULL".to_owned(), |nid| format!("'{nid}'"));
                ledger_sql(
                    &path,
                    &format!("INSERT INTO pending VALUES ('{RID}', {requester}, '{NOW}')"),
                );
            }
            let before = ledger_rows(&path);
            assert_eq!(
                ledger.entitle(&rid(RID), Service::Ci, at(NOW)).unwrap(),
                Entitled::Granted
            );
            let expected = vec![(RID.to_owned(), "ci".to_owned(), NOW.to_owned())];
            assert_eq!(entitlement_rows(&path), expected);
            assert_eq!(
                ledger.entitle(&rid(RID), Service::Ci, at(LATER)).unwrap(),
                Entitled::AlreadyEntitled
            );
            assert_eq!(entitlement_rows(&path), expected);
            assert_eq!(ledger_rows(&path), before);
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn revoke_reports_whether_it_removed_an_entitlement() {
        let directory = temp("revoke");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        assert_eq!(
            ledger.revoke(&rid(RID), Service::Ci).unwrap(),
            Revoked::NotEntitled
        );
        ledger_sql(
            &path,
            &format!("INSERT INTO repositories VALUES ('{RID}', '{NOW}')"),
        );
        assert_eq!(
            ledger.revoke(&rid(RID), Service::Ci).unwrap(),
            Revoked::NotEntitled
        );
        ledger.entitle(&rid(RID), Service::Ci, at(NOW)).unwrap();
        assert_eq!(
            ledger.revoke(&rid(RID), Service::Ci).unwrap(),
            Revoked::Revoked
        );
        assert!(entitlement_rows(&path).is_empty());
        assert_eq!(
            ledger.revoke(&rid(RID), Service::Ci).unwrap(),
            Revoked::NotEntitled
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_repositorys_entitlements_end_with_its_removal_and_its_rejection() {
        for reject in [false, true] {
            let directory = temp("entitlement-cascade");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            let signer = Nid::from_str(OTHER).unwrap();
            if reject {
                assert_eq!(
                    ledger.add(&rid(RID), &signer, at(NOW)).unwrap(),
                    Added::Requested
                );
            } else {
                ledger_sql(
                    &path,
                    &format!("INSERT INTO repositories VALUES ('{RID}', '{NOW}')"),
                );
            }
            ledger.entitle(&rid(RID), Service::Ci, at(NOW)).unwrap();
            assert_eq!(entitlement_rows(&path).len(), 1);
            if reject {
                let request = ledger.pending().unwrap().remove(0).request;
                assert!(ledger.begin_rejection(&request).unwrap());
            } else {
                assert_eq!(
                    ledger.mark_remove(&rid(RID), at(LATER)).unwrap(),
                    Removed::Deregistering
                );
            }
            assert!(entitlement_rows(&path).is_empty());
            assert_eq!(
                ledger.add(&rid(RID), &signer, at(LATER)).unwrap(),
                Added::Requested
            );
            assert!(entitlement_rows(&path).is_empty());
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn set_service_node_reports_whether_the_stored_node_changed() {
        let directory = temp("service-set");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let node: NodeDid = DID.parse().unwrap();
        assert!(ledger.set_service_node(Service::Ci, &node).unwrap());
        assert_eq!(service_rows(&path), [("ci".to_owned(), DID.to_owned())]);
        assert!(!ledger.set_service_node(Service::Ci, &node).unwrap());
        assert_eq!(service_rows(&path), [("ci".to_owned(), DID.to_owned())]);
        assert!(
            ledger
                .set_service_node(Service::Ci, &OTHER_DID.parse().unwrap())
                .unwrap()
        );
        assert_eq!(
            service_rows(&path),
            [("ci".to_owned(), OTHER_DID.to_owned())]
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn service_lists_entitled_complete_registrations_in_rid_order_and_reads_an_absent_node_as_null()
    {
        let directory = temp("service-read");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let restoring = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        let unverified = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
        let unentitled = "rad:z42hL2jL4XNk6K8oHQaSWfMgCL7ji";
        for value in [RID, RID_B, restoring, unverified, unentitled] {
            ledger_sql(
                &path,
                &format!("INSERT INTO repositories VALUES ('{value}', '{NOW}')"),
            );
        }
        ledger_sql(
            &path,
            &format!(
                "INSERT INTO pending VALUES ('{restoring}', NULL, '{NOW}');
             INSERT INTO pending VALUES ('{unverified}', '{OTHER}', '{NOW}')"
            ),
        );
        for value in [RID, RID_B, restoring, unverified] {
            ledger.entitle(&rid(value), Service::Ci, at(NOW)).unwrap();
        }
        let before = ledger_rows(&path);
        let entitlements = entitlement_rows(&path);
        let status = ledger.service(Service::Ci).unwrap();
        assert_eq!(status.node, None);
        let mut expected = vec![rid(RID), rid(RID_B), rid(restoring)];
        expected.sort();
        assert_eq!(status.repositories, expected);
        let text: Vec<String> = status
            .repositories
            .iter()
            .map(ToString::to_string)
            .collect();
        let mut text_sorted = text.clone();
        text_sorted.sort();
        assert_ne!(text, text_sorted);
        let node: NodeDid = DID.parse().unwrap();
        ledger.set_service_node(Service::Ci, &node).unwrap();
        let status = ledger.service(Service::Ci).unwrap();
        assert_eq!(status.node, Some(node));
        assert_eq!(status.repositories, expected);
        assert_eq!(ledger_rows(&path), before);
        assert_eq!(entitlement_rows(&path), entitlements);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn malformed_service_rows_are_corrupt() {
        for sql in [
            format!("INSERT INTO services VALUES ('ci', '{OTHER}')"),
            format!(
                "INSERT INTO repositories VALUES ('{RID}', '{NOW}'); INSERT INTO entitlements VALUES ('{RID}', 'deploy', '{NOW}')"
            ),
            format!(
                "INSERT INTO repositories VALUES ('{RID}', '{NOW}'); INSERT INTO entitlements VALUES ('{RID}', 'ci', 'yesterday')"
            ),
        ] {
            let directory = temp("service-corrupt");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(&path, &sql);
            let before = (
                ledger_rows(&path),
                entitlement_rows(&path),
                service_rows(&path),
            );
            assert_eq!(
                ledger.service(Service::Ci).unwrap_err().code(),
                ErrorCode::CorruptState
            );
            assert_eq!(
                (
                    ledger_rows(&path),
                    entitlement_rows(&path),
                    service_rows(&path)
                ),
                before
            );
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn open_creates_and_accepts_only_the_exact_v2_schema() {
        let directory = temp("schema");
        let path = directory.join("ledger.sqlite3");
        Ledger::open(&path).unwrap();
        assert_eq!(user_version(&path), 2);
        assert_eq!(
            table_names(&path),
            ["entitlements", "pending", "repositories", "services"]
        );
        Ledger::open(&path).unwrap();

        let newer = directory.join("newer.sqlite3");
        ledger_sql(&newer, "PRAGMA user_version = 3");
        assert_eq!(
            Ledger::open(&newer).unwrap_err().code(),
            ErrorCode::UnsupportedSchema
        );

        let changed = directory.join("changed.sqlite3");
        version1_ledger(&changed);
        ledger_sql(&changed, "CREATE TABLE extra (value TEXT)");
        assert_eq!(
            Ledger::open(&changed).unwrap_err().code(),
            ErrorCode::CorruptState
        );

        let missing_reference = directory.join("missing-reference.sqlite3");
        Ledger::open(&missing_reference).unwrap();
        ledger_sql(
            &missing_reference,
            "DROP TABLE entitlements;
             CREATE TABLE entitlements (rid TEXT NOT NULL, service TEXT NOT NULL,
                 granted_at TEXT NOT NULL, PRIMARY KEY (rid, service))",
        );
        assert_eq!(
            Ledger::open(&missing_reference).unwrap_err().code(),
            ErrorCode::CorruptState
        );

        let wrong_version = directory.join("wrong-version.sqlite3");
        Ledger::open(&wrong_version).unwrap();
        ledger_sql(&wrong_version, "PRAGMA user_version = 1");
        assert_eq!(
            Ledger::open(&wrong_version).unwrap_err().code(),
            ErrorCode::CorruptState
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_version_1_ledger_awaits_migration_from_every_constructor() {
        let directory = temp("migration-pending");
        let path = directory.join("ledger.sqlite3");
        version1_ledger(&path);
        ledger_sql(
            &path,
            &format!("INSERT INTO repositories VALUES ('{RID}', '{NOW}')"),
        );
        let before = ledger_rows(&path);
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
        assert_eq!(ledger_rows(&path), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migrate_moves_version_1_to_2_once_and_keeps_its_rows() {
        let directory = temp("migrate");
        let path = directory.join("ledger.sqlite3");
        version1_ledger(&path);
        ledger_sql(
            &path,
            &format!(
                "INSERT INTO repositories VALUES ('{RID}', '{NOW}');
                 INSERT INTO pending VALUES ('{RID}', '{OTHER}', '{NOW}')"
            ),
        );
        let before = ledger_rows(&path);
        let registry = Registry::open_for_migrate(&path).unwrap();
        assert!(registry.migrate(&CancellationToken::new()).unwrap());
        assert_eq!(user_version(&path), 2);
        assert_eq!(
            table_names(&path),
            ["entitlements", "pending", "repositories", "services"]
        );
        assert_eq!(ledger_rows(&path).0, [(RID.to_owned(), NOW.to_owned())]);
        assert_eq!(ledger_rows(&path), before);
        assert!(!registry.migrate(&CancellationToken::new()).unwrap());
        drop(registry);
        Registry::open(&path).unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migrate_refuses_every_other_ledger_and_never_creates_one() {
        let directory = temp("migrate-refuses");
        let missing = directory.join("missing.sqlite3");
        assert_eq!(
            Registry::open_for_migrate(&missing).unwrap_err().code(),
            ErrorCode::LedgerFailed
        );
        assert!(!missing.exists());
        assert!(!crate::operations::lock_path(&missing).exists());

        let missing_parent = directory.join("missing-parent");
        let missing = missing_parent.join("ledger.sqlite3");
        assert_eq!(
            Registry::open_for_migrate(&missing).unwrap_err().code(),
            ErrorCode::LedgerFailed
        );
        assert!(!missing.exists());
        assert!(!crate::operations::lock_path(&missing).exists());
        assert!(!missing_parent.exists());

        let changed = directory.join("changed.sqlite3");
        version1_ledger(&changed);
        ledger_sql(&changed, "CREATE TABLE extra (value TEXT)");
        assert_eq!(
            Registry::open_for_migrate(&changed).unwrap_err().code(),
            ErrorCode::CorruptState
        );
        assert_eq!(user_version(&changed), 1);
        assert_eq!(table_names(&changed), ["extra", "pending", "repositories"]);

        let current = directory.join("current.sqlite3");
        Ledger::open(&current).unwrap();
        let registry = Registry::open_for_migrate(&current).unwrap();
        assert!(!registry.migrate(&CancellationToken::new()).unwrap());
        assert_eq!(user_version(&current), 2);

        let newer = directory.join("newer.sqlite3");
        ledger_sql(&newer, "PRAGMA user_version = 3");
        assert_eq!(
            Registry::open_for_migrate(&newer).unwrap_err().code(),
            ErrorCode::UnsupportedSchema
        );
        assert_eq!(user_version(&newer), 3);
        assert!(table_names(&newer).is_empty());

        let wrong_version = directory.join("wrong-version.sqlite3");
        Ledger::open(&wrong_version).unwrap();
        ledger_sql(&wrong_version, "PRAGMA user_version = 1");
        assert_eq!(
            Registry::open_for_migrate(&wrong_version)
                .unwrap_err()
                .code(),
            ErrorCode::CorruptState
        );
        assert_eq!(user_version(&wrong_version), 1);
        assert_eq!(
            table_names(&wrong_version),
            ["entitlements", "pending", "repositories", "services"]
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn migrate_needs_the_reconcile_lock_only_to_move_version_1() {
        let directory = temp("migrate-lock");
        let path = directory.join("ledger.sqlite3");
        version1_ledger(&path);
        let lock = fs::File::create(crate::operations::lock_path(&path)).unwrap();
        lock.try_lock().unwrap();
        let held = Registry::open_for_migrate(&path).unwrap_err();
        assert_eq!(held.code(), ErrorCode::LockFailed);
        assert!(held.retryable());
        assert_eq!(user_version(&path), 1);

        let current = directory.join("current.sqlite3");
        Ledger::open(&current).unwrap();
        let worker = fs::File::create(crate::operations::lock_path(&current)).unwrap();
        worker.try_lock().unwrap();
        let registry = Registry::open_for_migrate(&current).unwrap();
        assert!(!registry.migrate(&CancellationToken::new()).unwrap());
        assert_eq!(user_version(&current), 2);
        drop((lock, worker));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_cancelled_migrate_changes_nothing() {
        let directory = temp("migrate-cancel");
        let path = directory.join("ledger.sqlite3");
        version1_ledger(&path);
        let registry = Registry::open_for_migrate(&path).unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert_eq!(
            registry.migrate(&cancellation).unwrap_err().code(),
            ErrorCode::Interrupted
        );
        assert_eq!(user_version(&path), 1);
        assert_eq!(table_names(&path), ["pending", "repositories"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn removal_and_rejection_cascade_to_entitlements_on_every_connection() {
        let directory = temp("cascade");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let insert = format!(
            "INSERT INTO repositories VALUES ('{RID}', '{NOW}');
             INSERT INTO entitlements VALUES ('{RID}', 'ci', '{NOW}')"
        );
        let entitlements = || {
            let connection = sqlite::open(&path).unwrap();
            let mut statement = connection
                .prepare("SELECT count(*) FROM entitlements")
                .unwrap();
            assert_eq!(statement.next().unwrap(), State::Row);
            statement.read::<i64, _>(0).unwrap()
        };
        ledger_sql(&path, &insert);
        assert_eq!(entitlements(), 1);
        assert_eq!(
            ledger.mark_remove(&rid, at(LATER)).unwrap(),
            Removed::Deregistering
        );
        assert_eq!(entitlements(), 0);

        ledger_sql(
            &path,
            &format!(
                "DELETE FROM pending; {insert};
                 INSERT INTO pending VALUES ('{RID}', '{OTHER}', '{NOW}')"
            ),
        );
        assert_eq!(entitlements(), 1);
        let request = Request {
            rid,
            requested_by: Some(Nid::from_str(OTHER).unwrap()),
            requested_at: at(NOW),
        };
        assert!(ledger.begin_rejection(&request).unwrap());
        assert_eq!(entitlements(), 0);

        // Raw connections do not enable foreign keys; only the ledger does.
        ledger_sql(&path, &format!("{insert}; DELETE FROM repositories"));
        assert_eq!(entitlements(), 1);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn open_uses_rollback_journaling() {
        let directory = temp("journal");
        let path = directory.join("ledger.sqlite3");
        Ledger::open(&path).unwrap();
        let connection = sqlite::open(&path).unwrap();
        let mut mode = connection.prepare("PRAGMA journal_mode").unwrap();
        assert_eq!(mode.next().unwrap(), State::Row);
        assert_eq!(mode.read::<String, _>(0).unwrap(), "delete");
        drop(mode);
        drop(connection);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn repeated_add_never_touches_its_pending_row_and_reports_the_registration() {
        let directory = temp("repeat");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(NID).unwrap();
        assert_eq!(ledger.add(&rid, &nid, at(NOW)).unwrap(), Added::Requested);
        ledger_sql(
            &path,
            "UPDATE pending SET requested_at = '2020-01-02T03:04:05Z'",
        );
        let before = ledger_rows(&path);

        assert_eq!(
            ledger.add(&rid, &nid, at(LATER)).unwrap(),
            Added::AlreadyPending
        );
        assert_eq!(ledger_rows(&path), before);

        ledger_sql(&path, "UPDATE pending SET requested_by = NULL");
        let before = ledger_rows(&path);
        let other = Nid::from_str(OTHER).unwrap();
        assert_eq!(
            ledger.add(&rid, &other, at(LATER)).unwrap(),
            Added::AlreadyRegistered
        );
        assert_eq!(ledger_rows(&path), before);

        ledger_sql(&path, "DELETE FROM pending");
        let before = ledger_rows(&path);
        assert_eq!(
            ledger.add(&rid, &other, at(LATER)).unwrap(),
            Added::AlreadyRegistered
        );
        assert_eq!(ledger_rows(&path), before);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn add_is_refused_while_another_signers_add_is_unverified() {
        let directory = temp("other-signer");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        assert_eq!(
            ledger
                .add(&rid, &Nid::from_str(OTHER).unwrap(), at(NOW))
                .unwrap(),
            Added::Requested
        );
        let before = ledger_rows(&path);

        let refused = ledger
            .add(&rid, &Nid::from_str(NID).unwrap(), at(LATER))
            .unwrap_err();

        assert_eq!(refused.code(), ErrorCode::UnverifiedAdd);
        assert!(refused.retryable());
        assert_eq!(ledger_rows(&path), before);
        fs::remove_dir_all(directory).unwrap();
    }

    /// SQL that puts `RID` in each registration state, as seen by the
    /// signer `NID`, with a name for the state.
    fn states() -> [(&'static str, String); 7] {
        let repository = format!("INSERT INTO repositories VALUES ('{RID}', '{NOW}')");
        let pending =
            |requester: &str| format!("INSERT INTO pending VALUES ('{RID}', {requester}, '{NOW}')");
        let signer = format!("'{NID}'");
        let other = format!("'{OTHER}'");
        [
            ("unregistered", "SELECT 1".to_owned()),
            (
                "pending, this signer",
                format!("{repository}; {}", pending(&signer)),
            ),
            (
                "pending, another signer",
                format!("{repository}; {}", pending(&other)),
            ),
            ("registered", repository.clone()),
            (
                "registered, restore due",
                format!("{repository}; {}", pending("NULL")),
            ),
            ("deregistering after a removal", pending("NULL")),
            ("deregistering after a rejection", pending(&other)),
        ]
    }

    #[test]
    fn add_answers_every_registration_state() {
        let expected = [
            Ok(Added::Requested),
            Ok(Added::AlreadyPending),
            Err(ErrorCode::UnverifiedAdd),
            Ok(Added::AlreadyRegistered),
            Ok(Added::AlreadyRegistered),
            Ok(Added::Requested),
            Ok(Added::Requested),
        ];
        for ((name, sql), expected) in states().into_iter().zip(expected) {
            let directory = temp("add-states");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(&path, &sql);
            let before = ledger_rows(&path);

            let answer = ledger
                .add(
                    &Rid::from_str(RID).unwrap(),
                    &Nid::from_str(NID).unwrap(),
                    at(LATER),
                )
                .map_err(|error| error.code());

            assert_eq!(answer, expected, "{name}");
            if answer == Ok(Added::Requested) {
                assert_eq!(
                    ledger_rows(&path),
                    (
                        vec![(RID.to_owned(), LATER.to_owned())],
                        vec![(RID.to_owned(), Some(NID.to_owned()), LATER.to_owned())]
                    ),
                    "{name}"
                );
            } else {
                assert_eq!(ledger_rows(&path), before, "{name}");
            }
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn mark_remove_answers_every_registration_state() {
        let expected = [
            Ok(Removed::NotRegistered),
            Err(ErrorCode::UnverifiedAdd),
            Err(ErrorCode::UnverifiedAdd),
            Ok(Removed::Deregistering),
            Err(ErrorCode::ReconciliationPending),
            Ok(Removed::NotRegistered),
            Ok(Removed::NotRegistered),
        ];
        for ((name, sql), expected) in states().into_iter().zip(expected) {
            let directory = temp("remove-states");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(&path, &sql);
            let before = ledger_rows(&path);

            let answer = ledger
                .mark_remove(&Rid::from_str(RID).unwrap(), at(LATER))
                .map_err(|error| error.code());

            assert_eq!(answer, expected, "{name}");
            if answer == Ok(Removed::Deregistering) {
                assert_eq!(
                    ledger_rows(&path),
                    (Vec::new(), vec![(RID.to_owned(), None, LATER.to_owned())]),
                    "{name}"
                );
            } else {
                assert_eq!(ledger_rows(&path), before, "{name}");
            }
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn selected_rows_with_non_canonical_identifiers_are_corrupt() {
        let bare = RID.trim_start_matches("rad:");
        for sql in [
            format!("INSERT INTO pending VALUES ('{bare}', NULL, '{NOW}')"),
            format!("INSERT INTO pending VALUES ('{RID}', 'did:key:{NID}', '{NOW}')"),
        ] {
            let directory = temp("canonical-pending");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(&path, &sql);
            let raw = ledger_rows(&path);

            assert_eq!(
                ledger.pending().unwrap_err().code(),
                ErrorCode::CorruptState,
                "{sql}"
            );
            assert_eq!(ledger_rows(&path), raw);
            fs::remove_dir_all(directory).unwrap();
        }

        let directory = temp("canonical-repository");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        ledger_sql(
            &path,
            &format!("INSERT INTO repositories VALUES ('{bare}', '{NOW}')"),
        );
        let raw = ledger_rows(&path);
        assert_eq!(
            ledger.mark_restore(at(NOW)).unwrap_err().code(),
            ErrorCode::CorruptState
        );
        assert_eq!(ledger_rows(&path), raw);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_stored_time_that_would_print_differently_is_corrupt() {
        let rid = Rid::from_str(RID).unwrap();
        for time in [
            "2026-09-24T12:00:00z",
            "2026-09-24T12:00:00+00:00",
            "2026-09-24T12:00:00.000Z",
            "2026-09-24 12:00:00Z",
        ] {
            let directory = temp("canonical-time");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(
                &path,
                &format!("INSERT INTO pending VALUES ('{RID}', NULL, '{time}')"),
            );
            let raw = ledger_rows(&path);

            assert_eq!(
                ledger.pending().unwrap_err().code(),
                ErrorCode::CorruptState,
                "{time}"
            );
            assert_eq!(
                ledger.registration(&rid).unwrap_err().code(),
                ErrorCode::CorruptState,
                "{time}"
            );
            assert_eq!(ledger_rows(&path), raw);
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn pending_rows_carry_the_state_of_their_repository() {
        let directory = temp("pending-states");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let removing = "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb";
        let restoring = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        let unverified = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
        let rejecting = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
        let added = "2026-09-20T08:00:00Z";
        ledger_sql(
            &path,
            &format!(
                "INSERT INTO repositories VALUES ('{restoring}', '{added}'), \
                 ('{unverified}', '{added}'); \
                 INSERT INTO pending VALUES ('{removing}', NULL, '{NOW}'), \
                 ('{restoring}', NULL, '{NOW}'), ('{unverified}', '{NID}', '{NOW}'), \
                 ('{rejecting}', '{NID}', '{NOW}')"
            ),
        );

        let rows = ledger.pending().unwrap();

        assert_eq!(
            rows.iter()
                .map(|row| row.request.rid.to_string())
                .collect::<Vec<_>>(),
            [removing, restoring, unverified, rejecting]
        );
        assert_eq!(
            rows.into_iter()
                .map(|row| row.registration)
                .collect::<Vec<_>>(),
            [
                Registration::Deregistering {
                    requested_at: at(NOW),
                    cause: DeregistrationCause::Removed,
                },
                Registration::Registered {
                    added_at: at(added),
                    restore_requested_at: Some(at(NOW)),
                },
                Registration::Pending {
                    requested_by: Nid::from_str(NID).unwrap(),
                    requested_at: at(NOW),
                    added_at: at(added),
                },
                Registration::Deregistering {
                    requested_at: at(NOW),
                    cause: DeregistrationCause::Rejected,
                },
            ]
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn registered_keeps_the_registered_repositories_of_a_ledger_in_every_state() {
        let directory = temp("registered");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let settled = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
        let restoring = "rad:z3gqcJUoA1n9HaHKufZs5FCSGazv5";
        let unverified = "rad:z4V1sjrXqjvFdnCUbxPFqd5p4DtH9";
        let removing = "rad:z2ugHAgrDmhTWVuS5FjpFfWYGHDcb";
        let rejecting = "rad:z3W5xAVWJ9Gc4LbN16mE3tjWX92t2";
        ledger_sql(
            &path,
            &format!(
                "INSERT INTO repositories VALUES ('{settled}', '{NOW}'), ('{restoring}', '{NOW}'), \
                 ('{unverified}', '{NOW}'); \
                 INSERT INTO pending VALUES ('{restoring}', NULL, '{NOW}'), \
                 ('{unverified}', '{NID}', '{NOW}'), ('{removing}', NULL, '{NOW}'), \
                 ('{rejecting}', '{NID}', '{NOW}')"
            ),
        );
        let before = ledger_rows(&path);
        let mut expected = vec![
            Rid::from_str(settled).unwrap(),
            Rid::from_str(restoring).unwrap(),
        ];
        expected.sort();

        assert_eq!(ledger.registered().unwrap(), expected);
        assert_eq!(ledger_rows(&path), before);
        for (rid, registered) in [
            (settled, true),
            (restoring, true),
            (unverified, false),
            (removing, false),
            (rejecting, false),
            ("rad:z42hL2jL4XNk6K8oHQaSWfMgCL7ji", false),
        ] {
            assert_eq!(
                ledger
                    .registration(&Rid::from_str(rid).unwrap())
                    .unwrap()
                    .is_registered(),
                registered,
                "{rid}"
            );
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn registered_refuses_a_corrupt_pending_row_of_a_recorded_repository() {
        for requester in ["'did:key:not-a-nid'", "NULL"] {
            let directory = temp("registered-corrupt-pending");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            let requested_at = if requester == "NULL" { "soon" } else { NOW };
            ledger_sql(
                &path,
                &format!(
                    "INSERT INTO repositories VALUES ('{RID}', '{NOW}'); \
                     INSERT INTO pending VALUES ('{RID}', {requester}, '{requested_at}')"
                ),
            );

            assert_eq!(
                ledger.registered().unwrap_err().code(),
                ErrorCode::CorruptState,
                "{requester}"
            );
            fs::remove_dir_all(directory).unwrap();
        }
    }

    #[test]
    fn registered_refuses_a_non_canonical_repository_row() {
        let directory = temp("registered-corrupt");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let bare = RID.trim_start_matches("rad:");
        ledger_sql(
            &path,
            &format!("INSERT INTO repositories VALUES ('{bare}', '{NOW}')"),
        );

        assert_eq!(
            ledger.registered().unwrap_err().code(),
            ErrorCode::CorruptState
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn open_never_creates_a_missing_parent() {
        let directory = temp("parent");
        let path = directory.join("missing").join("ledger.sqlite3");
        assert_eq!(
            Ledger::open(&path).unwrap_err().code(),
            ErrorCode::LedgerFailed
        );
        assert!(!path.parent().unwrap().exists());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn add_is_idempotent_and_same_second_readd_has_a_new_request() {
        let directory = temp("request");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(NID).unwrap();

        assert_eq!(ledger.add(&rid, &nid, at(NOW)).unwrap(), Added::Requested);
        assert_eq!(
            ledger.add(&rid, &nid, at(NOW)).unwrap(),
            Added::AlreadyPending
        );
        let first = ledger.pending().unwrap().remove(0).request;
        assert!(ledger.begin_rejection(&first).unwrap());
        assert_eq!(ledger.add(&rid, &nid, at(NOW)).unwrap(), Added::Requested);
        let second = ledger.pending().unwrap().remove(0).request;

        assert_eq!(second.requested_at, at("2026-09-24T12:00:01Z"));
        assert!(!ledger.settle(&first).unwrap());
        assert!(ledger.settle(&second).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }
}
