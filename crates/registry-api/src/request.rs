//! What a client sends: the action, the challenge and the text it signs.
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
        "{}\nhost {host}\naction {}\nrid {rid}\nchallenge {challenge}\n",
        crate::CONTRACT,
        action.as_str()
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::{Action, Challenge, signed_text};
    use crate::canonical_rid;

    const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const RID: &str = "rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c";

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
}
