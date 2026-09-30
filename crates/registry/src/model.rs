use std::fmt;
use std::str::FromStr;

use serde::Deserialize;
use weforge_seed_radicle::{BranchName, Nid, Oid, Rid};

use crate::Error;

const EXPIRED_AFTER_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Generation {
    pub(crate) rid: Rid,
    pub(crate) requested_by: Option<Nid>,
    pub(crate) requested_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pending {
    pub(crate) generation: Generation,
    requested_at_unix: i64,
}

impl Pending {
    #[cfg(test)]
    pub(crate) fn for_test(rid: Rid, requested_by: Option<Nid>, requested_at_unix: i64) -> Self {
        Self {
            generation: Generation {
                rid,
                requested_by,
                requested_at: String::new(),
            },
            requested_at_unix,
        }
    }

    pub(crate) fn new(generation: Generation, requested_at_unix: i64) -> Self {
        Self {
            generation,
            requested_at_unix,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    VerifyAdd,
    Expire,
    Restore,
    Remove,
}

#[must_use]
pub(crate) fn plan(pending: &Pending, recorded: bool, now_unix: i64) -> Step {
    if !recorded {
        Step::Remove
    } else if pending.generation.requested_by.is_none() {
        Step::Restore
    } else if now_unix.saturating_sub(pending.requested_at_unix) >= EXPIRED_AFTER_SECONDS {
        Step::Expire
    } else {
        Step::VerifyAdd
    }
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
