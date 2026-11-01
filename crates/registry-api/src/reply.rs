//! Reply bodies. Each serializes exactly the contract's members, in its
//! order, and reads tolerantly: an unknown member is ignored, every member of
//! the v1 baseline is required, and a nullable one must be present, as
//! `null` or a value.
//!
//! Serde's derive reads a missing `Option` member as `None`. A member with
//! its own deserializer is required instead, so every nullable baseline
//! member reads through [`nullable`], which refuses absence.
//!
//! The error reply is generic over its code: a server's holds [`ErrorCode`],
//! which it cannot extend, and a client reads it with
//! [`ReceivedCode`](crate::ReceivedCode), which keeps a code it does not
//! know.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

use crate::code::ErrorCode;
use crate::request::Challenge;
use crate::{NodeDid, NodeId, RepoId};

/// The reply to `POST /registry/v1/challenges`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeReply {
    pub challenge: Challenge,
    pub expires_in: u64,
}

/// The reply to a signed `PUT`: `registered` says whether the registration
/// is complete, `added` whether this request changed the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Added {
    #[serde(with = "canonical_rid")]
    pub rid: RepoId,
    #[serde(with = "canonical_nid")]
    pub signer: NodeId,
    pub registered: bool,
    pub added: bool,
}

/// The reply to a signed `DELETE`: `removed` says whether this request
/// changed the ledger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    #[serde(with = "canonical_rid")]
    pub rid: RepoId,
    #[serde(with = "canonical_nid")]
    pub signer: NodeId,
    pub registered: bool,
    pub removed: bool,
}

/// The reply to `GET /registry/v1/repositories/{rid}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub registered: bool,
    #[serde(deserialize_with = "nullable")]
    pub added_at: Option<String>,
    #[serde(deserialize_with = "nullable")]
    pub pending: Option<Pending>,
    #[serde(deserialize_with = "nullable")]
    pub seeding: Option<Seeding>,
    pub delegates: Vec<Delegate>,
    pub url: String,
}

/// The reply to `GET /registry/v1/services/{service}`: the serving node,
/// when set, and the entitled repositories whose registration is complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub service: String,
    #[serde(deserialize_with = "nullable")]
    pub node: Option<NodeDid>,
    #[serde(with = "canonical_rids")]
    pub repositories: Vec<RepoId>,
}

/// Work the seed has yet to do for the repository; `unverified` while an
/// add awaits verification or its rejection is being cleaned up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub requested_at: String,
    pub unverified: bool,
}

/// The seed node's explicit policy for the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seeding {
    pub policy: Policy,
    pub scope: Scope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Allow,
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    All,
    Followed,
}

/// A delegate and the tips of its `refs/heads/*` branches.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delegate {
    #[serde(with = "canonical_nid")]
    pub nid: NodeId,
    pub branches: BTreeMap<String, String>,
}

/// The reply to `GET /registry`, the discovery document: the service that
/// answers, its version and commit as its version line gives them, every
/// wire contract it serves, and the `WeForge` services the seed advertises.
/// `commit` ends in `-dirty` for a build with uncommitted changes and is null
/// for a build that knows no commit. Its members are never renamed, removed
/// or retyped. A client ignores members it does not know and decides nothing
/// from `service`, `version` or `commit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    pub service: String,
    pub version: String,
    #[serde(deserialize_with = "nullable")]
    pub commit: Option<String>,
    pub contracts: Vec<String>,
    /// Added after the baseline: each `WeForge` service the seed advertises,
    /// by its name, such as [`PAGES`](crate::PAGES), with its public
    /// addresses. Omitted when the seed advertises none, and read as empty
    /// when absent. Every client reads the discovery document before its
    /// first request, so nothing here can stop it: an entry it cannot read
    /// as [`ServiceAddresses`], such as one whose `status` is not a string, is
    /// left out, and a member that is not an object reads as none.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "services"
    )]
    pub services: BTreeMap<String, ServiceAddresses>,
}

/// Read `services` as [`Discovery::services`] describes.
fn services<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ServiceAddresses>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Addresses(ServiceAddresses),
        Other(serde::de::IgnoredAny),
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Member {
        Services(BTreeMap<String, Entry>),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Member::deserialize(deserializer)? {
        Member::Services(services) => services
            .into_iter()
            .filter_map(|(name, entry)| match entry {
                Entry::Addresses(addresses) => Some((name, addresses)),
                Entry::Other(_) => None,
            })
            .collect(),
        Member::Other(_) => BTreeMap::new(),
    })
}

/// A `WeForge` service's public addresses in the discovery document. A client
/// ignores addresses it does not know.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceAddresses {
    /// Where the service publishes its status documents, one per
    /// repository, under the service status contract: an `https://` URL
    /// ending in `/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

impl Discovery {
    /// Whether the server serves `contract`, compared by exact string.
    #[must_use]
    pub fn serves(&self, contract: &str) -> bool {
        self.contracts.iter().any(|served| served == contract)
    }
}

/// The reply to any request that failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReply<C = ErrorCode> {
    pub error: ErrorDetail<C>,
}

/// `message` is for people. Clients act on `code`, or on the HTTP status
/// for a code they do not know, and on `retryable`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorDetail<C = ErrorCode> {
    pub code: C,
    pub message: String,
    pub retryable: bool,
}

impl ErrorReply {
    /// The reply for `code`, with the retryability the contract gives it.
    #[must_use]
    pub fn new(code: ErrorCode, message: String) -> Self {
        Self {
            error: ErrorDetail {
                code,
                message,
                retryable: code.retryable(),
            },
        }
    }
}

/// Read a nullable member that must be present: `null` is `None`, and
/// absence is an error, because the member has its own deserializer.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// A RID member, written and read only in its canonical `rad:z…` form.
mod canonical_rid {
    use serde::{Deserialize as _, Deserializer, Serializer};

    use crate::RepoId;

    pub(super) fn serialize<S: Serializer>(rid: &RepoId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(rid)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<RepoId, D::Error> {
        let value = String::deserialize(deserializer)?;
        crate::canonical_rid(&value)
            .ok_or_else(|| serde::de::Error::custom("not a canonical repository identifier"))
    }
}

/// RIDs written and read only in their canonical `rad:z…` form.
mod canonical_rids {
    use serde::ser::SerializeSeq as _;
    use serde::{Deserialize as _, Deserializer, Serialize, Serializer};

    use crate::RepoId;

    pub(super) fn serialize<S: Serializer>(
        rids: &[RepoId],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        struct CanonicalRid<'a>(&'a RepoId);

        impl Serialize for CanonicalRid<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self.0)
            }
        }

        let mut sequence = serializer.serialize_seq(Some(rids.len()))?;
        for rid in rids {
            sequence.serialize_element(&CanonicalRid(rid))?;
        }
        sequence.end()
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<RepoId>, D::Error> {
        Vec::<String>::deserialize(deserializer)?
            .into_iter()
            .map(|value| {
                crate::canonical_rid(&value).ok_or_else(|| {
                    serde::de::Error::custom("not a canonical repository identifier")
                })
            })
            .collect()
    }
}

/// A NID member, written and read only in its canonical `z6Mk…` form.
mod canonical_nid {
    use serde::{Deserialize as _, Deserializer, Serializer};

    use crate::NodeId;

    pub(super) fn serialize<S: Serializer>(nid: &NodeId, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(nid)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<NodeId, D::Error> {
        let value = String::deserialize(deserializer)?;
        crate::canonical_nid(&value)
            .ok_or_else(|| serde::de::Error::custom("not a canonical node identifier"))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{
        Added, ChallengeReply, Delegate, Discovery, ErrorReply, Pending, Policy, Removed, Scope,
        Seeding, Service, ServiceAddresses, Status,
    };
    use crate::code::ErrorCode;
    use crate::{canonical_nid, canonical_rid};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const LAST_RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
    const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const OID: &str = "0123456789abcdef0123456789abcdef01234567";
    const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn json(value: &impl serde::Serialize) -> String {
        serde_json::to_string(value).expect("serialize")
    }

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "all reply baselines are checked together"
    )]
    fn every_reply_serializes_exactly_the_contracts_members_in_order() {
        let rid = canonical_rid(RID).expect("RID");
        let nid = canonical_nid(NID).expect("NID");
        assert_eq!(
            json(&ChallengeReply {
                challenge: HEX.parse().expect("challenge"),
                expires_in: 60,
            }),
            format!("{{\"challenge\":\"{HEX}\",\"expires_in\":60}}")
        );
        assert_eq!(
            json(&Added {
                rid,
                signer: nid,
                registered: false,
                added: true,
            }),
            format!(
                "{{\"rid\":\"{RID}\",\"signer\":\"{NID}\",\"registered\":false,\"added\":true}}"
            )
        );
        assert_eq!(
            json(&Removed {
                rid,
                signer: nid,
                registered: false,
                removed: true,
            }),
            format!(
                "{{\"rid\":\"{RID}\",\"signer\":\"{NID}\",\"registered\":false,\"removed\":true}}"
            )
        );
        assert_eq!(
            json(&Status {
                registered: true,
                added_at: Some("2026-09-26T00:00:00Z".to_owned()),
                pending: Some(Pending {
                    requested_at: "2026-09-27T00:00:00Z".to_owned(),
                    unverified: false,
                }),
                seeding: Some(Seeding {
                    policy: Policy::Allow,
                    scope: Scope::Followed,
                }),
                delegates: vec![Delegate {
                    nid,
                    branches: BTreeMap::from([("refs/heads/main".to_owned(), OID.to_owned())]),
                }],
                url: "https://h/nodes/h/r".to_owned(),
            }),
            format!(
                "{{\"registered\":true,\"added_at\":\"2026-09-26T00:00:00Z\",\
                 \"pending\":{{\"requested_at\":\"2026-09-27T00:00:00Z\",\"unverified\":false}},\
                 \"seeding\":{{\"policy\":\"allow\",\"scope\":\"followed\"}},\
                 \"delegates\":[{{\"nid\":\"{NID}\",\"branches\":{{\"refs/heads/main\":\"{OID}\"}}}}],\
                 \"url\":\"https://h/nodes/h/r\"}}"
            )
        );
        assert_eq!(
            json(&Status {
                registered: false,
                added_at: None,
                pending: None,
                seeding: None,
                delegates: Vec::new(),
                url: "u".to_owned(),
            }),
            "{\"registered\":false,\"added_at\":null,\"pending\":null,\"seeding\":null,\
             \"delegates\":[],\"url\":\"u\"}"
        );
        assert_eq!(
            json(&Service {
                service: "ci".into(),
                node: Some(DID.parse().expect("DID")),
                repositories: vec![rid, canonical_rid(LAST_RID).expect("last RID")],
            }),
            include_str!("../tests/v1/service-ci.json").trim_end_matches('\n')
        );
        assert_eq!(
            json(&Service {
                service: "ci".into(),
                node: None,
                repositories: vec![],
            }),
            include_str!("../tests/v1/service-ci-unset.json").trim_end_matches('\n')
        );
        assert_eq!(
            json(&ErrorReply::new(ErrorCode::NotDelegate, "no".to_owned())),
            "{\"error\":{\"code\":\"not-delegate\",\"message\":\"no\",\"retryable\":false}}"
        );
        assert_eq!(
            json(&ErrorReply::new(ErrorCode::Busy, "full".to_owned())),
            "{\"error\":{\"code\":\"busy\",\"message\":\"full\",\"retryable\":true}}"
        );
        assert_eq!(
            json(&Discovery {
                service: "registry".to_owned(),
                version: "0.1.0-dev".to_owned(),
                commit: None,
                contracts: vec!["weforge-registry-v1".to_owned()],
                services: BTreeMap::new(),
            }),
            "{\"service\":\"registry\",\"version\":\"0.1.0-dev\",\"commit\":null,\
             \"contracts\":[\"weforge-registry-v1\"]}"
        );
    }

    #[test]
    fn the_discovery_document_writes_its_services_last() {
        assert_eq!(
            json(&Discovery {
                service: "registry".to_owned(),
                version: "0.1.0-dev".to_owned(),
                commit: None,
                contracts: vec!["weforge-registry-v1".to_owned()],
                services: BTreeMap::from([(
                    crate::PAGES.to_owned(),
                    ServiceAddresses {
                        status: Some("https://pages.example.com/status/".to_owned()),
                    },
                )]),
            }),
            "{\"service\":\"registry\",\"version\":\"0.1.0-dev\",\"commit\":null,\
             \"contracts\":[\"weforge-registry-v1\"],\
             \"services\":{\"pages\":{\"status\":\"https://pages.example.com/status/\"}}}"
        );
    }

    #[test]
    fn identifiers_are_read_only_in_their_canonical_form() {
        let added = |rid: &str, signer: &str| {
            serde_json::from_value::<Added>(serde_json::json!(
                {"rid": rid, "signer": signer, "registered": false, "added": true}
            ))
        };
        assert!(added(RID, NID).is_ok());
        assert!(added(RID.trim_start_matches("rad:"), NID).is_err());
        assert!(added(RID, &format!("did:key:{NID}")).is_err());
        assert!(added("other", NID).is_err());
    }
}
