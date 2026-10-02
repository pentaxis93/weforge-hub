use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::Error;

/// A UTC instant with one-second precision, written as the ledger stores it:
/// `YYYY-MM-DDTHH:MM:SSZ`.
///
/// A settlement matches pending work by the stored text, so a timestamp
/// prints exactly the text it was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(OffsetDateTime);

impl Timestamp {
    /// The current time, truncated to the second.
    #[must_use]
    pub fn now() -> Self {
        Self(OffsetDateTime::now_utc().truncate_to_second())
    }

    /// One second later.
    ///
    /// # Errors
    ///
    /// Returns `corrupt-state` at the last second the ledger can store.
    pub(crate) fn next_second(self) -> Result<Self, Error> {
        self.0
            .checked_add(time::Duration::SECOND)
            .filter(|next| next.year() <= 9999)
            .map(Self)
            .ok_or_else(|| Error::CorruptState("ledger timestamp cannot be advanced".to_owned()))
    }

    /// How long ago this was at `now`: zero when `now` is not later.
    #[must_use]
    pub(crate) fn age_at(self, now: Self) -> Duration {
        Duration::try_from(now.0 - self.0).unwrap_or(Duration::ZERO)
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let time = self.0;
        write!(
            formatter,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            time.year(),
            u8::from(time.month()),
            time.day(),
            time.hour(),
            time.minute(),
            time.second()
        )
    }
}

impl FromStr for Timestamp {
    type Err = Error;

    /// Accept only the canonical form: text that names an instant but would
    /// print differently, such as a lowercase `z`, a fraction of a second or
    /// a numeric offset, is refused.
    ///
    /// # Errors
    ///
    /// Returns `corrupt-state` for any other text.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        OffsetDateTime::parse(value, &Rfc3339)
            .ok()
            .map(Self)
            .filter(|timestamp| timestamp.to_string() == value)
            .ok_or_else(|| {
                Error::CorruptState("ledger contains an invalid UTC timestamp".to_owned())
            })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::str::FromStr as _;
    use std::time::Duration;

    use super::Timestamp;
    use crate::ErrorCode;

    fn at(value: &str) -> Timestamp {
        Timestamp::from_str(value).unwrap()
    }

    #[test]
    fn canonical_text_round_trips() {
        for value in [
            "2026-09-24T12:00:00Z",
            "0000-01-01T00:00:00Z",
            "2024-02-29T23:59:59Z",
            "9999-12-31T23:59:59Z",
        ] {
            assert_eq!(at(value).to_string(), value);
        }
    }

    #[test]
    fn text_that_would_print_differently_is_corrupt() {
        for value in [
            "",
            "yesterday",
            "2026-09-24T12:00:00z",
            "2026-09-24t12:00:00Z",
            "2026-09-24 12:00:00Z",
            "2026-09-24T12:00:00",
            "2026-09-24T12:00:00.000Z",
            "2026-09-24T12:00:00.5Z",
            "2026-09-24T12:00:00+00:00",
            "2026-09-24T13:00:00+01:00",
            "2026-09-24T12:00:60Z",
            "2026-02-30T12:00:00Z",
            "2026-9-24T12:00:00Z",
            "+2026-09-24T12:00:00Z",
            "12026-09-24T12:00:00Z",
            " 2026-09-24T12:00:00Z",
            "2026-09-24T12:00:00Z\n",
        ] {
            assert_eq!(
                Timestamp::from_str(value).map_err(|error| error.code()),
                Err(ErrorCode::CorruptState),
                "{value:?}"
            );
        }
    }

    #[test]
    fn now_has_no_fraction_of_a_second() {
        let now = Timestamp::now();
        assert_eq!(at(&now.to_string()), now);
    }

    #[test]
    fn the_next_second_crosses_every_boundary_and_stops_at_the_last() {
        assert_eq!(
            at("2026-09-24T12:00:00Z").next_second().unwrap(),
            at("2026-09-24T12:00:01Z")
        );
        assert_eq!(
            at("2026-12-31T23:59:59Z").next_second().unwrap(),
            at("2027-01-01T00:00:00Z")
        );
        assert_eq!(
            at("9999-12-31T23:59:59Z")
                .next_second()
                .map_err(|error| error.code()),
            Err(ErrorCode::CorruptState)
        );
    }

    #[test]
    fn timestamps_order_by_time_and_measure_age() {
        let earlier = at("2026-09-24T12:00:00Z");
        let later = at("2026-09-25T12:00:01Z");

        assert!(earlier < later);
        assert_eq!(earlier.age_at(later), Duration::from_secs(24 * 60 * 60 + 1));
        assert_eq!(earlier.age_at(earlier), Duration::ZERO);
        assert_eq!(later.age_at(earlier), Duration::ZERO, "a clock behind");
        assert_eq!(
            at("0000-01-01T00:00:00Z").age_at(at("9999-12-31T23:59:59Z")),
            Duration::from_secs(315_569_519_999)
        );
    }
}
