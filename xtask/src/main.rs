use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

mod check_seed;
mod check_versions;
mod git;
mod inputs;
mod macos;
mod native;
mod publish;
mod stamp;
mod tag;
mod tags;
#[cfg(test)]
mod testing;
mod versions;

const EXPECTED_RAD: &str = "rad 1.10.3 ";
const EXPECTED_NODE: &str = "radicle-node 1.10.3 ";
const EXPECTED_HTTPD: &str = "radicle-httpd 0.28.0 ";
const EXPECTED_RUSTC: &str = "rustc 1.98.0 ";
const INSTALLED_UNIT_DIR: &str = "/etc/systemd/system";
const INSTALLED_RAD: &str = "/opt/radicle/bin/rad";
/// The packages the seed's release build selects: the programs installed on
/// the seed, and nothing else. Cargo unifies features across one build, so
/// `cargo xtask check-versions` counts what this selection builds, and no
/// more, as each program's inputs.
const RELEASE_PACKAGES: [&str; 4] = ["-p", "registry", "-p", "observatory"];
/// The packages qualification tests: every member but the `weforge` client,
/// so the seed's programs, the code they use, and the suites and tools around
/// them. Qualification is a claim about the binaries installed on the seed;
/// the client has its own native suites and release.
const QUALIFIED_PACKAGES: [&str; 3] = ["--workspace", "--exclude", "weforge"];

#[derive(Debug, PartialEq, Eq)]
struct QualificationArguments {
    rad_bin: PathBuf,
    httpd_bin: PathBuf,
}

fn parse_arguments<I, S>(arguments: I) -> Result<QualificationArguments, String>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut arguments = arguments.into_iter().map(Into::into);
    if arguments.next().as_deref() != Some(std::ffi::OsStr::new("qualify")) {
        return Err(concat!(
            "usage: cargo xtask qualify --rad-bin PATH --httpd-bin PATH, ",
            "cargo xtask check-macos, cargo xtask check-publish [--build] [--offline], ",
            "cargo xtask check-seed [--url ORIGIN] [--rid RID] [--stats URL] [--expect registry-X.Y.Z], ",
            "cargo xtask check-versions [--main REF], ",
            "cargo xtask tag [--commit COMMIT] [--main REF], ",
            "or cargo xtask registry-native [TEST ARGUMENTS]"
        )
        .to_owned());
    }
    let mut rad_bin = None;
    let mut httpd_bin = None;
    while let Some(option) = arguments.next() {
        let value = arguments
            .next()
            .ok_or_else(|| format!("{} requires a path", option.to_string_lossy()))?;
        if option == "--rad-bin" && rad_bin.is_none() {
            rad_bin = Some(PathBuf::from(value));
        } else if option == "--httpd-bin" && httpd_bin.is_none() {
            httpd_bin = Some(PathBuf::from(value));
        } else {
            return Err(format!(
                "unknown or duplicate option: {}",
                option.to_string_lossy()
            ));
        }
    }
    Ok(QualificationArguments {
        rad_bin: rad_bin.ok_or_else(|| "--rad-bin is required".to_owned())?,
        httpd_bin: httpd_bin.ok_or_else(|| "--httpd-bin is required".to_owned())?,
    })
}

fn select_version_line(stdout: &str, stderr: &str, expected: &str) -> Result<String, String> {
    let matches: Vec<_> = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .filter(|line| line.starts_with(expected))
        .collect();
    if matches.len() != 1 {
        return Err(format!(
            "must report exactly one version line starting with {expected:?}; \
             stdout={stdout:?}, stderr={stderr:?}"
        ));
    }
    Ok(matches[0].to_owned())
}

fn unit_command(path: &Path) -> Result<Vec<String>, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("cannot read installed unit {}: {error}", path.display()))?;
    let entries: Vec<_> = contents
        .lines()
        .filter_map(|line| line.strip_prefix("ExecStart="))
        .collect();
    if entries.len() != 1 {
        return Err(format!(
            "installed unit {} must contain exactly one ExecStart",
            path.display()
        ));
    }
    parse_exec_start(entries[0])
        .map_err(|error| format!("cannot parse ExecStart in {}: {error}", path.display()))
}

/// The settings that make a unit part of a Radicle node: the `User=` and
/// `Group=` it runs as and the profile, `RAD_HOME`, it opens. A service that
/// shares them reads what the node writes, whatever modes the node gives its
/// files.
fn unit_service(path: &Path) -> Result<Value, String> {
    let contents = fs::read_to_string(path)
        .map_err(|error| format!("cannot read installed unit {}: {error}", path.display()))?;
    let single = |prefix: &str| -> Result<String, String> {
        let entries: Vec<_> = contents
            .lines()
            .filter_map(|line| line.strip_prefix(prefix))
            .collect();
        match entries.as_slice() {
            [value] => Ok((*value).to_owned()),
            _ => Err(format!(
                "installed unit {} must contain exactly one {prefix}",
                path.display()
            )),
        }
    };
    Ok(json!({
        "user": single("User=")?,
        "group": single("Group=")?,
        "rad_home": single("Environment=RAD_HOME=")?,
    }))
}

fn sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("cannot open {} for hashing: {error}", path.display()))?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0_u8; 65_536];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot hash {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn command_output(command: &mut Command, timeout: Duration) -> Result<Output, String> {
    let description = format!("{command:?}");
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run {description}: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("cannot capture stdout from {description}"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("cannot capture stderr from {description}"))?;
    let stdout_worker = thread::spawn(move || {
        let mut stdout = stdout;
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let stderr_worker = thread::spawn(move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).map(|_| bytes)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_worker.join();
                let _ = stderr_worker.join();
                return Err(format!(
                    "command timed out after {} seconds: {description}",
                    timeout.as_secs()
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_worker.join();
                let _ = stderr_worker.join();
                return Err(format!("cannot wait for {description}: {error}"));
            }
        }
    };
    let stdout = stdout_worker
        .join()
        .map_err(|_| format!("stdout reader panicked for {description}"))?
        .map_err(|error| format!("cannot read stdout from {description}: {error}"))?;
    let stderr = stderr_worker
        .join()
        .map_err(|_| format!("stderr reader panicked for {description}"))?
        .map_err(|error| format!("cannot read stderr from {description}: {error}"))?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn executable_path(path: &Path, label: &str) -> Result<PathBuf, String> {
    let metadata = fs::metadata(path).map_err(|error| {
        format!(
            "{label} binary is absent or unreadable at {}: {error}",
            path.display()
        )
    })?;
    if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
        return Err(format!(
            "{label} binary is absent or not executable: {}",
            path.display()
        ));
    }
    fs::canonicalize(path)
        .map_err(|error| format!("cannot resolve {label} binary {}: {error}", path.display()))
}

fn version_record(path: &Path, label: &str, expected: &str) -> Result<Value, String> {
    let path = executable_path(path, label)?;
    let output = command_output(
        Command::new(&path).arg("--version"),
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = if detail.trim().is_empty() {
            String::from_utf8_lossy(&output.stdout)
        } else {
            detail
        };
        return Err(format!(
            "cannot query {label} version from {}: {}",
            path.display(),
            detail.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let version = select_version_line(&stdout, &stderr, expected)
        .map_err(|error| format!("{label} {error}"))?;
    Ok(json!({"path": path, "version": version}))
}

fn first_version_line(program: &str) -> Result<String, String> {
    let output = command_output(
        Command::new(program).arg("--version"),
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Err(format!("{program} --version exited {}", output.status));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| format!("{program} --version returned no output"))
}

fn systemd_version() -> String {
    match command_output(
        Command::new("systemd-analyze").arg("--version"),
        Duration::from_secs(10),
    ) {
        Ok(output) if output.status.success() => String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .unwrap_or("unavailable (empty output)")
            .to_owned(),
        Ok(output) => format!("unavailable (exit {})", output.status),
        Err(error) => format!("unavailable ({error})"),
    }
}

fn operating_system() -> String {
    fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|contents| {
            contents.lines().find_map(|line| {
                line.strip_prefix("PRETTY_NAME=")
                    .map(|value| value.trim_matches('"').to_owned())
            })
        })
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn runner_evidence() -> Result<Value, String> {
    let rustc = first_version_line("rustc")?;
    if !rustc.starts_with(EXPECTED_RUSTC) {
        return Err(format!(
            "qualification requires Rust 1.98.0; rustc reported {rustc:?}"
        ));
    }
    Ok(json!({
        "os": operating_system(),
        "architecture": std::env::consts::ARCH,
        "systemd": systemd_version(),
        "rustc": rustc,
        "cargo": first_version_line("cargo")?,
    }))
}

fn successful_text(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command_output(command, Duration::from_secs(10))?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn tree_evidence(root: &Path) -> Result<Value, String> {
    let tree = successful_text(
        Command::new("git")
            .args(["rev-parse", "HEAD^{tree}"])
            .current_dir(root),
        "git tree lookup",
    )?;
    let status = successful_text(
        Command::new("git")
            .args(["status", "--porcelain=v1", "--untracked-files=all"])
            .current_dir(root),
        "git cleanliness check",
    )?;
    Ok(json!({"id": tree, "clean": status.is_empty()}))
}

fn release_directory(root: &Path) -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || root.join("target"),
        |value| {
            let path = PathBuf::from(value);
            if path.is_absolute() {
                path
            } else {
                root.join(path)
            }
        },
    );
    target.join("release")
}

/// The exit code for a child's `status`, so a command exits as Cargo did.
fn exit_code(status: ExitStatus) -> ExitCode {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

fn cargo() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

/// Build the release binaries from the checked-out tree, so the recorded
/// digests describe this tree rather than whatever an earlier build left.
fn build_release(root: &Path) -> Result<(), String> {
    let output = command_output(
        Command::new(cargo())
            .args(["build", "--locked", "--offline", "--release"])
            .args(RELEASE_PACKAGES)
            .current_dir(root),
        Duration::from_mins(60),
    )?;
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(format!("release build failed with {}", output.status));
    }
    Ok(())
}

fn release_binary(root: &Path, name: &str, label: &str) -> Result<Value, String> {
    let path = executable_path(&release_directory(root).join(name), label)?;
    Ok(json!({"sha256": sha256(&path)?, "path": path}))
}

fn input_evidence(arguments: &QualificationArguments, root: &Path) -> Result<Value, String> {
    Ok(json!({
        "radicle": version_record(&arguments.rad_bin, "qualification-input Radicle CLI", EXPECTED_RAD)?,
        "radicle_node": version_record(
            &arguments.rad_bin.with_file_name("radicle-node"),
            "qualification-input Radicle node sibling",
            EXPECTED_NODE,
        )?,
        "radicle_httpd": version_record(
            &arguments.httpd_bin,
            "qualification-input Radicle HTTPD",
            EXPECTED_HTTPD,
        )?,
        "registry": release_binary(root, "registry", "release-built registry")?,
        "observatory": release_binary(root, "observatory", "release-built observatory")?,
    }))
}

fn installed_evidence() -> Result<Value, String> {
    let unit_dir = Path::new(INSTALLED_UNIT_DIR);
    let node_unit = unit_dir.join("radicle-node.service");
    let httpd_unit = unit_dir.join("radicle-httpd.service");
    let node = unit_command(&node_unit)?;
    let httpd = unit_command(&httpd_unit)?;
    let node_service = unit_service(&node_unit)?;
    let httpd_service = unit_service(&httpd_unit)?;
    if httpd_service != node_service {
        return Err(format!(
            "installed HTTPD must run as part of the node, with its User=, Group= and RAD_HOME: \
             the node has {node_service}, HTTPD has {httpd_service}"
        ));
    }
    Ok(json!({
        "radicle": version_record(Path::new(INSTALLED_RAD), "installed Radicle CLI", EXPECTED_RAD)?,
        "radicle_node": version_record(Path::new(&node[0]), "installed Radicle node", EXPECTED_NODE)?,
        "radicle_httpd": version_record(Path::new(&httpd[0]), "installed Radicle HTTPD", EXPECTED_HTTPD)?,
        "node_service": node_service,
    }))
}

fn run_tests(
    arguments: &QualificationArguments,
    root: &Path,
) -> Result<(TestTotals, Output), String> {
    let mut command = Command::new(cargo());
    command
        .args(["test", "--locked", "--offline"])
        .args(QUALIFIED_PACKAGES)
        .args(["--", "--include-ignored"])
        .current_dir(root)
        .env("WEFORGE_RAD_BIN", &arguments.rad_bin)
        .env("WEFORGE_HTTPD_BIN", &arguments.httpd_bin);
    let output = command_output(&mut command, Duration::from_mins(30))?;
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let totals = parse_test_summaries(&combined)?;
    Ok((totals, output))
}

fn qualify(report: &mut Value) -> Result<(), String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or_else(|| "xtask manifest has no workspace parent".to_owned())?;
    report["versions"]["qualification_runner"] = runner_evidence()?;
    report["tree"] = tree_evidence(root)?;

    let arguments = parse_arguments(std::env::args_os().skip(1))?;
    if report["tree"]["clean"] != Value::Bool(true) {
        return Err("the qualification worktree is not clean".to_owned());
    }
    build_release(root)?;
    report["versions"]["qualification_inputs"] = input_evidence(&arguments, root)?;
    report["versions"]["installed_boundary"] = installed_evidence()?;

    let (totals, output) = run_tests(&arguments, root)?;
    report["tests"] = Value::from(totals.tests);
    report["skipped"] = Value::from(totals.ignored + totals.filtered);
    if !output.status.success() {
        return Err(format!("cargo test failed with {}", output.status));
    }
    totals.ensure_complete()?;
    let tree = tree_evidence(root)?;
    if tree["id"] != report["tree"]["id"] {
        return Err("HEAD moved to another tree during qualification".to_owned());
    }
    if tree["clean"] != Value::Bool(true) {
        return Err("the qualification worktree became dirty during testing".to_owned());
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct TestTotals {
    tests: u64,
    failed: u64,
    ignored: u64,
    filtered: u64,
    reported_failure: bool,
}

impl TestTotals {
    fn ensure_complete(&self) -> Result<(), String> {
        if self.reported_failure || self.failed != 0 || self.ignored != 0 || self.filtered != 0 {
            return Err(format!(
                "test run was incomplete: {} failed, {} ignored, {} filtered out",
                self.failed, self.ignored, self.filtered
            ));
        }
        Ok(())
    }
}

fn parse_exec_start(value: &str) -> Result<Vec<String>, String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut present = false;

    for character in value.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            present = true;
            continue;
        }
        if character == '\\' {
            escaped = true;
            present = true;
            continue;
        }
        if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            } else {
                current.push(character);
            }
            present = true;
            continue;
        }
        match character {
            '\'' | '"' => {
                quote = Some(character);
                present = true;
            }
            character if character.is_whitespace() => {
                if present {
                    arguments.push(std::mem::take(&mut current));
                    present = false;
                }
            }
            _ => {
                current.push(character);
                present = true;
            }
        }
    }
    if escaped || quote.is_some() {
        return Err("unterminated escape or quote in ExecStart".to_owned());
    }
    if present {
        arguments.push(current);
    }
    let Some(executable) = arguments.first() else {
        return Err("ExecStart is empty".to_owned());
    };
    if !Path::new(executable).is_absolute() {
        return Err("ExecStart does not use an absolute executable path".to_owned());
    }
    Ok(arguments)
}

fn summary_count(field: &str, suffix: &str) -> Result<u64, String> {
    field
        .strip_suffix(suffix)
        .ok_or_else(|| format!("malformed libtest field: {field}"))?
        .trim()
        .parse()
        .map_err(|error| format!("malformed libtest count in {field}: {error}"))
}

fn parse_test_summaries(output: &str) -> Result<TestTotals, String> {
    let mut totals = TestTotals {
        tests: 0,
        failed: 0,
        ignored: 0,
        filtered: 0,
        reported_failure: false,
    };
    let mut summaries = 0_u64;
    for line in output.lines() {
        let Some(rest) = line.strip_prefix("test result: ") else {
            continue;
        };
        summaries += 1;
        let (result, counts) = rest
            .split_once(". ")
            .ok_or_else(|| format!("malformed libtest summary: {line}"))?;
        match result {
            "ok" => {}
            "FAILED" => totals.reported_failure = true,
            _ => return Err(format!("malformed libtest result {result:?}: {line}")),
        }
        let fields: Vec<_> = counts.split(';').collect();
        if fields.len() < 5 {
            return Err(format!("malformed libtest summary: {line}"));
        }
        let passed = summary_count(fields[0], " passed")?;
        let failed = summary_count(fields[1], " failed")?;
        let ignored = summary_count(fields[2], " ignored")?;
        let measured = summary_count(fields[3], " measured")?;
        let filtered = summary_count(fields[4], " filtered out")?;
        totals.tests += passed + failed + ignored + measured;
        totals.failed += failed;
        totals.ignored += ignored;
        totals.filtered += filtered;
    }
    if summaries == 0 {
        return Err("cargo test produced no libtest summaries".to_owned());
    }
    Ok(totals)
}

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    match arguments.next().as_deref() {
        Some(command) if command == OsStr::new("check-macos") => return macos::check(arguments),
        Some(command) if command == OsStr::new("check-publish") => {
            return publish::check(arguments);
        }
        Some(command) if command == OsStr::new("check-seed") => {
            return check_seed::check(arguments);
        }
        Some(command) if command == OsStr::new("check-versions") => {
            return check_versions::check(arguments);
        }
        Some(command) if command == OsStr::new("tag") => return tag::tag(arguments),
        Some(command) if command == OsStr::new("registry-native") => {
            return native::registry(arguments);
        }
        _ => {}
    }
    let mut report = json!({
        "ok": false,
        "tests": 0,
        "skipped": 0,
        "tree": {"id": Value::Null, "clean": false},
        "versions": {
            "qualification_runner": {},
            "qualification_inputs": {},
            "installed_boundary": {},
        },
    });
    let succeeded = match qualify(&mut report) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("release qualification rejected: {error}");
            false
        }
    };
    report["ok"] = Value::Bool(succeeded);
    match serde_json::to_string(&report) {
        Ok(line) => println!("{line}"),
        Err(error) => {
            eprintln!("release qualification rejected: cannot serialize evidence: {error}");
            println!("{{\"ok\":false,\"tests\":0,\"skipped\":0}}");
            return ExitCode::FAILURE;
        }
    }
    if succeeded {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{
        QUALIFIED_PACKAGES, cargo, parse_arguments, parse_exec_start, parse_test_summaries,
        select_version_line, sha256, unit_command, unit_service,
    };
    use serde_json::json;

    #[test]
    fn qualification_selects_every_package_but_the_client() {
        let output = std::process::Command::new(cargo())
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let [workspace, exclude, excluded] = QUALIFIED_PACKAGES;
        assert_eq!((workspace, exclude), ("--workspace", "--exclude"));
        let mut qualified: Vec<&str> = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|package| package["name"].as_str().unwrap())
            .filter(|name| *name != excluded)
            .collect();
        qualified.sort_unstable();
        assert_eq!(
            qualified,
            [
                "observatory",
                "registry",
                "registry-core",
                "registry-testing",
                "seed-httpd",
                "seed-radicle",
                "test-fixture",
                "weforge-conventions",
                "weforge-registry-api",
                "xtask",
            ]
        );
    }

    #[test]
    fn unit_service_reads_one_user_group_and_profile() {
        let directory = std::env::temp_dir().join(format!("xtask-unit-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let unit = directory.join("radicle-httpd.service");
        fs::write(
            &unit,
            "[Service]\nUser=seed\nGroup=seed\nEnvironment=RAD_HOME=/var/lib/radicle\n\
             Environment=PATH=/usr/bin\n",
        )
        .unwrap();
        assert_eq!(
            unit_service(&unit).unwrap(),
            json!({"user": "seed", "group": "seed", "rad_home": "/var/lib/radicle"})
        );
        fs::write(&unit, "[Service]\nUser=seed\nGroup=seed\n").unwrap();
        assert!(unit_service(&unit).is_err());
        fs::write(
            &unit,
            "[Service]\nUser=seed\nUser=other\nGroup=seed\nEnvironment=RAD_HOME=/var/lib/radicle\n",
        )
        .unwrap();
        assert!(unit_service(&unit).is_err());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn exec_start_parser_preserves_quoted_arguments() {
        assert_eq!(
            parse_exec_start(
                "/opt/radicle-httpd/bin/radicle-httpd --listen \
                 \"127.0.0.1:8080\" --path '/srv/radicle example'"
            )
            .unwrap(),
            vec![
                "/opt/radicle-httpd/bin/radicle-httpd",
                "--listen",
                "127.0.0.1:8080",
                "--path",
                "/srv/radicle example",
            ]
        );
        assert!(parse_exec_start("relative --flag").is_err());
        assert!(parse_exec_start("/absolute 'unterminated").is_err());
    }

    #[test]
    fn libtest_parser_totals_all_harnesses_and_rejects_incomplete_runs() {
        let output = concat!(
            "test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
            "test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 3.00s\n",
        );
        let totals = parse_test_summaries(output).unwrap();
        assert_eq!(totals.tests, 8);
        assert_eq!(totals.failed, 0);
        assert_eq!(totals.ignored, 0);
        assert_eq!(totals.filtered, 0);

        assert!(parse_test_summaries("no harness summary here").is_err());
        assert!(parse_test_summaries(
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )
        .unwrap()
        .ensure_complete()
        .is_err());
        assert!(parse_test_summaries(
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out; finished in 0.00s\n"
        )
        .unwrap()
        .ensure_complete()
        .is_err());
        let failed = parse_test_summaries(
            "test result: FAILED. 1 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )
        .unwrap();
        assert_eq!(failed.tests, 3);
        assert!(failed.ensure_complete().is_err());
    }

    #[test]
    fn qualification_arguments_require_the_command_and_both_paths() {
        let arguments = parse_arguments([
            "qualify",
            "--rad-bin",
            "/opt/radicle/bin/rad",
            "--httpd-bin",
            "/opt/radicle-httpd/bin/radicle-httpd",
        ])
        .unwrap();
        assert_eq!(arguments.rad_bin, Path::new("/opt/radicle/bin/rad"));
        assert_eq!(
            arguments.httpd_bin,
            Path::new("/opt/radicle-httpd/bin/radicle-httpd")
        );
        assert!(parse_arguments(["qualify", "--rad-bin", "/tmp/rad"]).is_err());
        assert!(
            parse_arguments([
                "qualify",
                "--rad-bin",
                "/tmp/rad",
                "--httpd-bin",
                "/tmp/httpd",
                "--extra",
            ])
            .is_err()
        );
    }

    #[test]
    fn pinned_version_requires_exactly_one_matching_line() {
        assert_eq!(
            select_version_line("rad 1.10.3 abc\n", "", "rad 1.10.3 ").unwrap(),
            "rad 1.10.3 abc"
        );
        assert!(select_version_line("rad 1.10.2 old\n", "", "rad 1.10.3 ").is_err());
        assert!(
            select_version_line("rad 1.10.3 first\n", "rad 1.10.3 second\n", "rad 1.10.3 ")
                .is_err()
        );
    }

    #[test]
    fn installed_unit_requires_one_exec_start() {
        let path = temporary("unit");
        fs::write(
            &path,
            "[Service]\nExecStart=/usr/bin/example --name 'two words'\n",
        )
        .unwrap();
        assert_eq!(
            unit_command(&path).unwrap(),
            vec!["/usr/bin/example", "--name", "two words"]
        );
        fs::write(&path, "ExecStart=/usr/bin/one\nExecStart=/usr/bin/two\n").unwrap();
        assert!(unit_command(&path).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn sha256_records_file_bytes() {
        let path = temporary("hash");
        fs::write(&path, b"abc").unwrap();
        assert_eq!(
            sha256(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        fs::remove_file(path).unwrap();
    }

    fn temporary(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("xtask-{label}-{}", std::process::id()))
    }
}
