//! Registry endpoint configuration: the built-in production values, the
//! development override named by `WEFORGE_REGISTRY_CONFIG`, and the binding a
//! public operation journals so it cannot switch endpoints on resume.

use crate::report::{Error, ErrorCode};
use serde::{Deserialize, Serialize};
use std::{fs, io::Read, path::Path, str::FromStr, time::Duration};

pub const CONFIG_ENV: &str = "WEFORGE_REGISTRY_CONFIG";
pub const RETIRED_CONFIG_ENV: &str = "WEFORGE_DEV_SEED_CONFIG";
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);
pub const PRODUCTION_URL: &str = "https://seed.weforge.build/registry/v1";
const PRODUCTION_HOST: &str = "seed.weforge.build";
pub const PRODUCTION_SEED_NID: &str = "z6MkusZXALaFL46hkVKbJEXNV3VHz3yd2qNBdD6t6rt8RHo2";
pub const PRODUCTION_SEED_ADDRESS: &str = "seed.weforge.build:8776";
pub(crate) const MAX_CONFIG_BYTES: usize = 16 * 1024;

/// The effective endpoint recorded with a public operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryBinding {
    pub url: String,
    pub host: String,
    pub seed_nid: String,
    pub seed_address: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryConfig {
    binding: RegistryBinding,
    loopback: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    version: u32,
    url: String,
    seed_nid: String,
    seed_address: String,
}

impl RegistryConfig {
    #[must_use]
    pub fn production() -> Self {
        Self {
            binding: RegistryBinding {
                url: PRODUCTION_URL.to_owned(),
                host: PRODUCTION_HOST.to_owned(),
                seed_nid: PRODUCTION_SEED_NID.to_owned(),
                seed_address: PRODUCTION_SEED_ADDRESS.to_owned(),
            },
            loopback: false,
        }
    }

    /// Validate an endpoint and its seed identity and address.
    ///
    /// # Errors
    ///
    /// Returns `invalid-input` when the URL, node ID or seed address is invalid.
    pub fn new(url: &str, seed_nid: &str, seed_address: &str) -> Result<Self, Error> {
        let (url, host, loopback) = parse_url(url).ok_or_else(|| {
            invalid("Registry url must be https://<host>/…/registry/v1 without credentials, query, fragment or trailing slash; http is allowed only for http://127.0.0.1.")
        })?;
        if !canonical_nid(seed_nid) {
            return Err(invalid(
                "Registry seed_nid must be a canonical z6Mk… node ID.",
            ));
        }
        if !valid_seed_address(seed_nid, seed_address) {
            return Err(invalid(
                "Registry seed_address must be host:port with a DNS name or IP address and a nonzero port.",
            ));
        }
        Ok(Self {
            binding: RegistryBinding {
                url,
                host,
                seed_nid: seed_nid.to_owned(),
                seed_address: seed_address.to_owned(),
            },
            loopback,
        })
    }

    /// A recorded binding is valid only if validating its values reproduces it.
    #[must_use]
    pub fn from_binding(binding: &RegistryBinding) -> Option<Self> {
        let config = Self::new(&binding.url, &binding.seed_nid, &binding.seed_address).ok()?;
        (config.binding == *binding).then_some(config)
    }

    /// Read and validate an override configuration file.
    ///
    /// # Errors
    ///
    /// Returns `invalid-input` for a relative path, non-file, oversized or malformed
    /// configuration, unknown fields or unsupported version; `missing-prerequisite`
    /// when the file cannot be inspected or read. Passes through endpoint validation
    /// errors (`invalid-input`).
    pub fn from_path(path: &Path) -> Result<Self, Error> {
        if !path.is_absolute() {
            return Err(invalid(&format!(
                "{CONFIG_ENV} must name an absolute file."
            )));
        }
        let metadata = fs::symlink_metadata(path).map_err(|error| {
            Error::new(
                ErrorCode::MissingPrerequisite,
                format!("Registry configuration is unavailable: {error}."),
            )
        })?;
        if !metadata.is_file() {
            return Err(invalid("Registry configuration must be an ordinary file."));
        }
        let mut bytes = Vec::new();
        fs::File::open(path)
            .and_then(|file| {
                file.take(MAX_CONFIG_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)
            })
            .map_err(|error| {
                Error::new(
                    ErrorCode::MissingPrerequisite,
                    format!("Registry configuration cannot be read: {error}."),
                )
            })?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(invalid("Registry configuration exceeds 16 KiB."));
        }
        let file: ConfigFile = serde_json::from_slice(&bytes).map_err(|_| {
            invalid("Registry configuration is malformed or contains unknown or duplicate fields.")
        })?;
        if file.version != 1 {
            return Err(invalid(
                "Registry configuration has an unsupported version.",
            ));
        }
        Self::new(&file.url, &file.seed_nid, &file.seed_address)
    }

    #[must_use]
    pub fn binding(&self) -> &RegistryBinding {
        &self.binding
    }
    #[must_use]
    pub fn url(&self) -> &str {
        &self.binding.url
    }
    /// The URL of a registry API path, such as
    /// [`registry_api::challenges_path`]: the configured URL's origin and any
    /// path before `/registry/v1`, then `path`.
    #[must_use]
    pub fn endpoint(&self, path: &str) -> String {
        let base = self
            .binding
            .url
            .strip_suffix(registry_api::PREFIX)
            .unwrap_or(&self.binding.url);
        format!("{base}{path}")
    }
    #[must_use]
    pub fn host(&self) -> &str {
        &self.binding.host
    }
    #[must_use]
    pub fn seed_nid(&self) -> &str {
        &self.binding.seed_nid
    }
    #[must_use]
    pub fn seed_address(&self) -> &str {
        &self.binding.seed_address
    }
    /// True only for the `http://127.0.0.1` development override.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        self.loopback
    }
}

/// Resolve the configuration one invocation uses.
///
/// # Errors
///
/// Returns `invalid-input` when the retired configuration variable is set. Passes
/// through `RegistryConfig::from_path` errors (`invalid-input`,
/// `missing-prerequisite`) when a file override is selected.
pub fn effective(
    inline: Option<&RegistryConfig>,
    path: Option<&Path>,
    retired: bool,
) -> Result<RegistryConfig, Error> {
    if retired {
        return Err(invalid(&format!(
            "{RETIRED_CONFIG_ENV} belongs to the retired development seed service and is no longer read. Unset it; to use a development registry, set {CONFIG_ENV} instead."
        )));
    }
    if let Some(config) = inline {
        return Ok(config.clone());
    }
    match path {
        Some(path) => RegistryConfig::from_path(path),
        None => Ok(RegistryConfig::production()),
    }
}

/// Parse a positive timeout with an ms, s, m or h suffix.
///
/// # Errors
///
/// Returns `invalid-input` for missing or unsupported suffixes, non-digit values,
/// zero, overflow or a duration beyond the monotonic clock range.
pub fn parse_timeout(value: &str) -> Result<Duration, Error> {
    let (digits, multiplier) = if let Some(value) = value.strip_suffix("ms") {
        (value, 1u64)
    } else if let Some(value) = value.strip_suffix('s') {
        (value, 1_000)
    } else if let Some(value) = value.strip_suffix('m') {
        (value, 60_000)
    } else if let Some(value) = value.strip_suffix('h') {
        (value, 3_600_000)
    } else {
        return Err(invalid_duration());
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_duration());
    }
    let amount = digits.parse::<u64>().map_err(|_| invalid_duration())?;
    let millis = amount
        .checked_mul(multiplier)
        .ok_or_else(invalid_duration)?;
    let duration = Duration::from_millis(millis);
    if std::time::Instant::now().checked_add(duration).is_none() || duration.is_zero() {
        return Err(invalid_duration());
    }
    Ok(duration)
}

fn invalid_duration() -> Error {
    Error::new(
        ErrorCode::InvalidInput,
        "Timeout must be a positive unsigned duration with one suffix: ms, s, m or h.",
    )
}

fn parse_url(value: &str) -> Option<(String, String, bool)> {
    let url = reqwest::Url::parse(value).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with(registry_api::PREFIX)
    {
        return None;
    }
    let host = url.host_str()?.to_owned();
    if host.starts_with('[') || !valid_host(&host) {
        return None;
    }
    let loopback = match url.scheme() {
        "https" => false,
        "http" if host == "127.0.0.1" && literal_http_loopback_host(value) => true,
        _ => return None,
    };
    Some((url.as_str().to_owned(), host, loopback))
}

fn literal_http_loopback_host(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return false;
    }
    let Some((authority, _)) = rest.split_once('/') else {
        return false;
    };
    authority == "127.0.0.1" || authority.starts_with("127.0.0.1:")
}

/// The registry's own `Host` rule (`registry_core::Host`, in `crates/registry-core/src/model.rs`).
fn valid_host(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.is_ascii()
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                && label
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && label
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
        })
}

fn canonical_nid(value: &str) -> bool {
    ::radicle::identity::Did::from_str(&format!("did:key:{value}"))
        .is_ok_and(|did| did.to_string() == format!("did:key:{value}"))
}

fn valid_seed_address(nid: &str, address: &str) -> bool {
    let Some((host, port)) = address.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && port.parse::<u16>().is_ok_and(|port| port != 0)
        && serde_json::from_value::<::radicle::node::config::ConnectAddress>(
            serde_json::Value::String(format!("{nid}@{address}")),
        )
        .is_ok()
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorCode::InvalidInput, message)
}
