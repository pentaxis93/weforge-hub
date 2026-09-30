use std::fmt;
use std::str::FromStr;

use seed_radicle::{BranchName, Nid, Oid, Rid};
use serde::Deserialize;

use crate::Error;

const EXPIRED_AFTER_SECONDS: i64 = 7 * 24 * 60 * 60;

/// The ledger's timestamp format, `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn timestamp_format() -> Result<time::format_description::OwnedFormatItem, Error> {
    time::format_description::parse_owned::<2>("[year]-[month]-[day]T[hour]:[minute]:[second]Z")
        .map_err(|error| Error::OperationFailed(error.to_string()))
}

/// The Unix time of a ledger timestamp, `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn parse_timestamp(value: &str) -> Result<i64, Error> {
    let format = timestamp_format()?;
    time::PrimitiveDateTime::parse(value, &format)
        .map(|value| value.assume_utc().unix_timestamp())
        .map_err(|_| Error::CorruptState("ledger contains an invalid UTC timestamp".to_owned()))
}

/// One piece of pending work: the `pending` row a settlement must match
/// exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Generation {
    pub(crate) rid: Rid,
    pub(crate) requested_by: Option<Nid>,
    pub(crate) requested_at: String,
}

/// Why a repository is being deregistered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeregistrationCause {
    /// A delegate removed the repository.
    Removed,
    /// The repository's add was rejected: it went unverified for seven days,
    /// its requester was not a delegate, or the repository was not public.
    Rejected,
}

/// The state of a repository's registration. Every timestamp is UTC, as
/// `YYYY-MM-DDTHH:MM:SSZ`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Registration {
    /// The registry holds nothing for the repository.
    Unregistered,
    /// A delegate asked for the repository to be registered and the seed has
    /// not yet verified the request. `requested_by` is that delegate and
    /// `requested_at` is when they asked. `added_at` is when the repository
    /// was recorded: the same time, or a second earlier when the delegate
    /// adds again within the second of their previous request.
    Pending {
        requested_by: Nid,
        requested_at: String,
        added_at: String,
    },
    /// The repository is registered. `restore_requested_at` is set while the
    /// seed still has to restore its policy and storage, which does not make
    /// the repository any less registered.
    Registered {
        added_at: String,
        restore_requested_at: Option<String>,
    },
    /// The registration has ended and the seed has not yet finished removing
    /// the repository. `requested_at` is when the work that ended it was
    /// requested: the removal, or the add that was rejected.
    Deregistering {
        requested_at: String,
        cause: DeregistrationCause,
    },
}

impl Registration {
    /// The state a repository's two ledger rows put it in: `added_at` from
    /// its `repositories` row and `pending` from its `pending` row. This is
    /// the only place that reads whether each row exists and whether the
    /// pending row names a requester.
    pub(crate) fn from_rows(added_at: Option<String>, pending: Option<Generation>) -> Self {
        let pending = pending.map(|pending| (pending.requested_by, pending.requested_at));
        match (added_at, pending) {
            (None, None) => Self::Unregistered,
            (Some(added_at), Some((Some(requested_by), requested_at))) => Self::Pending {
                requested_by,
                requested_at,
                added_at,
            },
            (Some(added_at), None) => Self::Registered {
                added_at,
                restore_requested_at: None,
            },
            (Some(added_at), Some((None, requested_at))) => Self::Registered {
                added_at,
                restore_requested_at: Some(requested_at),
            },
            (None, Some((None, requested_at))) => Self::Deregistering {
                requested_at,
                cause: DeregistrationCause::Removed,
            },
            (None, Some((Some(_), requested_at))) => Self::Deregistering {
                requested_at,
                cause: DeregistrationCause::Rejected,
            },
        }
    }

    /// Whether the repository is registered. A registration that is pending
    /// verification is not yet registered, and restore work does not make a
    /// registered repository any less so.
    #[must_use]
    pub fn is_registered(&self) -> bool {
        matches!(self, Self::Registered { .. })
    }

    /// The work the seed owes this repository at `now_unix`, or `None` when
    /// none is due.
    pub(crate) fn step(&self, now_unix: i64) -> Result<Option<Step>, Error> {
        Ok(match self {
            Self::Unregistered
            | Self::Registered {
                restore_requested_at: None,
                ..
            } => None,
            Self::Registered {
                restore_requested_at: Some(_),
                ..
            } => Some(Step::Restore),
            Self::Deregistering { .. } => Some(Step::Remove),
            Self::Pending { requested_at, .. } => {
                let age = now_unix.saturating_sub(parse_timestamp(requested_at)?);
                Some(if age >= EXPIRED_AFTER_SECONDS {
                    Step::Expire
                } else {
                    Step::VerifyAdd
                })
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    VerifyAdd,
    Expire,
    Restore,
    Remove,
}

/// Parse a repository ID given in its canonical `rad:z…` form.
///
/// Radicle's own parser also accepts the bare multibase form; the registry
/// takes only the canonical encoding so that stored and echoed RIDs agree.
///
/// # Errors
///
/// Returns `invalid-rid` for any other string.
pub fn parse_rid(value: &str) -> Result<Rid, Error> {
    Rid::from_str(value)
        .ok()
        .filter(|rid| rid.to_string() == value)
        .ok_or_else(|| Error::InvalidRid(format!("invalid repository identifier: '{value}'")))
}

/// Parse a node ID given in its canonical `z6Mk…` form.
///
/// # Errors
///
/// Returns `invalid-nid` for any other string.
pub fn parse_nid(value: &str) -> Result<Nid, Error> {
    Nid::from_str(value)
        .ok()
        .filter(|nid| nid.to_string() == value)
        .ok_or_else(|| Error::InvalidNid(format!("invalid node identifier: '{value}'")))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host(String);

impl Host {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Host {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for Host {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let valid = !value.is_empty()
            && value.len() <= 253
            && value.is_ascii()
            && value.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    && label
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && label
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphanumeric)
            });
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(Error::InvalidHost(
                "public host must be a hostname without scheme, port, or path".to_owned(),
            ))
        }
    }
}

/// The origin of the public Explorer that shows the seed's repositories,
/// such as `https://weforge.build`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplorerUrl(String);

impl ExplorerUrl {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExplorerUrl {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ExplorerUrl {
    type Err = Error;

    /// Accept exactly `https://` and a lowercase hostname: no port, userinfo,
    /// path (not even `/`), query or fragment.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .strip_prefix("https://")
            .and_then(|host| Host::from_str(host).ok())
            .filter(|host| host.as_str() == host.as_str().to_ascii_lowercase())
            .map(|_| Self(value.to_owned()))
            .ok_or_else(|| {
                Error::InvalidOption(
                    "explorer URL must be https:// and a lowercase hostname, without port, \
                     path, query or fragment"
                        .to_owned(),
                )
            })
    }
}

/// How status links a repository: `<explorer>/nodes/<host>/<rid>`, where the
/// Explorer defaults to `https://<host>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicUrl {
    host: Host,
    explorer: Option<ExplorerUrl>,
}

impl PublicUrl {
    #[must_use]
    pub fn new(host: Host, explorer: Option<ExplorerUrl>) -> Self {
        Self { host, explorer }
    }

    /// The repository's page on the Explorer, for the node at the public host.
    #[must_use]
    pub fn repository(&self, rid: &Rid) -> String {
        let host = &self.host;
        match &self.explorer {
            Some(explorer) => format!("{explorer}/nodes/{host}/{rid}"),
            None => format!("https://{host}/nodes/{host}/{rid}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub schema_version: u8,
    pub rid: Rid,
    pub creator_nid: Nid,
    pub branch: BranchName,
    pub initial_commit: Oid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetWire {
    schema_version: u64,
    rid: String,
    creator_nid: String,
    branch: String,
    initial_commit: String,
}

impl Target {
    /// The largest accepted document, in bytes. A reader needs at most one
    /// byte more to establish that a document is too large.
    pub const MAX_BYTES: usize = 16 * 1024;

    /// Parse a complete schema-1 target document.
    ///
    /// # Errors
    ///
    /// Returns the invalid-target error for an oversized, malformed, duplicate, unknown,
    /// wrongly typed, or semantically invalid member.
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > Self::MAX_BYTES {
            return Err(Error::InvalidTarget(
                "target document exceeds the 16 KiB limit".to_owned(),
            ));
        }
        let wire: TargetWire = serde_json::from_slice(bytes)
            .map_err(|error| Error::InvalidTarget(error.to_string()))?;
        if wire.schema_version != 1 {
            return Err(Error::InvalidTarget(
                "target schema_version must be integer 1".to_owned(),
            ));
        }
        let rid = parse_rid(&wire.rid)
            .map_err(|_| Error::InvalidTarget("target contains an invalid RID".to_owned()))?;
        let creator_nid = parse_nid(&wire.creator_nid).map_err(|_| {
            Error::InvalidTarget("target contains an invalid creator NID".to_owned())
        })?;
        let branch = wire
            .branch
            .strip_prefix("refs/heads/")
            .filter(|name| !name.is_empty())
            .and_then(|_| BranchName::try_from(wire.branch.as_str()).ok())
            .ok_or_else(|| {
                Error::InvalidTarget("target branch must be a valid refs/heads/ ref".to_owned())
            })?;
        let initial_commit = Some(wire.initial_commit.as_str())
            .filter(|commit| {
                commit.len() == 40
                    && commit
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            })
            .and_then(|commit| Oid::from_str(commit).ok())
            .ok_or_else(|| {
                Error::InvalidTarget(
                    "target initial_commit must be a lowercase 40-digit Git object ID".to_owned(),
                )
            })?;
        Ok(Self {
            schema_version: 1,
            rid,
            creator_nid,
            branch,
            initial_commit,
        })
    }
}
