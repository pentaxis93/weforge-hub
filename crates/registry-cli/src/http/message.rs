//! The registry's signed text and `Authorization` header.
//!
//! Client and server build the same bytes from values they already know, so
//! a signature never depends on how JSON or HTTP happens to be encoded.

use std::fmt;
use std::str::FromStr;

use base64ct::{Base64, Encoding as _};
use weforge_registry::Host;
use weforge_seed_radicle::Rid;

/// The SSHSIG namespace every registry signature uses.
pub const NAMESPACE: &str = "registry-v1@weforge.build";

/// The authorization scheme name.
pub const SCHEME: &str = "WeForge-SSHSIG";

/// The largest `Authorization` header value accepted, in bytes.
pub const MAX_AUTHORIZATION_BYTES: usize = 2048;

/// What a signed request asks the seed to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// A one-time challenge: 32 bytes, written as 64 lowercase hexadecimal digits.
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

/// A header or challenge that does not follow the registry's grammar.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidAuthorization(&'static str);

impl FromStr for Challenge {
    type Err = InvalidAuthorization;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidAuthorization("challenge must be 64 lowercase hexadecimal digits");
        if value.len() != 64 {
            return Err(invalid());
        }
        let mut bytes = [0_u8; 32];
        let (chunks, _remainder) = value.as_bytes().as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(chunks) {
            let high = digit(pair[0]).ok_or_else(invalid)?;
            let low = digit(pair[1]).ok_or_else(invalid)?;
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

/// The exact bytes a client signs to perform `action` on `rid`.
#[must_use]
pub fn signed_text(host: &Host, action: Action, rid: &Rid, challenge: &Challenge) -> Vec<u8> {
    format!(
        "weforge-registry-v1\nhost {host}\naction {}\nrid {rid}\nchallenge {challenge}\n",
        action.as_str()
    )
    .into_bytes()
}

/// A parsed `Authorization` header: the challenge, and the binary SSHSIG
/// signature decoded from its base64.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authorization {
    pub challenge: Challenge,
    pub signature: Vec<u8>,
}

impl Authorization {
    /// Parse a header value of exactly
    /// `WeForge-SSHSIG challenge="<hex>", signature="<base64>"`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidAuthorization`] for an oversized value, any other
    /// scheme, parameter order, spacing or quoting, a malformed challenge, or
    /// a signature that is empty or not canonical padded base64.
    pub fn parse(value: &[u8]) -> Result<Self, InvalidAuthorization> {
        if value.len() > MAX_AUTHORIZATION_BYTES {
            return Err(InvalidAuthorization("authorization header exceeds 2 KiB"));
        }
        let value = std::str::from_utf8(value)
            .map_err(|_| InvalidAuthorization("authorization header is not valid UTF-8"))?;
        let rest = value
            .strip_prefix(SCHEME)
            .and_then(|rest| rest.strip_prefix(" challenge=\""))
            .ok_or(InvalidAuthorization(
                "authorization must use the WeForge-SSHSIG scheme",
            ))?;
        let (challenge, rest) = rest
            .split_once("\", signature=\"")
            .ok_or(InvalidAuthorization(
                "authorization must carry a challenge, then a signature",
            ))?;
        let signature = rest
            .strip_suffix('"')
            .filter(|signature| !signature.contains('"'))
            .ok_or(InvalidAuthorization(
                "authorization signature must be quoted",
            ))?;
        let challenge = challenge.parse()?;
        let signature = Base64::decode_vec(signature)
            .ok()
            .filter(|signature| !signature.is_empty())
            .ok_or(InvalidAuthorization(
                "authorization signature must be padded base64",
            ))?;
        Ok(Self {
            challenge,
            signature,
        })
    }

    /// The header value a client sends.
    #[must_use]
    pub fn to_header(&self) -> String {
        format!(
            "{SCHEME} challenge=\"{}\", signature=\"{}\"",
            self.challenge,
            Base64::encode_string(&self.signature)
        )
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use weforge_registry::Host;
    use weforge_seed_radicle::Rid;

    use super::{Action, Authorization, Challenge, MAX_AUTHORIZATION_BYTES, signed_text};

    const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn challenge() -> Challenge {
        HEX.parse().expect("challenge")
    }

    #[test]
    fn signed_text_is_five_lf_terminated_lines() {
        let text = signed_text(
            &Host::from_str("seed.weforge.build").expect("host"),
            Action::Add,
            &Rid::from_str("rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c").expect("rid"),
            &challenge(),
        );
        assert_eq!(
            String::from_utf8(text).expect("ASCII"),
            format!(
                "weforge-registry-v1\nhost seed.weforge.build\naction add\n\
                 rid rad:z6k5SHCkrAeE5ZMJiURaLvBkEN3c\nchallenge {HEX}\n"
            )
        );
        assert_eq!(Action::Remove.as_str(), "remove");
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
    fn authorization_round_trips_through_its_exact_grammar() {
        let authorization = Authorization {
            challenge: challenge(),
            signature: vec![1, 2, 3],
        };
        let header = authorization.to_header();
        assert_eq!(
            header,
            format!("WeForge-SSHSIG challenge=\"{HEX}\", signature=\"AQID\"")
        );
        assert_eq!(Authorization::parse(header.as_bytes()), Ok(authorization));
    }

    #[test]
    fn authorization_rejects_every_other_shape() {
        let oversized = format!(
            "WeForge-SSHSIG challenge=\"{HEX}\", signature=\"{}\"",
            "A".repeat(MAX_AUTHORIZATION_BYTES)
        );
        for invalid in [
            format!("Bearer {HEX}"),
            format!("weforge-sshsig challenge=\"{HEX}\", signature=\"AQID\""),
            format!("WeForge-SSHSIG signature=\"AQID\", challenge=\"{HEX}\""),
            format!("WeForge-SSHSIG challenge={HEX}, signature=AQID"),
            format!("WeForge-SSHSIG  challenge=\"{HEX}\", signature=\"AQID\""),
            format!("WeForge-SSHSIG challenge=\"{HEX}\",signature=\"AQID\""),
            format!("WeForge-SSHSIG challenge=\"{HEX}\", signature=\"AQID\", extra=\"1\""),
            format!("WeForge-SSHSIG challenge=\"{HEX}\", signature=\"AQI\""),
            format!("WeForge-SSHSIG challenge=\"{HEX}\", signature=\"\""),
            format!(
                "WeForge-SSHSIG challenge=\"{}\", signature=\"AQID\"",
                HEX.to_uppercase()
            ),
            oversized,
        ] {
            assert!(
                Authorization::parse(invalid.as_bytes()).is_err(),
                "accepted {invalid}"
            );
        }
        assert!(Authorization::parse(&[0xff, 0xfe]).is_err());
    }
}
