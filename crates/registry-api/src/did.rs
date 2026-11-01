//! A service node's DID, with a canonical Radicle node identifier.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::NodeId;

/// A service node's `did:key:` identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeDid(NodeId);

impl NodeDid {
    /// The canonical node identifier carried by this DID.
    #[must_use]
    pub fn nid(&self) -> &NodeId {
        &self.0
    }
}

impl From<NodeId> for NodeDid {
    fn from(nid: NodeId) -> Self {
        Self(nid)
    }
}

impl fmt::Display for NodeDid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "did:key:{}", self.0)
    }
}

impl FromStr for NodeDid {
    type Err = InvalidNodeDid;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .strip_prefix("did:key:")
            .and_then(crate::canonical_nid)
            .map(Self)
            .ok_or(InvalidNodeDid)
    }
}

impl Serialize for NodeDid {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for NodeDid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// A value that is not a DID carrying a canonical node identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidNodeDid;

impl fmt::Display for InvalidNodeDid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("not `did:key:` and a canonical node identifier")
    }
}

impl std::error::Error for InvalidNodeDid {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{InvalidNodeDid, NodeDid};
    use crate::canonical_nid;

    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";
    const DID: &str = "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    #[test]
    fn a_node_did_round_trips_through_its_canonical_string() {
        let did: NodeDid = DID.parse().expect("DID");
        assert_eq!(did.to_string(), DID);
        assert_eq!(did.nid(), &canonical_nid(NID).expect("NID"));
    }

    #[test]
    fn a_node_did_refuses_every_other_form() {
        for invalid in [
            NID.to_owned(),
            String::new(),
            "did:key:".to_owned(),
            "did:key:z6Mk".to_owned(),
            format!("DID:KEY:{NID}"),
            format!("{DID} "),
        ] {
            assert_eq!(invalid.parse::<NodeDid>(), Err(InvalidNodeDid), "{invalid}");
        }
    }

    #[test]
    fn a_node_did_reads_and_writes_only_the_did_string() {
        let nid = canonical_nid(NID).expect("NID");
        let did = NodeDid::from(nid);
        assert_eq!(serde_json::to_value(did).expect("serialize"), json!(DID));
        assert_eq!(
            serde_json::from_value::<NodeDid>(json!(DID)).expect("DID"),
            did
        );
        assert!(serde_json::from_value::<NodeDid>(json!(NID)).is_err());
    }
}
