//! The `WeForge` service status document: one public JSON document per
//! repository, in which a `WeForge` service reports how it sees that
//! repository. A service writes it with these types after every run, and
//! the `weforge` command reads it with the same types.
//!
//! The [service status contract] is the authority; this crate implements
//! its shape. A reader ignores members it does not know, and
//! [`SCHEMA_VERSION`] changes only for a breaking change in the contract's
//! terms.
//!
//! [service status contract]: https://weforge.build/nodes/seed.weforge.build/rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr/tree/main/contracts/service-status.md

use serde::{Deserialize, Deserializer, Serialize};
use time::OffsetDateTime;

/// The document's shape version. A document carrying another version is
/// not one a reader of this version can read.
pub const SCHEMA_VERSION: u32 = 1;

/// How a service sees one repository, as of one run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub schema_version: u32,
    /// The repository ID in full, `rad:` and its case kept.
    pub rid: String,
    /// When the run that wrote the document took place.
    #[serde(with = "rfc3339")]
    pub run: OffsetDateTime,
    /// After this time the service has not run since the document was
    /// written: `run` plus twice the service's poll interval.
    #[serde(with = "rfc3339")]
    pub stale_after: OffsetDateTime,
    /// Whether the repository's files at its canonical default head turn
    /// the service on.
    pub declared: bool,
    /// Every name the repository asks for or holds.
    pub names: Vec<Name>,
    /// The repository-level lines that are about no single name.
    pub notes: Vec<String>,
}

impl Document {
    /// The document's file name under the service's status address,
    /// `<rid>.json`, with the repository ID as given: `rad:` and its case
    /// kept.
    #[must_use]
    pub fn file_name(rid: &str) -> String {
        format!("{rid}.json")
    }
}

/// One name a repository asks for or holds, and whether it is served.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Name {
    pub name: String,
    pub kind: Kind,
    pub state: State,
    /// The full commit of the `pages` branch the name serves, when it
    /// serves one.
    #[serde(deserialize_with = "nullable")]
    pub tip: Option<String>,
    /// Why the name is not served as declared, in the service's journal
    /// words, word for word.
    #[serde(deserialize_with = "nullable")]
    pub reason: Option<String>,
}

/// Where a name comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The name every declaring repository has, from its repository ID.
    Derived,
    /// The label the repository chose.
    Label,
    /// A domain the repository declared.
    Domain,
}

/// What the service did with a name on its last run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Deployed, or unchanged since it was.
    Serving,
    /// The service is still updating it.
    Pending,
    /// Not served, for the reason given.
    Skipped,
    /// Left as it was, for the reason given.
    Kept,
    /// The service failed on it, for the reason given.
    Failed,
}

/// The document's times as serde reads and writes them: RFC 3339, written in
/// UTC to the second whatever the value's offset and precision, so every
/// writer's documents read alike, and read in any RFC 3339 form. Use it as
/// `#[serde(with = "weforge_status_api::rfc3339")]` to carry a document's
/// time into another shape.
///
/// It formats through `time`'s RFC 3339 support, as `time::serde::rfc3339`
/// does. `time`'s `serde` feature would also turn on `deranged`'s, changing
/// that crate's `Cargo.lock` entry, which the seed's programs build from.
pub mod rfc3339 {
    use serde::{Deserialize as _, Deserializer, Serializer};
    use time::format_description::well_known::Rfc3339;
    use time::{OffsetDateTime, UtcOffset};

    /// `time` as the document writes it, such as `2026-10-30T18:20:11Z`.
    #[must_use]
    pub fn format(time: &OffsetDateTime) -> String {
        let utc = time.to_offset(UtcOffset::UTC);
        let whole = utc.replace_nanosecond(0).unwrap_or(utc);
        // A UTC time of the four-digit years `OffsetDateTime` can hold
        // always formats as RFC 3339.
        whole.format(&Rfc3339).unwrap_or_default()
    }

    /// Write `time` as [`format`] gives it.
    ///
    /// # Errors
    ///
    /// Only the serializer's own.
    pub fn serialize<S: Serializer>(
        time: &OffsetDateTime,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format(time))
    }

    /// Read any RFC 3339 time.
    ///
    /// # Errors
    ///
    /// A value that is not a string in RFC 3339.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<OffsetDateTime, D::Error> {
        let text = String::deserialize(deserializer)?;
        OffsetDateTime::parse(&text, &Rfc3339).map_err(serde::de::Error::custom)
    }
}

/// Read a nullable member that must be present: `null` is `None`, and
/// absence is an error, because the member has its own deserializer.
fn nullable<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}
