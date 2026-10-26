//! Release versions: the grammar the repository's version follows, where
//! the root manifest holds it, and the checks that need no Git. The version
//! is held to the grammar, every member to inheriting it unpublished, every
//! dependency on a member to a path without a version, and the changelog to
//! the version. docs/release.md's Versions section states the rules.

use std::cmp::Ordering;
use std::fmt;

/// The forms a version takes, as a message names them.
pub(crate) const GRAMMAR: &str = "X.Y.Z, X.Y.Z-dev or X.Y.Z-rc.N";

/// The repository's changelog, at its root: the top heading is the
/// version's base.
#[cfg(test)]
pub(crate) const CHANGELOG: &str = "CHANGELOG.md";

/// The three forms of a version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Form {
    /// `X.Y.Z-dev`: work toward `X.Y.Z`, never tagged.
    Unreleased,
    /// `X.Y.Z-rc.N`: release candidate N of `X.Y.Z`.
    Candidate(u64),
    /// `X.Y.Z`.
    Release,
}

/// A version in the grammar `X.Y.Z`, `X.Y.Z-dev` or `X.Y.Z-rc.N`, ordered
/// as `SemVer` orders those forms: `0.2.0-dev < 0.2.0-rc.1 < 0.2.0`.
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
                Form::Candidate(number(suffix.strip_prefix("rc.")?).filter(|n| *n > 0)?)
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

    /// Whether it is a released form, `X.Y.Z-rc.N` or `X.Y.Z`.
    pub(crate) fn is_released(self) -> bool {
        self.form != Form::Unreleased
    }

    /// What to set after a change to the repository released at this
    /// version. A release moves to the next patch's `-dev`, or the next
    /// minor's for a change that breaks a contract (the next major's from
    /// 1.0). A release candidate returns to its base's `-dev`.
    pub(crate) fn raise_advice(self) -> String {
        let unreleased = |major, minor, patch| Self {
            major,
            minor,
            patch,
            form: Form::Unreleased,
        };
        if self.form != Form::Release {
            return format!(
                "set the version to {}",
                unreleased(self.major, self.minor, self.patch)
            );
        }
        let compatible = unreleased(self.major, self.minor, self.patch + 1);
        let breaking = if self.major == 0 {
            unreleased(0, self.minor + 1, 0)
        } else {
            unreleased(self.major + 1, 0, 0)
        };
        format!("set the version to {compatible}, or {breaking} if the change breaks a contract")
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
            Form::Candidate(n) => write!(formatter, "-rc.{n}"),
            Form::Release => Ok(()),
        }
    }
}

/// The `version` string of the root manifest's `[workspace.package]`
/// table, read as TOML; `None` for a manifest that does not parse or has
/// none.
pub(crate) fn workspace_version(manifest: &str) -> Option<String> {
    let manifest: toml::Table = toml::from_str(manifest).ok()?;
    manifest
        .get("workspace")?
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
/// release candidate, so that two versions compare equal only when they
/// are.
fn rank(form: Form) -> (bool, u64) {
    match form {
        Form::Unreleased => (false, 0),
        Form::Candidate(n) => (false, n),
        Form::Release => (true, 0),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};

    use super::{CHANGELOG, Form, GRAMMAR, Version, workspace_version};

    /// The workspace version read by the grammar, or what is wrong with it.
    fn grammar_defect(text: &str) -> Result<Version, String> {
        Version::parse(text).ok_or_else(|| {
            format!(
                "Cargo.toml's [workspace.package] version {text} is not {GRAMMAR} \
                 (docs/release.md#versions)"
            )
        })
    }

    /// Where the changelog departs from the workspace's `version`.
    fn changelog_defects(version: Version, changelog: &str) -> Vec<String> {
        let base = version.base();
        let mut lines = changelog
            .lines()
            .skip_while(|line| !line.starts_with("## "));
        let Some(heading) = lines.next() else {
            return vec![format!(
                "{CHANGELOG} has no `## ` heading; its top one is `## {base}`"
            )];
        };
        let mut defects = Vec::new();
        if heading != format!("## {base}") {
            defects.push(format!(
                "{CHANGELOG} begins with `{heading}`, not `## {base}`, \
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
                "{CHANGELOG} entry for {base} begins {first:?}, not with \
                 {expected}, as {version} needs"
            ));
        }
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

    /// Every member, as `cargo metadata --no-deps` describes it, has the
    /// workspace's `version` and is unpublished.
    fn member_defects(version: &str, packages: &[Value]) -> Vec<String> {
        let mut defects = Vec::new();
        for package in packages {
            let name = package["name"].as_str().unwrap_or_default();
            let own = package["version"].as_str().unwrap_or_default();
            if own != version {
                defects.push(format!(
                    "{name}'s version is {own}, not the workspace's {version}; every member \
                     inherits it with `version.workspace = true`"
                ));
            }
            if !package["publish"].as_array().is_some_and(Vec::is_empty) {
                defects.push(format!(
                    "{name} is publishable; every member carries `publish.workspace = true`, \
                     and the workspace sets `publish = false`"
                ));
            }
        }
        defects
    }

    /// Every member's manifest inherits the version rather than writing the
    /// same one, so that a raise in the root manifest reaches it.
    fn inheritance_defects(packages: &[Value]) -> Vec<String> {
        let mut defects = Vec::new();
        for package in packages {
            let name = package["name"].as_str().unwrap_or_default();
            let path = package["manifest_path"].as_str().unwrap_or_default();
            let manifest = match std::fs::read_to_string(path) {
                Ok(text) => toml::from_str::<toml::Table>(&text)
                    .map_err(|error| format!("cannot read {path} as TOML: {error}")),
                Err(error) => Err(format!("cannot read {path}: {error}")),
            };
            let inherited = match manifest {
                Ok(manifest) => manifest
                    .get("package")
                    .and_then(|package| package.get("version"))
                    .and_then(toml::Value::as_table)
                    .is_some_and(|version| {
                        version.len() == 1
                            && version.get("workspace") == Some(&toml::Value::Boolean(true))
                    }),
                Err(defect) => {
                    defects.push(defect);
                    continue;
                }
            };
            if !inherited {
                defects.push(format!(
                    "{name}'s Cargo.toml writes its own version; every member carries \
                     `version.workspace = true`"
                ));
            }
        }
        defects
    }

    /// A dependency on a workspace member, wherever it is written, is a path
    /// dependency with no version requirement: nothing resolves it from a
    /// registry.
    fn requirement_defects(packages: &[Value]) -> Vec<String> {
        let mut defects = Vec::new();
        for dependent in packages {
            for dependency in dependent["dependencies"].as_array().into_iter().flatten() {
                let required = dependency["req"].as_str().unwrap_or_default();
                if dependency["path"].is_string() && required != "*" {
                    defects.push(format!(
                        "{} requires {} {required}; a dependency on a workspace member is a \
                         path dependency without a version",
                        dependent["name"].as_str().unwrap_or_default(),
                        dependency["name"].as_str().unwrap_or_default()
                    ));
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
            ("0.2.0-rc.1", Form::Candidate(1)),
            ("10.20.30-rc.12", Form::Candidate(12)),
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
            "0.1.0-dev.1",
            "0.1.0-rc.",
            "0.1.0-rc.0",
            "0.1.0-rc.01",
            "0.1.0-rc.1.2",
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
            "0.2.0-rc.1",
            "0.2.0-rc.2",
            "0.2.0-rc.10",
            "0.2.0-rc.18446744073709551615",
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
        assert_eq!(version("0.2.0-rc.3").base(), version("0.2.0"));
        assert!(version("0.2.0-rc.3").is_released());
        assert!(!version("0.2.0-dev").is_released());
    }

    #[test]
    fn a_changed_release_is_raised_to_the_next_development_line() {
        assert_eq!(
            version("0.1.0").raise_advice(),
            "set the version to 0.1.1-dev, or 0.2.0-dev if the change breaks a contract"
        );
        assert_eq!(
            version("1.4.2").raise_advice(),
            "set the version to 1.4.3-dev, or 2.0.0-dev if the change breaks a contract"
        );
        assert_eq!(
            version("0.2.0-rc.1").raise_advice(),
            "set the version to 0.2.0-dev"
        );
    }

    #[test]
    fn the_workspace_version_is_read_from_the_workspace_package_table_only() {
        let root =
            "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nversion = \"0.2.0-dev\"\n";
        assert_eq!(workspace_version(root).as_deref(), Some("0.2.0-dev"));
        assert_eq!(
            workspace_version("workspace.package.version = \"0.2.0-dev\"\n").as_deref(),
            Some("0.2.0-dev")
        );
        assert_eq!(
            workspace_version("[package]\nversion = \"0.2.0-dev\"\n"),
            None
        );
        assert_eq!(workspace_version("[workspace\n"), None);
    }

    #[test]
    fn every_member_inherits_the_version_and_is_unpublished() {
        let packages = [
            json!({"name": "app", "version": "0.2.0-dev", "publish": [],
                   "manifest_path": "/w/crates/app/Cargo.toml", "dependencies": []}),
            json!({"name": "lib", "version": "0.1.0", "publish": [],
                   "manifest_path": "/w/crates/lib/Cargo.toml", "dependencies": []}),
            json!({"name": "pub", "version": "0.2.0-dev", "publish": null,
                   "manifest_path": "/w/crates/pub/Cargo.toml", "dependencies": []}),
        ];
        assert_eq!(
            member_defects("0.2.0-dev", &packages),
            [
                "lib's version is 0.1.0, not the workspace's 0.2.0-dev; every member inherits \
                 it with `version.workspace = true`",
                "pub is publishable; every member carries `publish.workspace = true`, and the \
                 workspace sets `publish = false`",
            ]
        );
    }

    #[test]
    fn a_dependency_on_a_member_carries_no_version_requirement() {
        let packages = [
            json!({"name": "app", "dependencies": [
                {"name": "weforge-conventions", "req": "^0.1.0", "path": "/w/crates/conventions"},
            ]}),
            json!({"name": "other", "dependencies": [
                {"name": "weforge-conventions", "req": "*", "path": "/w/crates/conventions"},
                {"name": "serde", "req": "^1.0", "path": null},
            ]}),
        ];
        assert_eq!(
            requirement_defects(&packages),
            [
                "app requires weforge-conventions ^0.1.0; a dependency on a workspace member is \
                 a path dependency without a version"
            ]
        );
    }

    #[test]
    fn a_changelog_agrees_with_its_manifest() {
        let unreleased = "# Changelog\n\nIntro.\n\n## 0.2.0\n\nNot yet released.\n\n- A.\n";
        assert!(changelog_defects(version("0.2.0-dev"), unreleased).is_empty());
        assert!(changelog_defects(version("0.2.0-rc.3"), unreleased).is_empty());
        let released = "# Changelog\n\n## 0.2.0\n\n2026-10-12. Speaks v1.\n";
        assert!(changelog_defects(version("0.2.0"), released).is_empty());

        assert_eq!(
            changelog_defects(version("0.2.0"), unreleased),
            [
                "CHANGELOG.md entry for 0.2.0 begins \"Not yet released.\", \
              not with the release date, YYYY-MM-DD, as 0.2.0 needs"
            ]
        );
        assert_eq!(
            changelog_defects(version("0.2.0-dev"), released),
            [
                "CHANGELOG.md entry for 0.2.0 begins \"2026-10-12. Speaks v1.\", \
              not with \"Not yet released.\", as 0.2.0-dev needs"
            ]
        );
        assert_eq!(
            changelog_defects(version("0.3.0-dev"), unreleased),
            ["CHANGELOG.md begins with `## 0.2.0`, not `## 0.3.0`, \
              the version 0.3.0-dev without its suffix"]
        );
        assert_eq!(
            changelog_defects(version("0.2.0"), "# Changelog\n"),
            ["CHANGELOG.md has no `## ` heading; its top one is `## 0.2.0`"]
        );
        for date in ["2026-13-01", "2026-10-32", "2026-1-01", "20261012"] {
            let text = format!("## 0.2.0\n\n{date}\n");
            assert_eq!(
                changelog_defects(version("0.2.0"), &text).len(),
                1,
                "{date}"
            );
        }
    }

    #[test]
    fn a_version_off_the_grammar_is_named() {
        assert_eq!(
            grammar_defect("0.1.0-dev.1").unwrap_err(),
            "Cargo.toml's [workspace.package] version 0.1.0-dev.1 is not X.Y.Z, X.Y.Z-dev or \
             X.Y.Z-rc.N (docs/release.md#versions)"
        );
        assert_eq!(grammar_defect("0.2.0-rc.1").unwrap(), version("0.2.0-rc.1"));
    }

    #[test]
    fn the_workspace_follows_the_version_rules() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        let text = workspace_version(&manifest)
            .expect("the root Cargo.toml's [workspace.package] has a version");
        let mut defects = Vec::new();
        match grammar_defect(&text) {
            Ok(parsed) => {
                let changelog = std::fs::read_to_string(root.join(CHANGELOG)).unwrap();
                defects.extend(changelog_defects(parsed, &changelog));
            }
            Err(defect) => defects.push(defect),
        }
        let metadata = crate::metadata(root, true).unwrap();
        let packages = metadata["packages"].as_array().unwrap();
        defects.extend(member_defects(&text, packages));
        defects.extend(inheritance_defects(packages));
        defects.extend(requirement_defects(packages));
        assert_eq!(defects, Vec::<String>::new());
    }
}
