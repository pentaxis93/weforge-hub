//! A view of the profile that can read the node but never change it.

use std::time::Instant;

use weforge_registry::Node;
use weforge_seed_radicle::{
    CancellationToken, CanonicalIdentity, Error as NodeError, Profile, Rid, SeedPolicy,
};

/// Forwards reads to a profile and refuses every action, so a registry
/// request can check delegates but can never seed, fetch, unseed or delete.
pub(crate) struct ReadOnlyNode<'profile>(pub(crate) &'profile Profile);

fn refused() -> NodeError {
    NodeError::Read {
        context: "registry node access",
        detail: "the registry never changes the node".to_owned(),
    }
}

impl Node for ReadOnlyNode<'_> {
    fn identity(&self, rid: &Rid) -> Result<CanonicalIdentity, NodeError> {
        self.0.identity(rid)
    }

    fn seed(&self, _: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
        Err(refused())
    }

    fn policy(&self, rid: &Rid) -> Result<Option<SeedPolicy>, NodeError> {
        self.0.policy(rid)
    }

    fn fetch(&self, _: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
        Err(refused())
    }

    fn unseed(&self, _: &Rid, _: Instant, _: &CancellationToken) -> Result<(), NodeError> {
        Err(refused())
    }

    fn delete_storage(&self, _: &Rid) -> Result<bool, NodeError> {
        Err(refused())
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;
    use std::time::Instant;

    use weforge_registry::Node;
    use weforge_seed_radicle::{CancellationToken, Nid, Profile, Rid};

    use super::ReadOnlyNode;
    use crate::http::testing::Site;

    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    #[test]
    fn reads_pass_through_and_every_action_is_refused() {
        let site = Site::new();
        site.identity(RID, &[NID]);
        let profile = Profile::open(&site.home, "/dev/null").expect("profile");
        let node = ReadOnlyNode(&profile);
        let rid = Rid::from_str(RID).expect("rid");
        let cancel = CancellationToken::new();
        let deadline = Instant::now();

        assert_eq!(
            node.identity(&rid).expect("identity").delegates,
            [Nid::from_str(NID).expect("nid")]
        );
        assert!(node.policy(&rid).expect("policy").is_none());
        assert!(node.seed(&rid, deadline, &cancel).is_err());
        assert!(node.fetch(&rid, deadline, &cancel).is_err());
        assert!(node.unseed(&rid, deadline, &cancel).is_err());
        assert!(node.delete_storage(&rid).is_err());
        assert!(
            site.home
                .join("storage")
                .join(RID.trim_start_matches("rad:"))
                .is_dir()
        );
    }
}
