//! `cargo xtask check-seed`: reads, without changing anything, that what
//! answers at a seed's public origin is a registry serving this client's
//! contract and a node whose repositories can be fetched. It issues one
//! challenge, which expires unused, and creates no registration.

use std::ffi::OsString;
use std::io::Read as _;
use std::os::unix::fs::DirBuilderExt as _;
use std::process::{Command, ExitCode};
use std::time::Duration;

use registry_api::{CONTRACT, ChallengeReply, DISCOVERY_PATH, Discovery, Status};
use serde_json::{Value, json};

use crate::check_versions::{release_tag, workspace};
use crate::git::Git;
use crate::inputs::Package;
use crate::tags;
use crate::versions::{Form, Version};

pub(crate) const DEFAULT_URL: &str = "https://seed.weforge.build";
pub(crate) const DEFAULT_RID: &str = "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr";
/// Where the observatory's stats document is published: the public site,
/// not the seed's origin.
pub(crate) const DEFAULT_STATS: &str = "https://weforge.build/stats.json";
/// Status reads and clones before a mismatch counts: a repository can
/// advance between the two.
const ROUNDS: usize = 3;
/// Where the seed's tags are fetched to,
/// `refs/remotes/xtask-check-seed/tags/`: a name no remote of the clone is
/// likely to have, since the fetch replaces and prunes what is there.
const SEED: &str = "xtask-check-seed";
/// The most of a reply's body that is read. Every document the check reads
/// is far smaller.
const BODY_LIMIT: u64 = 1 << 20;
const USAGE: &str = "usage: cargo xtask check-seed [--url ORIGIN] [--rid RID] [--stats URL] \
     [--expect registry-X.Y.Z]";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) url: String,
    pub(crate) rid: String,
    /// The full URL of the published stats document.
    pub(crate) stats: String,
    /// The release tag the deployment must run, `registry-X.Y.Z`.
    pub(crate) expect: Option<String>,
}

/// The release a deployment must run: its tag, version and commit.
pub(crate) struct Expected {
    pub(crate) tag: String,
    pub(crate) version: String,
    pub(crate) commit: String,
}

/// What `check-seed` reads from a seed and the public site beside it.
pub(crate) trait Seed {
    /// The status and body of `method` on `path` under the origin.
    fn request(&mut self, method: &str, path: &str) -> Result<(u16, Vec<u8>), String>;
    /// The status and body of `GET` on `url`, which need not be under the
    /// origin.
    fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), String>;
    /// The branch and commit a shallow clone of the repository checks out.
    fn clone_head(&mut self) -> Result<(String, String), String>;
}

struct Step {
    name: &'static str,
    ok: bool,
    detail: String,
}

fn step(name: &'static str, ok: bool, detail: impl Into<String>) -> Step {
    Step {
        name,
        ok,
        detail: detail.into(),
    }
}

/// Every step against `seed`, as the summary `check-seed` prints.
pub(crate) fn run(seed: &mut dyn Seed, options: &Options, expected: Option<&Expected>) -> Value {
    let mut steps = Vec::new();
    let discovery = discovery_step(seed, expected, &mut steps);
    steps.push(challenge_step(seed));
    let (repository, clone) = repository_steps(seed, &options.rid);
    steps.extend([repository, clone]);
    steps.push(stats_step(seed, &options.stats));
    json!({
        "ok": steps.iter().all(|step| step.ok),
        "url": options.url,
        "rid": options.rid,
        "stats": options.stats,
        "discovery": discovery,
        "steps": steps
            .iter()
            .map(|step| json!({"name": step.name, "ok": step.ok, "detail": step.detail}))
            .collect::<Vec<_>>(),
    })
}

/// `GET /registry`: a discovery document serving this client's contract
/// and, when one is expected, naming that release. Returns the document
/// as served, unknown members included, or null.
fn discovery_step(
    seed: &mut dyn Seed,
    expected: Option<&Expected>,
    steps: &mut Vec<Step>,
) -> Value {
    let (status, body) = match seed.request("GET", DISCOVERY_PATH) {
        Ok(reply) => reply,
        Err(error) => {
            steps.push(step("discovery", false, error));
            return Value::Null;
        }
    };
    let parsed = (status == 200)
        .then(|| serde_json::from_slice::<Discovery>(&body).ok())
        .flatten();
    let Some(found) = parsed else {
        steps.push(step(
            "discovery",
            false,
            format!("GET {DISCOVERY_PATH} answered {status} without a discovery document"),
        ));
        return Value::Null;
    };
    let document = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let commit = found.commit.as_deref().unwrap_or("no commit");
    let running = format!("registry {} ({commit})", found.version);
    if !found.serves(CONTRACT) {
        steps.push(step(
            "discovery",
            false,
            format!(
                "{running} serves {}, not {CONTRACT}",
                found.contracts.join(", ")
            ),
        ));
    } else if let Some(expected) = expected.filter(|expected| {
        found.version != expected.version || found.commit.as_deref() != Some(&expected.commit)
    }) {
        steps.push(step(
            "discovery",
            false,
            format!(
                "{running} answers, not {} ({})",
                expected.tag, expected.commit
            ),
        ));
    } else {
        steps.push(step(
            "discovery",
            true,
            format!("{running} serves {CONTRACT}"),
        ));
    }
    document
}

/// `POST /registry/v1/challenges`: a challenge, which expires unused.
fn challenge_step(seed: &mut dyn Seed) -> Step {
    match seed.request("POST", &registry_api::challenges_path()) {
        Ok((201, body)) => match serde_json::from_slice::<ChallengeReply>(&body) {
            Ok(reply) if reply.expires_in > 0 => step(
                "challenge",
                true,
                format!("a challenge for {} seconds", reply.expires_in),
            ),
            _ => step("challenge", false, "201 without a challenge"),
        },
        Ok((status, _)) => step("challenge", false, format!("answered {status}, not 201")),
        Err(error) => step("challenge", false, error),
    }
}

/// The repository's status, and a clone whose head a delegate's default
/// branch has. A repository can advance between the two reads, so a
/// mismatch reads the status again, then clones again, for [`ROUNDS`].
fn repository_steps(seed: &mut dyn Seed, rid: &str) -> (Step, Step) {
    let skipped = || step("clone", false, "not attempted");
    let Some(repository) = registry_api::canonical_rid(rid) else {
        return (
            step(
                "repository",
                false,
                format!("{rid} is not a canonical rad:z… ID"),
            ),
            skipped(),
        );
    };
    let path = registry_api::repository_path(&repository);
    let registered = || step("repository", true, format!("{rid} is registered"));
    let reached = |(branch, commit): &(String, String)| {
        step(
            "clone",
            true,
            format!("{branch} is at {commit}, as a delegate's is"),
        )
    };
    let mut cloned: Option<(String, String)> = None;
    for round in 1..=ROUNDS {
        let status = match seed.request("GET", &path) {
            Ok((200, body)) => match serde_json::from_slice::<Status>(&body) {
                Ok(status) => status,
                Err(_) => return (step("repository", false, "200 without a status"), skipped()),
            },
            Ok((status, _)) => {
                return (
                    step("repository", false, format!("answered {status}, not 200")),
                    skipped(),
                );
            }
            Err(error) => return (step("repository", false, error), skipped()),
        };
        if !status.registered {
            return (
                step("repository", false, format!("{rid} is not registered")),
                skipped(),
            );
        }
        let held = |(branch, commit): &(String, String)| {
            status.delegates.iter().any(|delegate| {
                delegate.branches.get(&format!("refs/heads/{branch}")) == Some(commit)
            })
        };
        if let Some(found) = cloned.as_ref().filter(|found| held(found)) {
            return (registered(), reached(found));
        }
        match seed.clone_head() {
            Err(error) => return (registered(), step("clone", false, error)),
            Ok(found) if held(&found) => return (registered(), reached(&found)),
            Ok((branch, commit)) if round == ROUNDS => {
                return (
                    registered(),
                    step(
                        "clone",
                        false,
                        format!(
                            "the clone's {branch} is at {commit}, which no delegate's {branch} \
                             has, after {ROUNDS} rounds"
                        ),
                    ),
                );
            }
            Ok(found) => cloned = Some(found),
        }
    }
    unreachable!("the last round returns")
}

/// `GET` the stats document at `url`: a document the observatory contract
/// describes, read by the observatory's own reader.
fn stats_step(seed: &mut dyn Seed, url: &str) -> Step {
    match seed.get(url) {
        Err(error) => step("stats", false, error),
        Ok((200, body)) => match observatory::stats::read(&body) {
            Ok(published) => step(
                "stats",
                true,
                format!(
                    "version 1, generated at {}",
                    published
                        .generated_at
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_else(|_| published.generated_at.to_string())
                ),
            ),
            Err(error) => step("stats", false, format!("{url}: {error}")),
        },
        Ok((status, _)) => step(
            "stats",
            false,
            format!("GET {url} answered {status}, not 200"),
        ),
    }
}

/// The options: `--url`, `--rid`, `--stats` and `--expect`, each at most
/// once.
fn parse(arguments: impl Iterator<Item = OsString>) -> Result<Options, String> {
    let (mut url, mut rid, mut stats, mut expect) = (None, None, None, None);
    let mut arguments = arguments.map(|argument| argument.to_string_lossy().into_owned());
    while let Some(argument) = arguments.next() {
        let slot = match argument.as_str() {
            "--url" if url.is_none() => &mut url,
            "--rid" if rid.is_none() => &mut rid,
            "--stats" if stats.is_none() => &mut stats,
            "--expect" if expect.is_none() => &mut expect,
            _ => return Err(format!("unexpected argument {argument}; {USAGE}")),
        };
        *slot = Some(
            arguments
                .next()
                .ok_or_else(|| format!("{argument} needs a value; {USAGE}"))?,
        );
    }
    let url = url
        .unwrap_or_else(|| DEFAULT_URL.to_owned())
        .trim_end_matches('/')
        .to_owned();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!("--url must be an http or https origin; {USAGE}"));
    }
    let stats = stats.unwrap_or_else(|| DEFAULT_STATS.to_owned());
    if !stats.starts_with("https://") && !stats.starts_with("http://") {
        return Err(format!("--stats must be an http or https URL; {USAGE}"));
    }
    if let Some(tag) = &expect {
        let release = tag
            .strip_prefix("registry-")
            .and_then(Version::parse)
            .is_some_and(|version| version.form == Form::Release);
        if !release {
            return Err(format!(
                "--expect names a full release of the registry, registry-X.Y.Z; {USAGE}"
            ));
        }
    }
    Ok(Options {
        url,
        rid: rid.unwrap_or_else(|| DEFAULT_RID.to_owned()),
        stats,
        expect,
    })
}

/// The public HTTPS path a Git client clones `rid` from at `origin`.
fn clone_url(origin: &str, rid: &str) -> String {
    format!("{origin}/{}.git", rid.strip_prefix("rad:").unwrap_or(rid))
}

/// The seed at its public origin, over HTTPS and Git, and the stats
/// document wherever it is published.
struct Public {
    http: reqwest::blocking::Client,
    url: String,
    clone_url: String,
}

impl Public {
    /// The status and body of `method` on `url`.
    fn send(&self, method: &str, url: &str) -> Result<(u16, Vec<u8>), String> {
        let request = if method == "POST" {
            self.http.post(url)
        } else {
            self.http.get(url)
        };
        let response = request
            .send()
            .map_err(|error| format!("{method} {url} failed: {error}"))?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response
            .take(BODY_LIMIT + 1)
            .read_to_end(&mut body)
            .map_err(|error| format!("{method} {url} failed: {error}"))?;
        if body.len() as u64 > BODY_LIMIT {
            return Err(format!(
                "{method} {url} answered more than {BODY_LIMIT} bytes"
            ));
        }
        Ok((status, body))
    }
}

impl Seed for Public {
    fn request(&mut self, method: &str, path: &str) -> Result<(u16, Vec<u8>), String> {
        self.send(method, &format!("{}{path}", self.url))
    }

    fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), String> {
        self.send("GET", url)
    }

    fn clone_head(&mut self) -> Result<(String, String), String> {
        // A directory of this process's own, which no other user can plant
        // or enter, holding the clone.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let private = std::env::temp_dir().join(format!(
            "xtask-check-seed-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&private)
            .map_err(|error| format!("cannot create {}: {error}", private.display()))?;
        let directory = private.join("clone");
        let url = &self.clone_url;
        let output = super::command_output(
            Command::new("git")
                .args(["clone", "--quiet", "--depth", "1", "--no-tags", url])
                .arg(&directory)
                .env("GIT_TERMINAL_PROMPT", "0"),
            Duration::from_mins(5),
        );
        let result = output.and_then(|output| {
            if !output.status.success() {
                return Err(format!(
                    "git clone {url} failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            let git = Git::new(&directory);
            Ok((
                git.text(&["symbolic-ref", "--short", "HEAD"])?,
                git.text(&["rev-parse", "HEAD"])?,
            ))
        });
        let _ = std::fs::remove_dir_all(&private);
        result
    }
}

/// The release `tag` of `package` names, resolved as `check-versions` and
/// `tag` resolve one, from the tags fetched from `source`, the seed's clone
/// URL, into `refs/remotes/xtask-check-seed/tags/`: no disagreement between the local
/// and the fetched tag, annotated, and on a commit whose manifest carries
/// that version. The seed must have it: a tag only this clone has is
/// refused, and so is any tag of a seed whose tags cannot be read.
fn expected(git: &Git, package: &Package, tag: &str, source: &str) -> Result<Expected, String> {
    let version = tag
        .strip_prefix(&format!("{}-", package.name))
        .and_then(Version::parse)
        .ok_or_else(|| format!("{tag} is not a release tag of {}", package.name))?;
    tags::fetch(git, source, SEED)?;
    let found = release_tag(git, Some(SEED), package, version)?;
    let fetched = format!("refs/remotes/{SEED}/tags/{}", found.name);
    if !git.test(&["rev-parse", "--verify", "--quiet", &fetched])? {
        return Err(format!(
            "the seed does not have the tag {}, which only this clone has; push it before \
             checking a deployment against it",
            found.name
        ));
    }
    Ok(Expected {
        tag: found.name,
        version: version.to_string(),
        commit: found.commit,
    })
}

pub(crate) fn check(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let prepared = parse(arguments).and_then(|options| {
        let clone_url = clone_url(&options.url, &options.rid);
        let expected = match &options.expect {
            Some(tag) => {
                let (root, packages) = workspace()?;
                let registry = packages
                    .into_iter()
                    .find(|package| package.name == "registry")
                    .ok_or_else(|| "the workspace has no registry package".to_owned())?;
                Some(expected(&Git::new(&root), &registry, tag, &clone_url)?)
            }
            None => None,
        };
        let http = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("weforge-check-seed/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|error| format!("cannot prepare the HTTPS client: {error}"))?;
        Ok((options, expected, http, clone_url))
    });
    let (options, expected, http, clone_url) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("seed check failed: {error}");
            return ExitCode::from(2);
        }
    };
    let mut seed = Public {
        http,
        url: options.url.clone(),
        clone_url,
    };
    let summary = run(&mut seed, &options, expected.as_ref());
    println!("{summary}");
    if summary["ok"] == true {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::VecDeque;

    use registry::testing::{Site, serve};
    use serde_json::Value;

    use super::{Expected, Options, Seed, parse, run};

    const NID: &str = "z6MkiTDW6PdrfSXBWtaCfC6aPt7FrmW1xv8GtYRqGbZ83TWj";

    /// The registry on loopback, with stand-ins for the clone and for the
    /// stats document at `stats_url`, which the registry does not serve,
    /// and, when set, for the discovery document.
    struct Loopback {
        http: reqwest::blocking::Client,
        origin: String,
        discovery: Option<(u16, String)>,
        stats_url: String,
        stats: (u16, String),
        heads: VecDeque<Result<(String, String), String>>,
        clones: usize,
    }

    impl Seed for Loopback {
        fn request(&mut self, method: &str, path: &str) -> Result<(u16, Vec<u8>), String> {
            let scripted = match path {
                "/registry" => self.discovery.clone(),
                _ => None,
            };
            if let Some((status, body)) = scripted {
                return Ok((status, body.into_bytes()));
            }
            let url = format!("{}{path}", self.origin);
            let request = if method == "POST" {
                self.http.post(url)
            } else {
                self.http.get(url)
            };
            let response = request.send().map_err(|error| error.to_string())?;
            let status = response.status().as_u16();
            Ok((
                status,
                response
                    .bytes()
                    .map_err(|error| error.to_string())?
                    .to_vec(),
            ))
        }
        fn get(&mut self, url: &str) -> Result<(u16, Vec<u8>), String> {
            if url != self.stats_url {
                return Err(format!("no stand-in for {url}"));
            }
            let (status, body) = self.stats.clone();
            Ok((status, body.into_bytes()))
        }
        fn clone_head(&mut self) -> Result<(String, String), String> {
            self.clones += 1;
            self.heads
                .pop_front()
                .unwrap_or_else(|| Err("no clone scripted".to_owned()))
        }
    }

    struct Fixture {
        site: Site,
        seed: Loopback,
        rid: String,
        /// The commit the delegate's `main` has in the status.
        head: String,
    }

    const STATS: &str = r#"{"version":1,"generatedAt":"2026-10-11T08:05:00Z","stats":{"identities":1,"repositories":1,"issues":0,"commits":1,"patches":0,"releases":0}}"#;

    /// A registered repository whose clone reaches `heads` in turn.
    fn fixture(heads: impl FnOnce(&str) -> Vec<Result<(String, String), String>>) -> Fixture {
        let site = Site::new();
        let rid = site.public_repository(NID);
        let registry = registry_core::Registry::open_existing(&site.ledger).unwrap();
        registry
            .add(
                &registry_core::parse_rid(&rid).unwrap(),
                &registry_core::parse_nid(NID).unwrap(),
                &seed_radicle::CancellationToken::new(),
            )
            .unwrap();
        site.settle(&rid);
        let origin = format!("http://{}", serve(&site, "127.0.0.1"));
        let http = reqwest::blocking::Client::new();
        let status: Value = serde_json::from_slice(
            &http
                .get(format!("{origin}/registry/v1/repositories/{rid}"))
                .send()
                .unwrap()
                .bytes()
                .unwrap(),
        )
        .unwrap();
        let head = status["delegates"][0]["branches"]["refs/heads/main"]
            .as_str()
            .unwrap()
            .to_owned();
        let seed = Loopback {
            http,
            stats_url: format!("{origin}/stats.json"),
            origin,
            discovery: None,
            stats: (200, STATS.to_owned()),
            heads: heads(&head).into(),
            clones: 0,
        };
        Fixture {
            site,
            seed,
            rid,
            head,
        }
    }

    /// Clones that check out `main` at each of `commits` in turn.
    fn main_at(commits: &[&str]) -> Vec<Result<(String, String), String>> {
        commits
            .iter()
            .map(|commit| Ok(("main".to_owned(), (*commit).to_owned())))
            .collect()
    }

    fn summary(fixture: &mut Fixture, expected: Option<&Expected>) -> Value {
        let options = Options {
            url: fixture.seed.origin.clone(),
            rid: fixture.rid.clone(),
            stats: fixture.seed.stats_url.clone(),
            expect: None,
        };
        run(&mut fixture.seed, &options, expected)
    }

    /// The step `name`'s outcome and detail.
    fn outcome(summary: &Value, name: &str) -> (bool, String) {
        let step = summary["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["name"] == name)
            .unwrap();
        (
            step["ok"].as_bool().unwrap(),
            step["detail"].as_str().unwrap().to_owned(),
        )
    }

    #[test]
    fn a_serving_seed_passes_every_step_and_reports_its_discovery_document() {
        let mut fixture = fixture(|head| main_at(&[head]));
        let summary = summary(&mut fixture, None);
        assert_eq!(summary["ok"], true, "{summary}");
        assert_eq!(summary["stats"], fixture.seed.stats_url.as_str());
        assert_eq!(
            outcome(&summary, "stats").1,
            "version 1, generated at 2026-10-11T08:05:00Z"
        );
        assert_eq!(
            summary["discovery"]["contracts"],
            serde_json::json!(["weforge-registry-v1"])
        );
        let names: Vec<&str> = summary["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| step["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["discovery", "challenge", "repository", "clone", "stats"]
        );
        assert_eq!(fixture.seed.clones, 1);
    }

    #[test]
    fn a_seed_without_this_clients_contract_fails() {
        let mut fixture = fixture(|head| main_at(&[head]));
        fixture.seed.discovery = Some((
            200,
            r#"{"service":"registry","version":"0.1.0","commit":null,"contracts":["weforge-registry-v2"]}"#
                .to_owned(),
        ));
        let summary = summary(&mut fixture, None);
        assert_eq!(summary["ok"], false);
        let (ok, detail) = outcome(&summary, "discovery");
        assert!(!ok && detail.contains("weforge-registry-v2"), "{detail}");
        fixture.seed.discovery = Some((404, String::new()));
        assert!(!outcome(&summary_again(&mut fixture), "discovery").0);
    }

    fn summary_again(fixture: &mut Fixture) -> Value {
        fixture.seed.heads.extend(main_at(&[&fixture.head]));
        summary(fixture, None)
    }

    /// The seed's discovery document is scripted, so the release it names
    /// is known in every build, stamped or not.
    #[test]
    fn the_expected_release_must_be_the_one_answering() {
        let mut fixture = fixture(|head| main_at(&[head, head, head]));
        let commit = "1".repeat(40);
        let answering = |commit: &str| {
            Some((
                200,
                format!(
                    r#"{{"service":"registry","version":"0.1.0","commit":"{commit}","contracts":["weforge-registry-v1"]}}"#
                ),
            ))
        };
        let release = |version: &str, commit: &str| Expected {
            tag: format!("registry-{version}"),
            version: version.to_owned(),
            commit: commit.to_owned(),
        };
        fixture.seed.discovery = answering(&commit);
        let (ok, detail) = outcome(
            &summary(&mut fixture, Some(&release("0.1.0", &commit))),
            "discovery",
        );
        assert!(ok, "{detail}");
        let (ok, detail) = outcome(
            &summary(&mut fixture, Some(&release("9.9.9", &"0".repeat(40)))),
            "discovery",
        );
        assert!(!ok && detail.contains("registry-9.9.9"), "{detail}");
        // The release's commit with uncommitted changes is not the release.
        fixture.seed.discovery = answering(&format!("{commit}-dirty"));
        let (ok, detail) = outcome(
            &summary(&mut fixture, Some(&release("0.1.0", &commit))),
            "discovery",
        );
        assert!(!ok && detail.contains("registry-0.1.0"), "{detail}");
    }

    #[test]
    fn an_unregistered_repository_fails() {
        let mut fixture = fixture(|head| main_at(&[head]));
        fixture.rid = fixture
            .site
            .public_repository("z6MkrLMdcAhB15W2gjP2KYUrqJjr3VmP3HvpZPw3WcZxUr4t");
        let summary = summary(&mut fixture, None);
        let (ok, detail) = outcome(&summary, "repository");
        assert!(!ok && detail.contains("is not registered"), "{detail}");
        assert_eq!(fixture.seed.clones, 0);
    }

    #[test]
    fn a_failed_clone_fails() {
        let mut fixture = fixture(|_| vec![Err("git clone failed: 500".to_owned())]);
        let (ok, detail) = outcome(&summary(&mut fixture, None), "clone");
        assert!(!ok && detail.contains("500"), "{detail}");
    }

    #[test]
    fn a_missing_or_malformed_stats_file_fails() {
        for stats in [
            (404, String::new()),
            (
                200,
                r#"{"version":1,"generatedAt":"xxxxxxxxxxTxxxxxxxxZ","stats":{}}"#.to_owned(),
            ),
            (200, STATS.replace(r#","releases":0"#, "")),
            (
                200,
                STATS.replace("2026-10-11T08:05:00Z", "2026-10-11T08:05:00+02:00"),
            ),
        ] {
            let mut fixture = fixture(|head| main_at(&[head]));
            fixture.seed.stats = stats.clone();
            assert!(
                !outcome(&summary(&mut fixture, None), "stats").0,
                "{stats:?}"
            );
        }
    }

    /// `--expect` resolves its tag as `check-versions` and `tag` do, from
    /// the tags fetched from the seed. The temporary repository's bare
    /// remote stands in for the seed's clone URL.
    #[test]
    fn an_expected_release_resolves_only_as_a_valid_release_tag() {
        let repo = crate::testing::Repo::new();
        let unreleased = repo.workspace();
        repo.set_version("crates/app", "0.1.0");
        let release = repo.commit("release app 0.1.0");
        repo.push_main();
        let app = crate::inputs::Package {
            name: "app".to_owned(),
            dir: "crates/app".to_owned(),
            inputs: vec!["crates/app".to_owned(), "crates/lib".to_owned()],
            siblings: Vec::new(),
        };
        let seed = repo.remote.to_str().unwrap().to_owned();
        let resolve = || super::expected(&repo.handle(), &app, "app-0.1.0", &seed);
        assert!(
            resolve()
                .err()
                .unwrap()
                .contains("there is no tag app-0.1.0")
        );
        repo.lightweight_tag("app-0.1.0", &release);
        assert!(resolve().err().unwrap().contains("is a lightweight tag"));
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &unreleased);
        assert!(
            resolve()
                .err()
                .unwrap()
                .contains("says 0.1.0-dev, not 0.1.0")
        );
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        repo.tag("app-0.1.0", &release);
        assert_eq!(
            resolve().err().unwrap(),
            "the seed does not have the tag app-0.1.0, which only this clone has; push it \
             before checking a deployment against it"
        );
        repo.push_tag("app-0.1.0");
        let found = resolve().unwrap();
        assert_eq!(
            (found.version.as_str(), found.commit.as_str()),
            ("0.1.0", release.as_str())
        );
        // The seed's tag alone is enough.
        repo.git(&["tag", "--delete", "app-0.1.0"]);
        assert_eq!(resolve().unwrap().commit, release);
        repo.tag("app-0.1.0", &unreleased);
        assert!(resolve().err().unwrap().contains("one of them is wrong"));
        std::fs::remove_dir_all(&repo.remote).unwrap();
        let error = resolve().err().unwrap();
        assert!(
            error.starts_with(&format!("cannot read the tags of {seed}")),
            "{error}"
        );
    }

    #[test]
    fn a_repository_that_advances_between_status_and_clone_passes_after_reconciling() {
        let mut fixture = fixture(|head| main_at(&[&"f".repeat(40), head]));
        let summary = summary(&mut fixture, None);
        assert!(outcome(&summary, "clone").0, "{summary}");
        assert_eq!(fixture.seed.clones, 2);
    }

    #[test]
    fn a_mismatch_through_every_round_fails() {
        let other = "f".repeat(40);
        let mut fixture = fixture(|_| main_at(&[&other, &other, &other]));
        let (ok, detail) = outcome(&summary(&mut fixture, None), "clone");
        assert!(!ok && detail.contains("after 3 rounds"), "{detail}");
        assert_eq!(fixture.seed.clones, 3);
    }

    #[test]
    fn options_default_to_the_production_seed() {
        let parsed = |arguments: &[&str]| parse(arguments.iter().map(Into::into));
        assert_eq!(
            parsed(&[]).unwrap(),
            Options {
                url: "https://seed.weforge.build".to_owned(),
                rid: "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr".to_owned(),
                stats: "https://weforge.build/stats.json".to_owned(),
                expect: None,
            }
        );
        assert_eq!(
            parsed(&[
                "--url",
                "https://seed.example/",
                "--stats",
                "https://site.example/stats.json",
                "--expect",
                "registry-0.1.0"
            ])
            .unwrap(),
            Options {
                url: "https://seed.example".to_owned(),
                rid: "rad:zyT4ocmuv2yx1aT2B9CQVwtVoFzr".to_owned(),
                stats: "https://site.example/stats.json".to_owned(),
                expect: Some("registry-0.1.0".to_owned()),
            }
        );
        for refused in [
            &["--expect", "registry-0.1.0-dev.1"][..],
            &["--expect", "observatory-0.1.0"],
            &["--url", "seed.example"],
            &["--stats", "stats.json"],
            &[
                "--stats",
                "https://a.example/stats.json",
                "--stats",
                "https://b.example/stats.json",
            ],
            &["--rid"],
            &["--rid", "a", "--rid", "b"],
        ] {
            assert!(parsed(refused).is_err(), "{refused:?}");
        }
    }
}
