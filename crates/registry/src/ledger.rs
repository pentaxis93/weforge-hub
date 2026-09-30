use std::path::{Path, PathBuf};

use seed_radicle::{Nid, Rid, Scope, SeedPolicy, SeedingPolicy};
use sqlite::{Connection, OpenFlags, State};
use time::OffsetDateTime;

use crate::model::{parse_timestamp, timestamp_format};
use crate::{Added, Error, Generation, Registration, Removed, parse_nid, parse_rid};

const SCHEMA_VERSION: i64 = 1;

#[derive(Clone, Debug)]
pub(crate) struct PendingRow {
    /// The pending work itself, which a settlement must match.
    pub(crate) generation: Generation,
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

fn advance_timestamp(value: &str) -> Result<String, Error> {
    let unix = parse_timestamp(value)?
        .checked_add(1)
        .ok_or_else(|| Error::CorruptState("ledger timestamp cannot be advanced".to_owned()))?;
    OffsetDateTime::from_unix_timestamp(unix)
        .map_err(|error| Error::CorruptState(error.to_string()))?
        .format(&timestamp_format()?)
        .map_err(|error| Error::OperationFailed(error.to_string()))
}

pub(crate) fn now_timestamp() -> Result<String, Error> {
    OffsetDateTime::now_utc()
        .format(&timestamp_format()?)
        .map_err(|error| Error::OperationFailed(error.to_string()))
}

fn execute(connection: &Connection, sql: &str, action: &str) -> Result<(), Error> {
    connection
        .execute(sql)
        .map_err(|error| ledger_error(action, error))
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

fn validate_schema(connection: &Connection) -> Result<(), Error> {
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
    if version != SCHEMA_VERSION {
        return Err(Error::UnsupportedSchema(format!(
            "unsupported registry schema version: {version}"
        )));
    }
    if schema_names(connection)? != ["pending", "repositories"] {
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
    Ok(())
}

fn parse_repository(rid: &str, added_at: String) -> Result<(Rid, String), Error> {
    let rid = parse_rid(rid)
        .map_err(|_| Error::CorruptState("ledger contains an invalid repository ID".to_owned()))?;
    parse_timestamp(&added_at)?;
    Ok((rid, added_at))
}

fn parse_pending(
    rid: &str,
    requested_by: Option<String>,
    requested_at: String,
) -> Result<Generation, Error> {
    let rid = parse_rid(rid)
        .map_err(|_| Error::CorruptState("ledger contains an invalid pending RID".to_owned()))?;
    let requested_by = requested_by
        .map(|value| {
            parse_nid(&value).map_err(|_| {
                Error::CorruptState("ledger contains an invalid requester NID".to_owned())
            })
        })
        .transpose()?;
    parse_timestamp(&requested_at)?;
    Ok(Generation {
        rid,
        requested_by,
        requested_at,
    })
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
        connection
            .set_busy_timeout(5_000)
            .map_err(|error| ledger_error("open", error))?;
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
                "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL);\
                 CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL);\
                 PRAGMA user_version = 1;\
                 COMMIT",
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

    fn connection(&self, read_only: bool) -> Result<Connection, Error> {
        let flags = if read_only {
            OpenFlags::new().with_read_only()
        } else {
            OpenFlags::new().with_read_write()
        };
        let mut connection = Connection::open_with_flags(&self.path, flags)
            .map_err(|error| ledger_error("open", error))?;
        connection
            .set_busy_timeout(5_000)
            .map_err(|error| ledger_error("open", error))?;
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

    pub(crate) fn add(&self, rid: &Rid, signer: &Nid, now: &str) -> Result<Added, Error> {
        parse_timestamp(now)
            .map_err(|_| Error::OperationFailed("invalid current time".to_owned()))?;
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
                advance_timestamp(now)?
            } else {
                now.to_owned()
            };
            let mut insert = tx
                .connection
                .prepare("INSERT INTO repositories (rid, added_at) VALUES (?, ?)")
                .map_err(|error| ledger_error("add repository to", error))?;
            insert
                .bind((1, rid.to_string().as_str()))
                .and_then(|()| insert.bind((2, now)))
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

    pub(crate) fn pending(&self) -> Result<Vec<PendingRow>, Error> {
        self.pending_ordered("p.rid")
    }

    /// Pending rows oldest first. `requested_at` has one-second precision,
    /// so rows recorded in the same second follow SQLite's `rowid`, the order
    /// in which they were recorded.
    pub(crate) fn pending_by_arrival(&self) -> Result<Vec<PendingRow>, Error> {
        self.pending_ordered("p.requested_at, p.rowid")
    }

    fn pending_ordered(&self, order: &'static str) -> Result<Vec<PendingRow>, Error> {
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
            let generation = parse_pending(
                &rid,
                statement
                    .read(1)
                    .map_err(|error| ledger_error("read", error))?,
                statement
                    .read(2)
                    .map_err(|error| ledger_error("read", error))?,
            )?;
            let repository_rid: Option<String> = statement
                .read(3)
                .map_err(|error| ledger_error("read", error))?;
            let added_at: Option<String> = statement
                .read(4)
                .map_err(|error| ledger_error("read", error))?;
            let added_at = match (repository_rid, added_at) {
                (Some(rid), Some(added_at)) => Some(parse_repository(&rid, added_at)?.1),
                (None, None) => None,
                _ => {
                    return Err(Error::CorruptState(
                        "ledger join is inconsistent".to_owned(),
                    ));
                }
            };
            let registration = Registration::from_rows(added_at, Some(generation.clone()));
            rows.push(PendingRow {
                generation,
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
            let (rid, added_at) = parse_repository(
                &rid,
                statement
                    .read(1)
                    .map_err(|error| ledger_error("read", error))?,
            )?;
            let pending_rid: Option<String> = statement
                .read(2)
                .map_err(|error| ledger_error("read", error))?;
            let requested_by: Option<String> = statement
                .read(3)
                .map_err(|error| ledger_error("read", error))?;
            let requested_at: Option<String> = statement
                .read(4)
                .map_err(|error| ledger_error("read", error))?;
            let pending = match (pending_rid, requested_at) {
                (Some(pending_rid), Some(requested_at)) => {
                    Some(parse_pending(&pending_rid, requested_by, requested_at)?)
                }
                (None, None) => None,
                _ => {
                    return Err(Error::CorruptState(
                        "ledger join is inconsistent".to_owned(),
                    ));
                }
            };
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

    pub(crate) fn mark_remove(&self, rid: &Rid, requested_at: &str) -> Result<Removed, Error> {
        parse_timestamp(requested_at)
            .map_err(|_| Error::OperationFailed("invalid current time".to_owned()))?;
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
                .and_then(|()| insert.bind((2, requested_at)))
                .and_then(|()| insert.next().map(|_| ()))
                .map_err(|error| ledger_error("remove repository from", error))?;
            Ok(Removed::Deregistering)
        })
    }

    pub(crate) fn import(&self, policies: &[SeedPolicy], now: &str) -> Result<ImportSets, Error> {
        parse_timestamp(now)
            .map_err(|_| Error::OperationFailed("invalid current time".to_owned()))?;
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
                        .and_then(|()| insert.bind((2, now)))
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
                        .and_then(|()| insert.bind((2, now)))
                        .and_then(|()| insert.next().map(|_| ()))
                        .map_err(|error| ledger_error("import native policies into", error))?;
                    pending.push(policy.rid);
                }
            }
            Ok((imported, skipped, pending))
        })
    }

    pub(crate) fn mark_restore(&self, now: &str) -> Result<(), Error> {
        parse_timestamp(now)
            .map_err(|_| Error::OperationFailed("invalid current time".to_owned()))?;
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
                let (rid, _) = parse_repository(
                    &rid_text,
                    select
                        .read(1)
                        .map_err(|error| ledger_error("mark restore work in", error))?,
                )?;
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
                    .and_then(|()| insert.bind((2, now)))
                    .and_then(|()| insert.next().map(|_| ()))
                    .map_err(|error| ledger_error("mark restore work in", error))?;
            }
            Ok(())
        })
    }

    pub(crate) fn settle(&self, generation: &Generation) -> Result<bool, Error> {
        self.immediate("settle pending work in", |tx| {
            let mut statement = tx
                .connection
                .prepare(
                    "DELETE FROM pending WHERE rid = ? AND requested_by IS ? AND requested_at = ?",
                )
                .map_err(|error| ledger_error("settle pending work in", error))?;
            let rid = generation.rid.to_string();
            let requester = generation.requested_by.as_ref().map(ToString::to_string);
            statement
                .bind((1, rid.as_str()))
                .and_then(|()| statement.bind((2, requester.as_deref())))
                .and_then(|()| statement.bind((3, generation.requested_at.as_str())))
                .and_then(|()| statement.next().map(|_| ()))
                .map_err(|error| ledger_error("settle pending work in", error))?;
            Ok(tx.connection.change_count() == 1)
        })
    }

    pub(crate) fn begin_rejection(&self, generation: &Generation) -> Result<bool, Error> {
        self.immediate("reject repository in", |tx| {
            let current = tx.pending(&generation.rid)?;
            if current.as_ref() != Some(generation) {
                return Ok(false);
            }
            let _ = tx.repository(&generation.rid)?;
            let mut statement = tx
                .connection
                .prepare("DELETE FROM repositories WHERE rid = ?")
                .map_err(|error| ledger_error("reject repository in", error))?;
            let rid = generation.rid.to_string();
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

    fn repository(&self, rid: &Rid) -> Result<Option<(Rid, String)>, Error> {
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
        parse_repository(
            &rid,
            statement
                .read(1)
                .map_err(|error| ledger_error("read", error))?,
        )
        .map(Some)
    }

    fn pending(&self, rid: &Rid) -> Result<Option<Generation>, Error> {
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
        parse_pending(
            &rid,
            statement
                .read(1)
                .map_err(|error| ledger_error("read", error))?,
            statement
                .read(2)
                .map_err(|error| ledger_error("read", error))?,
        )
        .map(Some)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::str::FromStr as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    use seed_radicle::{Nid, Rid};
    use sqlite::State;

    use crate::fixture::{OTHER, ledger_rows, ledger_sql};
    use crate::{Added, DeregistrationCause, ErrorCode, Registration, Removed};

    use super::Ledger;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t";
    const NOW: &str = "2026-09-24T12:00:00Z";

    fn temp(name: &str) -> PathBuf {
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "registry-ledger-{name}-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        directory
    }

    #[test]
    fn open_creates_and_accepts_only_the_exact_v1_schema() {
        let directory = temp("schema");
        let path = directory.join("ledger.sqlite3");
        Ledger::open(&path).unwrap();
        let connection = sqlite::open(&path).unwrap();
        let mut version = connection.prepare("PRAGMA user_version").unwrap();
        assert_eq!(version.next().unwrap(), State::Row);
        assert_eq!(version.read::<i64, _>(0).unwrap(), 1);
        drop(version);
        drop(connection);
        Ledger::open(&path).unwrap();

        let newer = directory.join("newer.sqlite3");
        let connection = sqlite::open(&newer).unwrap();
        connection.execute("PRAGMA user_version = 2").unwrap();
        drop(connection);
        assert_eq!(
            Ledger::open(&newer).unwrap_err().code(),
            ErrorCode::UnsupportedSchema
        );

        let changed = directory.join("changed.sqlite3");
        let connection = sqlite::open(&changed).unwrap();
        connection.execute(
            "CREATE TABLE repositories (rid TEXT PRIMARY KEY, added_at TEXT NOT NULL);
             CREATE TABLE pending (rid TEXT PRIMARY KEY, requested_by TEXT, requested_at TEXT NOT NULL);
             CREATE TABLE extra (value TEXT);
             PRAGMA user_version = 1",
        ).unwrap();
        drop(connection);
        assert_eq!(
            Ledger::open(&changed).unwrap_err().code(),
            ErrorCode::CorruptState
        );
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
        assert_eq!(ledger.add(&rid, &nid, NOW).unwrap(), Added::Requested);
        ledger_sql(
            &path,
            "UPDATE pending SET requested_at = '2020-01-02T03:04:05Z'",
        );
        let before = ledger_rows(&path);

        assert_eq!(
            ledger.add(&rid, &nid, "2026-09-24T12:00:09Z").unwrap(),
            Added::AlreadyPending
        );
        assert_eq!(ledger_rows(&path), before);

        ledger_sql(&path, "UPDATE pending SET requested_by = NULL");
        let before = ledger_rows(&path);
        let other = Nid::from_str(OTHER).unwrap();
        assert_eq!(
            ledger.add(&rid, &other, "2026-09-24T12:00:09Z").unwrap(),
            Added::AlreadyRegistered
        );
        assert_eq!(ledger_rows(&path), before);

        ledger_sql(&path, "DELETE FROM pending");
        let before = ledger_rows(&path);
        assert_eq!(
            ledger.add(&rid, &other, "2026-09-24T12:00:09Z").unwrap(),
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
                .add(&rid, &Nid::from_str(OTHER).unwrap(), NOW)
                .unwrap(),
            Added::Requested
        );
        let before = ledger_rows(&path);

        let refused = ledger
            .add(&rid, &Nid::from_str(NID).unwrap(), "2026-09-24T12:00:09Z")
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
        let later = "2026-09-24T12:00:09Z";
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
                    later,
                )
                .map_err(|error| error.code());

            assert_eq!(answer, expected, "{name}");
            if answer == Ok(Added::Requested) {
                assert_eq!(
                    ledger_rows(&path),
                    (
                        vec![(RID.to_owned(), later.to_owned())],
                        vec![(RID.to_owned(), Some(NID.to_owned()), later.to_owned())]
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
        let later = "2026-09-24T12:00:09Z";
        for ((name, sql), expected) in states().into_iter().zip(expected) {
            let directory = temp("remove-states");
            let path = directory.join("ledger.sqlite3");
            let ledger = Ledger::open(&path).unwrap();
            ledger_sql(&path, &sql);
            let before = ledger_rows(&path);

            let answer = ledger
                .mark_remove(&Rid::from_str(RID).unwrap(), later)
                .map_err(|error| error.code());

            assert_eq!(answer, expected, "{name}");
            if answer == Ok(Removed::Deregistering) {
                assert_eq!(
                    ledger_rows(&path),
                    (Vec::new(), vec![(RID.to_owned(), None, later.to_owned())]),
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
            ledger.mark_restore(NOW).unwrap_err().code(),
            ErrorCode::CorruptState
        );
        assert_eq!(ledger_rows(&path), raw);
        fs::remove_dir_all(directory).unwrap();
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
                .map(|row| row.generation.rid.to_string())
                .collect::<Vec<_>>(),
            [removing, restoring, unverified, rejecting]
        );
        assert_eq!(
            rows.into_iter()
                .map(|row| row.registration)
                .collect::<Vec<_>>(),
            [
                Registration::Deregistering {
                    requested_at: NOW.to_owned(),
                    cause: DeregistrationCause::Removed,
                },
                Registration::Registered {
                    added_at: added.to_owned(),
                    restore_requested_at: Some(NOW.to_owned()),
                },
                Registration::Pending {
                    requested_by: Nid::from_str(NID).unwrap(),
                    requested_at: NOW.to_owned(),
                    added_at: added.to_owned(),
                },
                Registration::Deregistering {
                    requested_at: NOW.to_owned(),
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
    fn add_is_idempotent_and_same_second_readd_has_a_new_generation() {
        let directory = temp("generation");
        let path = directory.join("ledger.sqlite3");
        let ledger = Ledger::open(&path).unwrap();
        let rid = Rid::from_str(RID).unwrap();
        let nid = Nid::from_str(NID).unwrap();

        assert_eq!(ledger.add(&rid, &nid, NOW).unwrap(), Added::Requested);
        assert_eq!(ledger.add(&rid, &nid, NOW).unwrap(), Added::AlreadyPending);
        let first = ledger.pending().unwrap().remove(0).generation;
        assert!(ledger.begin_rejection(&first).unwrap());
        assert_eq!(ledger.add(&rid, &nid, NOW).unwrap(), Added::Requested);
        let second = ledger.pending().unwrap().remove(0).generation;

        assert_eq!(second.requested_at, "2026-09-24T12:00:01Z");
        assert!(!ledger.settle(&first).unwrap());
        assert!(ledger.settle(&second).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }
}
