//! Release versions: the grammar every versioned package's version follows,
//! the packages that have one, and the checks that need no Git. Each
//! manifest is held to the grammar, each changelog to its manifest, and each
//! requirement on a published library to that library's version.
//! docs/release.md's Versions section states the rules.

use std::cmp::Ordering;
use std::fmt;

/// The packages that have a release version and a `CHANGELOG.md`. Every
/// other workspace package is never released and keeps `publish = false`.
pub(crate) const VERSIONED: [&str; 6] = [
    "weforge-conventions",
    "weforge-registry-api",
    "weforge-status-api",
    "weforge",
    "registry",
    "observatory",
];

/// The three forms of a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Form {
    /// `X.Y.Z-dev`: work toward `X.Y.Z`, never tagged.
    Unreleased,
    /// `X.Y.Z-dev.N`: development release N of `X.Y.Z`.
    Development(u64),
    /// `X.Y.Z`.
    Release,
}

/// A version in the grammar `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-dev.N`, ordered
/// as `SemVer` orders those forms: `0.2.0-dev < 0.2.0-dev.1 < 0.2.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Version {
    pub(crate) major: u64,
    pub(crate) minor: u64,
    pub(crate) patch: u64,
    pub(crate) form: Form,
}

impl Version {
    /// `text` read by the grammar, or `None`. Numbers have no leading
    /// zeros, and N is above 0.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (base, suffix) = match text.split_once('-') {
            Some((base, suffix)) => (base, Some(suffix)),
            None => (text, None),
        };
        let mut numbers = base.split('.').map(number);
        let (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) = (
            numbers.next(),
            numbers.next(),
            numbers.next(),
            numbers.next(),
        ) else {
            return None;
        };
        let form = match suffix {
            None => Form::Release,
            Some("dev") => Form::Unreleased,
            Some(suffix) => {
                Form::Development(number(suffix.strip_prefix("dev.")?).filter(|n| *n > 0)?)
            }
        };
        Some(Self {
            major,
            minor,
            patch,
            form,
        })
    }

    /// `X.Y.Z` of this version.
    pub(crate) fn base(self) -> Self {
        Self {
            form: Form::Release,
            ..self
        }
    }

    /// Whether it is a released form, `X.Y.Z-dev.N` or `X.Y.Z`.
    pub(crate) fn is_released(self) -> bool {
        self.form != Form::Unreleased
    }

    /// What to set after a change to a package released at this version.
    /// A release moves to the next patch's `-dev`, or the next minor's for a
    /// change that breaks the package's contract (the next major's from
    /// 1.0). A development release returns to its base's `-dev`.
    pub(crate) fn raise_advice(self) -> String {
        let unreleased = |major, minor, patch| Self {
            major,
            minor,
            patch,
            form: Form::Unreleased,
        };
        if self.form != Form::Release {
            return format!(
                "set its version to {}",
                unreleased(self.major, self.minor, self.patch)
            );
        }
        let compatible = unreleased(self.major, self.minor, self.patch + 1);
        let breaking = if self.major == 0 {
            unreleased(0, self.minor + 1, 0)
        } else {
            unreleased(self.major + 1, 0, 0)
        };
        format!("set its version to {compatible}, or {breaking} if the change breaks its contract")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch, rank(self.form)).cmp(&(
            other.major,
            other.minor,
            other.patch,
            rank(other.form),
        ))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)?;
        match self.form {
            Form::Unreleased => formatter.write_str("-dev"),
            Form::Development(n) => write!(formatter, "-dev.{n}"),
            Form::Release => Ok(()),
        }
    }
}

/// The `version` string of a manifest's `[package]` table, read as TOML;
/// `None` for a manifest that does not parse or a version it inherits.
pub(crate) fn manifest_version(manifest: &str) -> Option<String> {
    let manifest: toml::Table = toml::from_str(manifest).ok()?;
    manifest
        .get("package")?
        .get("version")?
        .as_str()
        .map(str::to_owned)
}

/// A number of the grammar: digits, without a leading zero unless it is 0.
fn number(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    (digits && (text == "0" || !text.starts_with('0')))
        .then(|| text.parse().ok())
        .flatten()
}

/// A form's place among versions with one base: a release above every
/// development release, so that two versions compare equal only when they
/// are.
fn rank(form: Form) -> (bool, u64) {
    match form {
        Form::Unreleased => (false, 0),
        Form::Development(n) => (false, n),
        Form::Release => (true, 0),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};

    use super::{Form, VERSIONED, Version, manifest_version};

    /// Where a changelog departs from the package's `version`.
    fn changelog_defects(name: &str, version: Version, changelog: &str) -> Vec<String> {
        let base = version.base();
        let mut lines = changelog
            .lines()
            .skip_while(|line| !line.starts_with("## "));
        let Some(heading) = lines.next() else {
            return vec![format!(
                "{name}'s CHANGELOG.md has no `## ` heading; its top one is `## {base}`"
            )];
        };
        let mut defects = Vec::new();
        if heading != format!("## {base}") {
            defects.push(format!(
                "{name}'s CHANGELOG.md begins with `{heading}`, not `## {base}`, \
                 the version {version} without its suffix"
            ));
        }
        let first = lines.find(|line| !line.trim().is_empty()).unwrap_or("");
        let (agrees, expected) = if version.form == Form::Release {
            (starts_with_date(first), "the release date, YYYY-MM-DD")
        } else {
            (
                first.starts_with("Not yet released."),
                "\"Not yet released.\"",
            )
        };
        if !agrees {
            defects.push(format!(
                "{name}'s CHANGELOG.md entry for {base} begins {first:?}, not with \
                 {expected}, as {version} needs"
            ));
        }
        defects
    }

    /// Where the workspace, as `cargo metadata --no-deps` describes it,
    /// departs from the version rules. The changelogs are read beside the
    /// manifests.
    fn workspace_defects(metadata: &Value) -> Vec<String> {
        let Some(packages) = metadata["packages"].as_array() else {
            return vec!["cargo metadata lists no packages".to_owned()];
        };
        let mut defects = publication_defects(packages);
        for package in packages {
            let name = package["name"].as_str().unwrap_or_default();
            if !VERSIONED.contains(&name) {
                continue;
            }
            let version = package["version"].as_str().unwrap_or_default();
            let changelog = directory(package)
                .and_then(|directory| std::fs::read_to_string(directory.join("CHANGELOG.md")).ok());
            defects.extend(package_defects(name, version, changelog.as_deref()));
        }
        defects.extend(requirement_defects(packages));
        defects
    }

    /// Whether `line` begins with a date `YYYY-MM-DD` that is not part of a
    /// longer word.
    fn starts_with_date(line: &str) -> bool {
        let bytes = line.as_bytes();
        let shaped = bytes.len() >= 10
            && bytes[..10].iter().enumerate().all(|(index, byte)| {
                if index == 4 || index == 7 {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
            && bytes
                .get(10)
                .is_none_or(|byte| !byte.is_ascii_alphanumeric());
        shaped
            && line[5..7]
                .parse::<u8>()
                .is_ok_and(|month| (1..=12).contains(&month))
            && line[8..10]
                .parse::<u8>()
                .is_ok_and(|day| (1..=31).contains(&day))
    }

    /// The directory of a package's manifest.
    fn directory(package: &Value) -> Option<&Path> {
        Path::new(package["manifest_path"].as_str()?).parent()
    }

    /// What is wrong with one versioned package: its version off the
    /// grammar, its changelog missing, or a changelog that disagrees with the
    /// version.
    fn package_defects(name: &str, version: &str, changelog: Option<&str>) -> Vec<String> {
        let Some(parsed) = Version::parse(version) else {
            return vec![format!(
                "{name}'s version {version} is not X.Y.Z, X.Y.Z-dev or X.Y.Z-dev.N \
                 (docs/release.md#versions)"
            )];
        };
        match changelog {
            Some(changelog) => changelog_defects(name, parsed, changelog),
            None => vec![format!("{name} has no CHANGELOG.md beside its manifest")],
        }
    }

    /// Every workspace package is in [`VERSIONED`] or `publish = false` and
    /// absent from it, and every name in it is a workspace package.
    fn publication_defects(packages: &[Value]) -> Vec<String> {
        let mut defects = Vec::new();
        for package in packages {
            let name = package["name"].as_str().unwrap_or_default();
            let unpublished = package["publish"].as_array().is_some_and(Vec::is_empty);
            if !VERSIONED.contains(&name) && !unpublished {
                defects.push(format!(
                    "{name} is neither in VERSIONED in xtask/src/versions.rs nor `publish = false`"
                ));
            }
        }
        for name in VERSIONED {
            if !packages.iter().any(|package| package["name"] == name) {
                defects.push(format!(
                    "VERSIONED names {name}, which is not a workspace package"
                ));
            }
        }
        defects
    }

    /// A requirement on a published package, wherever it is written, is
    /// exactly that package's version, as the root manifest's
    /// `[workspace.dependencies]` gives it to every member.
    fn requirement_defects(packages: &[Value]) -> Vec<String> {
        let mut defects = Vec::new();
        for library in packages
            .iter()
            .filter(|package| package["publish"].is_null())
        {
            let name = library["name"].as_str().unwrap_or_default();
            let version = library["version"].as_str().unwrap_or_default();
            let Some(library_directory) = directory(library) else {
                continue;
            };
            for dependent in packages {
                for dependency in dependent["dependencies"].as_array().into_iter().flatten() {
                    let on_library = dependency["path"]
                        .as_str()
                        .is_some_and(|path| Path::new(path) == library_directory);
                    let required = dependency["req"].as_str().unwrap_or_default();
                    if on_library && required != format!("^{version}") {
                        defects.push(format!(
                            "{} requires {name} {required}; the requirement in Cargo.toml's \
                             [workspace.dependencies] is exactly {version}",
                            dependent["name"].as_str().unwrap_or_default()
                        ));
                    }
                }
            }
        }
        defects
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn the_grammar_reads_three_forms_and_nothing_else() {
        for (text, form) in [
            ("0.1.0", Form::Release),
            ("0.2.0-dev", Form::Unreleased),
            ("0.2.0-dev.1", Form::Development(1)),
            ("10.20.30-dev.12", Form::Development(12)),
        ] {
            let parsed = version(text);
            assert_eq!(parsed.form, form, "{text}");
            assert_eq!(parsed.to_string(), text);
        }
        for refused in [
            "",
            "0.1",
            "0.1.0.0",
            "v0.1.0",
            "01.1.0",
            "0.01.0",
            "0.1.0-",
            "0.1.0-alpha",
            "0.1.0-rc.1",
            "0.1.0-dev.",
            "0.1.0-dev.0",
            "0.1.0-dev.01",
            "0.1.0-dev.1.2",
            "0.1.0-dev-dev",
            "0.1.0+build",
            "0.1.0-dev+build",
        ] {
            assert_eq!(Version::parse(refused), None, "{refused}");
        }
    }

    #[test]
    fn versions_sort_in_the_order_they_are_cut() {
        let ordered = [
            "0.1.0",
            "0.1.1-dev",
            "0.2.0-dev",
            "0.2.0-dev.1",
            "0.2.0-dev.2",
            "0.2.0-dev.10",
            "0.2.0-dev.18446744073709551615",
            "0.2.0",
            "1.0.0-dev",
        ];
        for pair in ordered.windows(2) {
            assert!(
                version(pair[0]) < version(pair[1]),
                "{} < {}",
                pair[0],
                pair[1]
            );
        }
        assert_eq!(version("0.2.0-dev.3").base(), version("0.2.0"));
        assert!(version("0.2.0-dev.3").is_released());
        assert!(!version("0.2.0-dev").is_released());
    }

    #[test]
    fn a_changed_release_is_raised_to_the_next_development_line() {
        assert_eq!(
            version("0.1.0").raise_advice(),
            "set its version to 0.1.1-dev, or 0.2.0-dev if the change breaks its contract"
        );
        assert_eq!(
            version("1.4.2").raise_advice(),
            "set its version to 1.4.3-dev, or 2.0.0-dev if the change breaks its contract"
        );
        assert_eq!(
            version("0.2.0-dev.1").raise_advice(),
            "set its version to 0.2.0-dev"
        );
    }

    #[test]
    fn the_package_version_is_read_from_the_package_table_only() {
        let manifest = "[package]\nname = \"registry\"\nversion = \"0.1.0-dev\"\n\n\
                        [dependencies]\nfoo = { version = \"1\" }\n";
        assert_eq!(manifest_version(manifest).as_deref(), Some("0.1.0-dev"));
        for written in [
            "[package]\n\"version\"\t=\t'0.1.0-dev' # the next release\n",
            "package.version = \"0.1.0-dev\"\n",
            "package = { name = \"registry\", version = \"0.1.0-dev\" }\n",
        ] {
            assert_eq!(
                manifest_version(written).as_deref(),
                Some("0.1.0-dev"),
                "{written}"
            );
        }
        assert_eq!(
            manifest_version("[package]\nversion.workspace = true\n"),
            None
        );
        assert_eq!(manifest_version("[dependencies]\nversion = \"1\"\n"), None);
        assert_eq!(manifest_version("[package\nversion = \"1\"\n"), None);
    }

    #[test]
    fn a_changelog_agrees_with_its_manifest() {
        let unreleased = "# Changelog\n\nIntro.\n\n## 0.2.0\n\nNot yet released.\n\n- A.\n";
        assert!(changelog_defects("registry", version("0.2.0-dev"), unreleased).is_empty());
        assert!(changelog_defects("registry", version("0.2.0-dev.3"), unreleased).is_empty());
        let released = "# Changelog\n\n## 0.2.0\n\n2026-10-12. Speaks v1.\n";
        assert!(changelog_defects("registry", version("0.2.0"), released).is_empty());

        assert_eq!(
            changelog_defects("registry", version("0.2.0"), unreleased),
            [
                "registry's CHANGELOG.md entry for 0.2.0 begins \"Not yet released.\", \
              not with the release date, YYYY-MM-DD, as 0.2.0 needs"
            ]
        );
        assert_eq!(
            changelog_defects("registry", version("0.2.0-dev"), released),
            [
                "registry's CHANGELOG.md entry for 0.2.0 begins \"2026-10-12. Speaks v1.\", \
              not with \"Not yet released.\", as 0.2.0-dev needs"
            ]
        );
        assert_eq!(
            changelog_defects("registry", version("0.3.0-dev"), unreleased),
            [
                "registry's CHANGELOG.md begins with `## 0.2.0`, not `## 0.3.0`, \
              the version 0.3.0-dev without its suffix"
            ]
        );
        assert_eq!(
            changelog_defects("registry", version("0.2.0"), "# Changelog\n"),
            ["registry's CHANGELOG.md has no `## ` heading; its top one is `## 0.2.0`"]
        );
        for date in ["2026-13-01", "2026-10-32", "2026-1-01", "20261012"] {
            let text = format!("## 0.2.0\n\n{date}\n");
            assert_eq!(
                changelog_defects("registry", version("0.2.0"), &text).len(),
                1,
                "{date}"
            );
        }
    }

    #[test]
    fn a_package_off_the_grammar_or_without_a_changelog_is_named() {
        assert_eq!(
            package_defects("registry", "0.1.0-rc.1", Some("## 0.1.0\n")),
            [
                "registry's version 0.1.0-rc.1 is not X.Y.Z, X.Y.Z-dev or X.Y.Z-dev.N \
              (docs/release.md#versions)"
            ]
        );
        assert_eq!(
            package_defects("registry", "0.1.0-dev", None),
            ["registry has no CHANGELOG.md beside its manifest"]
        );
    }

    #[test]
    fn a_requirement_on_a_published_library_is_exactly_its_version() {
        let packages = [
            json!({"name": "weforge-conventions", "version": "0.1.0-dev", "publish": null,
                   "manifest_path": "/w/crates/conventions/Cargo.toml", "dependencies": []}),
            json!({"name": "registry", "version": "0.1.0-dev", "publish": [],
                   "manifest_path": "/w/crates/registry/Cargo.toml",
                   "dependencies": [{"name": "weforge-conventions", "req": "^0.1.0",
                                     "path": "/w/crates/conventions"}]}),
        ];
        assert_eq!(
            requirement_defects(&packages),
            [
                "registry requires weforge-conventions ^0.1.0; the requirement in \
              Cargo.toml's [workspace.dependencies] is exactly 0.1.0-dev"
            ]
        );
        let mut exact = packages.clone();
        exact[1]["dependencies"][0]["req"] = json!("^0.1.0-dev");
        assert!(requirement_defects(&exact).is_empty());
    }

    #[test]
    fn every_package_is_versioned_or_unpublished() {
        let packages = [
            json!({"name": "registry", "publish": []}),
            json!({"name": "registry-core", "publish": []}),
            json!({"name": "stray", "publish": null}),
        ];
        assert_eq!(
            publication_defects(&packages),
            [
                "stray is neither in VERSIONED in xtask/src/versions.rs nor `publish = false`",
                "VERSIONED names weforge-conventions, which is not a workspace package",
                "VERSIONED names weforge-registry-api, which is not a workspace package",
                "VERSIONED names weforge-status-api, which is not a workspace package",
                "VERSIONED names weforge, which is not a workspace package",
                "VERSIONED names observatory, which is not a workspace package",
            ]
        );
    }

    #[test]
    fn the_workspace_follows_the_version_rules() {
        let metadata =
            crate::publish::metadata(Path::new(env!("CARGO_MANIFEST_DIR")), true).unwrap();
        assert_eq!(workspace_defects(&metadata), Vec::<String>::new());
    }
}
