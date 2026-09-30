use std::time::Duration;

use crate::Error;

/// The time the seed may spend on one piece of pending work. It is never
/// zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeout(Duration);

impl Timeout {
    /// The budget every command uses unless it is given another: 180 seconds.
    pub const DEFAULT: Self = Self(Duration::from_secs(180));

    /// A timeout of `seconds`.
    ///
    /// # Errors
    ///
    /// Returns `invalid-option` for zero.
    pub fn from_secs(seconds: u64) -> Result<Self, Error> {
        if seconds == 0 {
            return Err(Error::InvalidOption(
                "timeout must be a positive integer".to_owned(),
            ));
        }
        Ok(Self(Duration::from_secs(seconds)))
    }

    /// The timeout in whole seconds.
    #[must_use]
    pub const fn as_secs(self) -> u64 {
        self.0.as_secs()
    }

    /// The timeout as a duration.
    #[must_use]
    pub const fn duration(self) -> Duration {
        self.0
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use super::Timeout;
    use crate::{Error, ErrorCode};

    #[test]
    fn a_timeout_is_a_positive_number_of_seconds() {
        assert_eq!(
            Timeout::from_secs(0),
            Err(Error::InvalidOption(
                "timeout must be a positive integer".to_owned()
            ))
        );
        assert_eq!(
            Timeout::from_secs(0).unwrap_err().code(),
            ErrorCode::InvalidOption
        );
        let one = Timeout::from_secs(1).unwrap();
        assert_eq!(one.as_secs(), 1);
        assert_eq!(one.duration(), Duration::from_secs(1));
        assert_eq!(
            Timeout::from_secs(u64::MAX).unwrap().duration(),
            Duration::from_secs(u64::MAX)
        );
    }

    #[test]
    fn the_default_timeout_is_180_seconds() {
        assert_eq!(Timeout::DEFAULT, Timeout::from_secs(180).unwrap());
        assert_eq!(Timeout::DEFAULT.as_secs(), 180);
    }
}
