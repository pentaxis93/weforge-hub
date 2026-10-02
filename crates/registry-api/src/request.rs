//! What a client sends: the action, the challenge, the text it signs and the
//! status request's target query.
//!
//! Client and server build the signed text from values they already know, so
//! a signature never depends on how JSON or HTTP happens to be encoded.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::RepoId;

/// What a signed request asks the seed to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// `PUT /registry/v1/repositories/{rid}`.
    Add,
    /// `DELETE /registry/v1/repositories/{rid}`.
    Remove,
}

impl Action {
    /// The action's name in the signed text and the audit line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
        }
    }
}

/// A one-time challenge: 32 bytes, written as 64 lowercase hexadecimal
/// digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Challenge([u8; 32]);

impl Challenge {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for Challenge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// A challenge that is not 64 lowercase hexadecimal digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidChallenge;

impl fmt::Display for InvalidChallenge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("challenge must be 64 lowercase hexadecimal digits")
    }
}

impl std::error::Error for InvalidChallenge {}

impl FromStr for Challenge {
    type Err = InvalidChallenge;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if value.len() != 64 {
            return Err(InvalidChallenge);
        }
        let mut bytes = [0_u8; 32];
        let (pairs, _) = value.as_bytes().as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            let high = digit(pair[0]).ok_or(InvalidChallenge)?;
            let low = digit(pair[1]).ok_or(InvalidChallenge)?;
            *byte = (high << 4) | low;
        }
        Ok(Self(bytes))
    }
}

fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

impl Serialize for Challenge {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Challenge {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The exact bytes a client signs to perform `action` on `rid`: five lines
/// of ASCII, each ending in one LF. `host` is the seed's public host.
#[must_use]
pub fn signed_text(host: &str, action: Action, rid: &RepoId, challenge: &Challenge) -> Vec<u8> {
    format!(
        "weforge-registry-v1\nhost {host}\naction {}\nrid {rid}\nchallenge {challenge}\n",
        action.as_str()
    )
    .into_bytes()
}

/// A status request's query parameters, which select a target. A client
/// gives all three or none; a server reads whichever were given, and
/// refuses unknown or repeated parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creator_nid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub initial_commit: Option<String>,
}

impl TargetQuery {
    /// A query selecting the target `(creator_nid, branch, initial_commit)`.
    #[must_use]
    pub fn new(creator_nid: &str, branch: &str, initial_commit: &str) -> Self {
        Self {
            creator_nid: Some(creator_nid.to_owned()),
            branch: Some(branch.to_owned()),
            initial_commit: Some(initial_commit.to_owned()),
        }
    }

    /// True when the query selects no target.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.creator_nid.is_none() && self.branch.is_none() && self.initial_commit.is_none()
    }

    /// The selected target, when all three parameters were given.
    #[must_use]
    pub fn complete(&self) -> Option<(&str, &str, &str)> {
        Some((
            self.creator_nid.as_deref()?,
            self.branch.as_deref()?,
            self.initial_commit.as_deref()?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Challenge, TargetQuery, signed_text};
    use crate::canonical_rid;

    const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";
    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    fn challenge() -> Challenge {
        HEX.parse().expect("challenge")
    }

    #[test]
    fn signed_text_matches_the_contract_example_byte_for_byte() {
        let rid = canonical_rid(RID).expect("RID");
        assert_eq!(
            signed_text("seed.weforge.build", Action::Add, &rid, &challenge()),
            format!(
                "weforge-registry-v1\nhost seed.weforge.build\naction add\nrid {RID}\nchallenge {HEX}\n"
            )
            .into_bytes()
        );
        assert_eq!(
            signed_text("127.0.0.1", Action::Remove, &rid, &challenge()),
            format!(
                "weforge-registry-v1\nhost 127.0.0.1\naction remove\nrid {RID}\nchallenge {HEX}\n"
            )
            .into_bytes()
        );
    }

    #[test]
    fn challenges_are_exactly_64_lowercase_hex_digits() {
        assert_eq!(challenge().to_string(), HEX);
        assert_eq!(
            Challenge::from_bytes([0xab; 32]).to_string(),
            "ab".repeat(32)
        );
        for invalid in [
            HEX.to_uppercase(),
            HEX[..63].to_owned(),
            format!("{HEX}0"),
            HEX.replace('9', "g"),
            String::new(),
        ] {
            assert!(invalid.parse::<Challenge>().is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn a_challenge_is_a_json_string() {
        assert_eq!(
            serde_json::to_value(challenge()).expect("serialize"),
            serde_json::json!(HEX)
        );
        assert_eq!(
            serde_json::from_value::<Challenge>(serde_json::json!(HEX)).expect("deserialize"),
            challenge()
        );
        assert!(
            serde_json::from_value::<Challenge>(serde_json::json!(HEX.to_uppercase())).is_err()
        );
    }

    #[test]
    fn the_target_query_is_form_encoded_in_contract_order() {
        for branch in [
            "refs/heads/main",
            "refs/heads/a+b",
            "refs/heads/a&b=c",
            "refs/heads/100%",
            "refs/heads/#1",
            "refs/heads/with space",
            "refs/heads/zweig-ä",
        ] {
            let query = TargetQuery::new(NID, branch, &"0".repeat(40));
            let encoded = serde_urlencoded::to_string(&query).expect("encode");
            assert!(encoded.starts_with("creator_nid="), "{encoded}");
            let pairs: Vec<(String, String)> =
                serde_urlencoded::from_str(&encoded).expect("decode pairs");
            assert_eq!(
                pairs,
                vec![
                    ("creator_nid".into(), NID.into()),
                    ("branch".into(), branch.into()),
                    ("initial_commit".into(), "0".repeat(40)),
                ]
            );
        }
        let plus = TargetQuery::new(NID, "refs/heads/a+b", &"0".repeat(40));
        assert!(
            serde_urlencoded::to_string(&plus)
                .expect("encode")
                .contains("a%2Bb")
        );
    }

    #[test]
    fn a_server_reads_any_subset_and_refuses_other_parameters() {
        let read = |query: &str| serde_urlencoded::from_str::<TargetQuery>(query);
        assert!(read("").expect("empty").is_empty());
        let partial = read("creator_nid=z6Mk").expect("partial");
        assert!(!partial.is_empty());
        assert_eq!(partial.complete(), None);
        let complete = read("creator_nid=a&branch=b&initial_commit=c").expect("complete");
        assert_eq!(complete.complete(), Some(("a", "b", "c")));
        assert_eq!(
            read("creator_nid=&branch=&initial_commit=")
                .expect("empty values")
                .complete(),
            Some(("", "", ""))
        );
        assert!(read("other=1").is_err());
        assert!(read("creator_nid=a&creator_nid=b&branch=c&initial_commit=d").is_err());
    }
}
