#![allow(clippy::unwrap_used)]

use std::{fs, os::unix::fs::symlink, time::Duration};
use weforge::registry::config::{
    self, DEFAULT_TIMEOUT, PRODUCTION_SEED_ADDRESS, PRODUCTION_SEED_NID, PRODUCTION_URL,
    RegistryBinding, RegistryConfig, effective, parse_timeout,
};

const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

#[test]
fn production_configuration_is_the_parsed_built_in_values() {
    use weforge::registry::config::{
        PRODUCTION_SEED_ADDRESS, PRODUCTION_SEED_NID, PRODUCTION_URL, RegistryConfig,
    };
    assert_eq!(
        RegistryConfig::new(PRODUCTION_URL, PRODUCTION_SEED_NID, PRODUCTION_SEED_ADDRESS).unwrap(),
        RegistryConfig::production()
    );
}

fn write(dir: &tempfile::TempDir, body: &str) -> std::path::PathBuf {
    let path = dir.path().join("registry.json");
    fs::write(&path, body).unwrap();
    path
}

#[test]
fn production_values_are_built_in_and_sign_for_the_url_host() {
    let production = RegistryConfig::production();
    assert_eq!(production.url(), PRODUCTION_URL);
    assert_eq!(production.url(), "https://seed.weforge.build/registry/v1");
    assert_eq!(production.host(), "seed.weforge.build");
    assert_eq!(production.seed_nid(), PRODUCTION_SEED_NID);
    assert_eq!(
        PRODUCTION_SEED_NID,
        "z6MkusZXALaFL46hkVKbJEXNV3VHz3yd2qNBdD6t6rt8RHo2"
    );
    assert_eq!(production.seed_address(), PRODUCTION_SEED_ADDRESS);
    assert_eq!(PRODUCTION_SEED_ADDRESS, "seed.weforge.build:8776");
    assert!(!production.is_loopback());
    assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(180));
}

#[test]
fn effective_configuration_prefers_inline_then_file_then_production() {
    let temp = tempfile::tempdir().unwrap();
    let path = write(
        &temp,
        &format!(
            r#"{{"version":1,"url":"http://127.0.0.1:40123/registry/v1","seed_nid":"{NID}","seed_address":"127.0.0.1:40777"}}"#
        ),
    );
    let from_file = effective(None, Some(&path), false).unwrap();
    assert_eq!(from_file.url(), "http://127.0.0.1:40123/registry/v1");
    assert_eq!(from_file.host(), "127.0.0.1");
    assert!(from_file.is_loopback());
    assert_eq!(
        from_file.binding(),
        &RegistryBinding {
            url: "http://127.0.0.1:40123/registry/v1".into(),
            host: "127.0.0.1".into(),
            seed_nid: NID.into(),
            seed_address: "127.0.0.1:40777".into(),
        }
    );
    let inline = RegistryConfig::new(
        "https://seed.example.com/registry/v1",
        NID,
        "seed.example.com:8776",
    )
    .unwrap();
    assert_eq!(
        effective(Some(&inline), Some(&path), false).unwrap(),
        inline
    );
    assert_eq!(
        effective(None, None, false).unwrap(),
        RegistryConfig::production()
    );
}

#[test]
fn the_retired_development_variable_is_refused_by_name() {
    let error = effective(None, None, true).unwrap_err();
    assert_eq!(error.code, "invalid-input");
    assert!(
        error.message.contains(config::RETIRED_CONFIG_ENV),
        "{}",
        error.message
    );
    assert!(
        error.message.contains(config::CONFIG_ENV),
        "{}",
        error.message
    );
}

#[test]
fn urls_follow_the_https_and_loopback_rules() {
    for accepted in [
        "https://seed.weforge.build/registry/v1",
        "https://SEED.Example.com/registry/v1",
        "https://seed.example.com:8443/prefix/registry/v1",
        "http://127.0.0.1:40123/registry/v1",
    ] {
        assert!(
            RegistryConfig::new(accepted, NID, "seed.example.com:8776").is_ok(),
            "{accepted}"
        );
    }
    assert_eq!(
        RegistryConfig::new("https://SEED.Example.com/registry/v1", NID, "a.b:1")
            .unwrap()
            .host(),
        "seed.example.com"
    );
    assert_eq!(
        RegistryConfig::new("https://seed.example.com:8443/registry/v1", NID, "a.b:1")
            .unwrap()
            .host(),
        "seed.example.com"
    );
    for refused in [
        "http://seed.weforge.build/registry/v1",
        "http://localhost:40123/registry/v1",
        "http://127.1:40123/registry/v1",
        "http://2130706433:40123/registry/v1",
        "http://0x7f.0.0.1:40123/registry/v1",
        "http://%31%32%37.0.0.1:40123/registry/v1",
        "http://[::1]:40123/registry/v1",
        "https://[::1]/registry/v1",
        "https://user:pass@seed.example.com/registry/v1",
        "https://seed.example.com/registry/v1/",
        "https://seed.example.com/registry/v2",
        "https://seed.example.com/registry/v1?x=1",
        "https://seed.example.com/registry/v1#f",
        "ftp://seed.example.com/registry/v1",
        "seed.example.com/registry/v1",
        "",
    ] {
        let error = RegistryConfig::new(refused, NID, "seed.example.com:8776").unwrap_err();
        assert_eq!(error.code, "invalid-input", "{refused}");
    }
}

#[test]
fn seed_node_values_are_canonical() {
    let url = "https://seed.example.com/registry/v1";
    assert!(RegistryConfig::new(url, NID, "seed.example.com:8776").is_ok());
    assert!(RegistryConfig::new(url, NID, "192.0.2.1:8776").is_ok());
    for (nid, address) in [
        (
            "did:key:z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj",
            "seed.example.com:8776",
        ),
        ("z6Mk", "seed.example.com:8776"),
        (NID, "seed.example.com"),
        (NID, "seed.example.com:0"),
        (NID, ":8776"),
        (NID, "seed.example.com:99999"),
    ] {
        assert_eq!(
            RegistryConfig::new(url, nid, address).unwrap_err().code,
            "invalid-input",
            "{nid} {address}"
        );
    }
}

#[test]
fn the_override_file_is_closed_bounded_and_ordinary() {
    let temp = tempfile::tempdir().unwrap();
    let good = format!(
        r#"{{"version":1,"url":"http://127.0.0.1:1/registry/v1","seed_nid":"{NID}","seed_address":"127.0.0.1:2"}}"#
    );
    assert!(RegistryConfig::from_path(&write(&temp, &good)).is_ok());
    for bad in [
        good.replace(r#""version":1,"#, r#""version":1,"version":1,"#),
        good.replace(r#""version":1"#, r#""version":2"#),
        good.replace(r#""version":1,"#, ""),
        good.replace(r#""version":1,"#, r#""version":1,"extra":true,"#),
        "not json".to_owned(),
        "x".repeat(16 * 1024 + 1),
    ] {
        let error = RegistryConfig::from_path(&write(&temp, &bad)).unwrap_err();
        assert_eq!(error.code, "invalid-input", "{bad:.80}");
    }
    let relative = RegistryConfig::from_path(std::path::Path::new("registry.json")).unwrap_err();
    assert_eq!(relative.code, "invalid-input");
    let missing = RegistryConfig::from_path(&temp.path().join("missing.json")).unwrap_err();
    assert_eq!(missing.code, "missing-prerequisite");
    let link = temp.path().join("link.json");
    symlink(write(&temp, &good), &link).unwrap();
    assert_eq!(
        RegistryConfig::from_path(&link).unwrap_err().code,
        "invalid-input"
    );
    assert_eq!(
        RegistryConfig::from_path(temp.path()).unwrap_err().code,
        "invalid-input"
    );
}

#[test]
fn a_binding_round_trips_only_when_it_is_what_validation_produces() {
    let config = RegistryConfig::new(
        "https://SEED.example.com/registry/v1",
        NID,
        "seed.example.com:8776",
    )
    .unwrap();
    assert_eq!(
        RegistryConfig::from_binding(config.binding()),
        Some(config.clone())
    );
    let mut wrong_host = config.binding().clone();
    wrong_host.host = "other.example.com".into();
    assert_eq!(RegistryConfig::from_binding(&wrong_host), None);
    let mut unnormalized = config.binding().clone();
    unnormalized.url = "https://SEED.example.com/registry/v1".into();
    assert_eq!(RegistryConfig::from_binding(&unnormalized), None);
}

#[test]
fn timeout_accepts_units_and_rejects_invalid_values() {
    assert_eq!(parse_timeout("180s").unwrap().as_secs(), 180);
    assert_eq!(parse_timeout("10m").unwrap().as_secs(), 600);
    assert_eq!(parse_timeout("1h").unwrap().as_secs(), 3600);
    assert_eq!(parse_timeout("250ms").unwrap().as_millis(), 250);
    for value in ["0s", "-1s", "1", "1.5s", "1d", "999999999999999999999h"] {
        assert_eq!(
            parse_timeout(value).unwrap_err().code,
            "invalid-input",
            "{value}"
        );
    }
}

#[test]
fn endpoints_keep_the_configured_origin_and_mount_point() {
    for (url, expected) in [
        (
            "https://seed.weforge.build/registry/v1",
            "https://seed.weforge.build/registry/v1/challenges",
        ),
        (
            "https://seed.example.com:8443/prefix/registry/v1",
            "https://seed.example.com:8443/prefix/registry/v1/challenges",
        ),
        (
            "http://127.0.0.1:40123/registry/v1",
            "http://127.0.0.1:40123/registry/v1/challenges",
        ),
    ] {
        let config = RegistryConfig::new(url, NID, "a.b:1").unwrap();
        assert_eq!(
            config.endpoint(&registry_api::challenges_path()),
            expected,
            "{url}"
        );
    }
}
