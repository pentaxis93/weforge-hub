//! The `Authorization` header of a signed request.

use std::fmt;

use base64ct::{Base64, Encoding as _};

use crate::request::Challenge;
use crate::{MAX_AUTHORIZATION_BYTES, SCHEME};

/// A header that does not follow the registry's grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidAuthorization(&'static str);

impl fmt::Display for InvalidAuthorization {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for InvalidAuthorization {}

/// An `Authorization` header: the challenge, and the binary SSHSIG signature
/// its value carries as canonical padded base64.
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
        let challenge = challenge.parse().map_err(|_| {
            InvalidAuthorization("challenge must be 64 lowercase hexadecimal digits")
        })?;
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
    use super::Authorization;
    use crate::MAX_AUTHORIZATION_BYTES;
    use crate::request::Challenge;

    const HEX: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn challenge() -> Challenge {
        HEX.parse().expect("challenge")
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
    fn authorization_refuses_every_other_shape() {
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

    #[test]
    fn the_limit_is_measured_on_the_whole_value() {
        let fixed = "WeForge-SSHSIG challenge=\"\", signature=\"\"".len() + 64;
        let fits = format!(
            "WeForge-SSHSIG challenge=\"{HEX}\", signature=\"{}\"",
            "A".repeat(MAX_AUTHORIZATION_BYTES - fixed)
        );
        assert_eq!(fits.len(), MAX_AUTHORIZATION_BYTES);
        let error = Authorization::parse(fits.as_bytes()).expect_err("not base64 of a signature");
        assert_ne!(error.to_string(), "authorization header exceeds 2 KiB");
        let over = format!("{fits} ");
        assert_eq!(
            Authorization::parse(over.as_bytes())
                .expect_err("oversized")
                .to_string(),
            "authorization header exceeds 2 KiB"
        );
    }
}
