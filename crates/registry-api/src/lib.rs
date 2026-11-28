//! The `WeForge` registry API, as the registry API contract
//! (`contracts/registry-api.md`) defines it: the language the registry
//! service and its clients share.
//!
//! It holds the protocol and nothing else: the constants and paths, the
//! signed text, the `Authorization` header, SSHSIG signing and verification,
//! the reply bodies and the error codes. It holds no HTTP client or server;
//! re-challenging, polling and reply classification belong to clients, and
//! routing and challenge storage to the service.
//!
//! A server sends exactly the members its version of the contract lists, and
//! its types hold only [`ErrorCode`]. A client reads tolerantly: it ignores
//! members it does not know, requires every member of the v1 baseline
//! (`null` is a value, absence is not), and reads codes as [`ReceivedCode`],
//! so an unknown code is not a broken reply.

mod authorization;
mod code;
mod did;
mod reply;
mod request;
mod signature;

use std::time::Duration;

pub use radicle_core::{NodeId, RepoId};

pub use authorization::{Authorization, InvalidAuthorization};
pub use code::{ErrorCode, ReceivedCode, UnknownCode};
pub use did::{InvalidNodeDid, NodeDid};
pub use reply::{
    Added, ChallengeReply, Delegate, Discovery, ErrorDetail, ErrorReply, Pending, Policy, Removed,
    Scope, Seeding, Service, ServiceAddresses, Status,
};
pub use request::{Action, Challenge, InvalidChallenge, signed_text};
pub use signature::{BadSignature, SignError, sign, verify};

/// Every path of `weforge-registry-v1` starts with this prefix.
pub const PREFIX: &str = "/registry/v1";

/// The wire contract this crate speaks: the first line of the signed text,
/// and the name a discovery document lists.
pub const CONTRACT: &str = "weforge-registry-v1";

/// Where a registry answers its discovery document, [`Discovery`]: outside
/// [`PREFIX`], so that it outlives v1.
pub const DISCOVERY_PATH: &str = "/registry";

/// `WeForge` Pages' name among the discovery document's
/// [`services`](Discovery::services): the stem of its `.weforge/pages.toml`.
pub const PAGES: &str = "pages";

/// `WeForge`'s releases service's name among the discovery document's
/// [`services`](Discovery::services): the stem of its `.weforge/releases.toml`.
pub const RELEASES: &str = "releases";

/// `WeForge` CI's service name.
pub const CI: &str = "ci";

/// The SSHSIG namespace every registry signature uses.
pub const NAMESPACE: &str = "registry-v1@weforge.build";

/// The authorization scheme name.
pub const SCHEME: &str = "WeForge-SSHSIG";

/// The largest `Authorization` header value a server accepts, in bytes.
pub const MAX_AUTHORIZATION_BYTES: usize = 2048;

/// How long an issued challenge stays valid; also its `expires_in`.
pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(60);

/// The path that issues challenges: `/registry/v1/challenges`.
#[must_use]
pub fn challenges_path() -> String {
    format!("{PREFIX}/challenges")
}

/// A repository's path: `/registry/v1/repositories/rad:z…`.
#[must_use]
pub fn repository_path(rid: &RepoId) -> String {
    format!("{PREFIX}/repositories/{rid}")
}

/// A service's path: `/registry/v1/services/{service}`.
#[must_use]
pub fn service_path(service: &str) -> String {
    format!("{PREFIX}/services/{service}")
}

/// `value` as a RID, only in its canonical `rad:z…` form: the bare
/// multibase form Radicle also parses is refused.
#[must_use]
pub fn canonical_rid(value: &str) -> Option<RepoId> {
    value
        .parse::<RepoId>()
        .ok()
        .filter(|rid| rid.to_string() == value)
}

/// `value` as a NID, only in its canonical `z6Mk…` form: the `did:key:`
/// form Radicle also parses is refused.
#[must_use]
pub fn canonical_nid(value: &str) -> Option<NodeId> {
    value
        .parse::<NodeId>()
        .ok()
        .filter(|nid| nid.to_string() == value)
}

#[cfg(test)]
mod tests {
    use super::{CI, canonical_nid, canonical_rid, challenges_path, repository_path, service_path};

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    #[test]
    fn paths_are_built_under_the_prefix() {
        let rid = canonical_rid(RID).expect("RID");
        assert_eq!(service_path(CI), "/registry/v1/services/ci");
        assert_eq!(challenges_path(), "/registry/v1/challenges");
        assert_eq!(
            repository_path(&rid),
            format!("/registry/v1/repositories/{RID}")
        );
    }

    #[test]
    fn only_canonical_identifiers_are_accepted() {
        assert!(canonical_rid(RID).is_some());
        assert!(canonical_nid(NID).is_some());
        for rid in [
            "z6k5SHCkrAeE5ZMJiURaLvBkEN3c",
            "rad:",
            "",
            "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3",
        ] {
            assert!(canonical_rid(rid).is_none(), "{rid}");
        }
        for nid in [&format!("did:key:{NID}"), "z6Mk", ""] {
            assert!(canonical_nid(nid).is_none(), "{nid}");
        }
    }
}
