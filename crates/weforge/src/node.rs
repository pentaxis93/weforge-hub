use crate::{platform::Platform, process::Processes, radicle::SignerState, report::Error, state};
use conventions::Stop;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    time::Duration,
};

/// Parsed native control values used by the deadline-bound confirmation loop.
/// Constructing this touches the profile, policy/configuration and typed native
/// identifiers before the deadline; `connect_seed` performs only socket I/O
/// and bounded command exchange.
pub(crate) struct PreparedSeedConnection {
    socket: PathBuf,
    rid: ::radicle::identity::RepoId,
    creator: ::radicle::node::NodeId,
    nid: ::radicle::node::NodeId,
    address: ::radicle::node::config::ConnectAddress,
}

/// Validate policy and make the selected peer durable before the public seed
/// deadline begins.  This deliberately performs no socket operation: policy
/// store contention and a safe configuration write are local preparation, not
/// service confirmation work.
pub(crate) fn prepare_seed(
    profile: &Path,
    rid: &str,
    creator_nid: &str,
    nid: &str,
    address: &str,
    processes: &Processes,
) -> Result<PreparedSeedConnection, Error> {
    use ::radicle::{
        identity::RepoId,
        node::{
            NodeId,
            config::ConnectAddress,
            policy::{self, Policy},
        },
        profile::{Config, Home},
    };
    use std::str::FromStr;

    processes.check_cancelled()?;
    let home = Home::load(profile).map_err(|_| node_unavailable())?;
    let rid =
        RepoId::from_str(rid).map_err(|_| state::conflict("The repository's RID is invalid."))?;
    let creator = NodeId::from_str(creator_nid)
        .map_err(|_| state::conflict("The repository creator's NID is invalid."))?;
    let nid = NodeId::from_str(nid).map_err(|_| state::conflict("The seed's NID is invalid."))?;
    let configured = serde_json::from_value::<ConnectAddress>(serde_json::Value::String(format!(
        "{nid}@{address}"
    )))
    .map_err(|_| state::conflict("The seed's address is invalid."))?;
    let store = policy::store::Store::reader(home.node().join(::radicle::node::POLICIES_DB_FILE))
        .map_err(|_| {
        state::conflict(
            "The native policy store cannot be read; correct the problem and run the command again.",
        )
    })?;
    if matches!(
        store
            .seed_policy(&rid)
            .map_err(|_| state::conflict("Native seeding policy cannot be read."))?
            .map(|p| p.policy),
        Some(policy::SeedingPolicy::Block)
    ) || matches!(
        store
            .follow_policy(&nid)
            .map_err(|_| state::conflict("Native follow policy cannot be read."))?
            .map(|p| p.policy),
        Some(Policy::Block)
    ) {
        return Err(state::conflict(
            "The native seed or receiver policy blocks this repository. Inspect the policy with rad seed or rad follow, correct it and run the command again.",
        ));
    }

    // Config::load validates pinned native semantics. Mutate the raw value so
    // unknown/native future fields and their ordering are retained verbatim.
    let config_path = home.config();
    let before = fs::read(&config_path).map_err(|e| state::io_error(&e))?;
    let parsed = Config::load(&config_path).map_err(|_| {
        state::conflict(
            "The native node configuration is invalid; repair it and run the command again.",
        )
    })?;
    let existing = parsed.node.connect.iter().find(|peer| peer.id == nid);
    if let Some(peer) = existing {
        if peer != &configured {
            return Err(state::conflict(
                "The native node configuration has a different address for the selected seed; correct the address and run the command again.",
            ));
        }
    } else {
        let metadata = fs::metadata(&config_path).map_err(|e| state::io_error(&e))?;
        let mut raw: serde_json::Value = serde_json::from_slice(&before).map_err(|_| {
            state::conflict(
                "The native node configuration is invalid; repair it and run the command again.",
            )
        })?;
        let connect = raw.get_mut("node").and_then(serde_json::Value::as_object_mut)
            .and_then(|node| node.get_mut("connect"))
            .and_then(serde_json::Value::as_array_mut)
            .ok_or_else(|| state::conflict("The native node configuration has no valid connect list; repair it and run the command again."))?;
        connect.push(
            serde_json::to_value(&configured).map_err(|_| {
                state::conflict("Could not encode the selected native seed address.")
            })?,
        );
        let bytes = serde_json::to_vec_pretty(&raw)
            .map_err(|_| state::conflict("Could not encode native node configuration."))?;
        // The parsed value is only a snapshot. Do not turn a concurrent native
        // writer into an invisible lost update just because our replacement is
        // atomic; observe the latest complete file immediately before writing.
        processes.check_cancelled()?;
        ensure_config_snapshot(&config_path, &before)?;
        state::atomic_write(&config_path, &bytes)?;
        fs::set_permissions(&config_path, metadata.permissions())
            .map_err(|e| state::io_error(&e))?;
        let readback = Config::load(&config_path).map_err(|_| {
            state::conflict(
                "Native node configuration did not validate after adding the selected seed.",
            )
        })?;
        if !readback.node.connect.iter().any(|peer| peer == &configured) {
            return Err(state::conflict(
                "Native node configuration did not retain the selected seed.",
            ));
        }
    }

    processes.check_cancelled()?;
    Ok(PreparedSeedConnection {
        socket: home.socket_default(),
        rid,
        creator,
        nid,
        address: configured,
    })
}

fn ensure_config_snapshot(path: &Path, before: &[u8]) -> Result<(), Error> {
    if fs::read(path).map_err(|e| state::io_error(&e))? != before {
        return Err(state::conflict(
            "Native node configuration changed while preparing the selected seed; preserve the newer configuration and resume.",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{ensure_config_snapshot, start_artifact_daemon};
    use crate::process::Processes;
    use std::{
        collections::BTreeMap,
        time::{Duration, Instant},
    };

    #[test]
    fn config_snapshot_conflict_preserves_concurrent_writer_contents() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.json");
        let before = br#"{"node":{"connect":[]}}"#;
        std::fs::write(&config, before).unwrap();
        std::fs::write(&config, br#"{"node":{"connect":["other"]}}"#).unwrap();

        assert_eq!(
            ensure_config_snapshot(&config, before).unwrap_err().code,
            crate::report::ErrorCode::StateConflict
        );
        assert_eq!(
            std::fs::read(&config).unwrap(),
            br#"{"node":{"connect":["other"]}}"#
        );
    }

    #[test]
    fn artifact_start_deadline_stops_a_daemon_when_status_hangs() {
        let temp = tempfile::tempdir().unwrap();
        let profile = temp.path();
        let status = profile.join("rad-artifact");
        let daemon = profile.join("rad-artifact-node");
        // An absolute sleep: a script that cannot run it would end at once,
        // and the test would pass without a status that hangs.
        let sleep =
            crate::report::shell_quote(&test_fixture::system_program("sleep").to_string_lossy());
        test_fixture::write_executable(
            &status,
            &format!(
                "#!/bin/sh\nif [ \"$1\" = node ] && [ \"$2\" = status ]; then exec {sleep} 5; fi\nexit 1\n"
            ),
        );
        test_fixture::write_executable(
            &daemon,
            &format!("#!/bin/sh\necho $$ > \"$RAD_HOME/daemon.pid\"\nexec {sleep} 30\n"),
        );
        let mut processes = Processes::new(profile);
        processes
            .variables
            .insert("RAD_HOME".into(), profile.as_os_str().to_owned());
        processes.variables.insert(
            "PATH".into(),
            test_fixture::system_path(&profile.join("path")),
        );
        let tools = BTreeMap::from([
            ("rad-artifact".to_owned(), status),
            ("rad-artifact-node".to_owned(), daemon),
        ]);
        let started = Instant::now();
        assert!(
            !start_artifact_daemon(
                &processes,
                &tools,
                profile,
                None,
                Duration::from_millis(250)
            )
            .unwrap()
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        let pid: i32 = std::fs::read_to_string(profile.join("daemon.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(
            rustix::process::test_kill_process(rustix::process::Pid::from_raw(pid).unwrap()),
            Err(rustix::io::Errno::SRCH)
        );
    }
}

/// Establish a live authenticated session and announce the already-prepared
/// selected repository and the creator's refs. This is deadline-bound service work; persistent policy
/// and configuration preparation must have completed through `prepare_seed`.
#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
pub(crate) fn connect_seed(
    prepared: &PreparedSeedConnection,
    processes: &Processes,
    deadline: std::time::Instant,
) -> Result<(), Error> {
    use ::radicle::node::{
        Command,
        command::{CommandResult, ConnectOptions, Success},
    };
    use std::{
        io::{Read, Write},
        os::unix::{ffi::OsStrExt, net::UnixStream},
    };

    fn exchange(
        socket: &Path,
        command: &::radicle::node::Command,
        processes: &Processes,
        deadline: std::time::Instant,
    ) -> Result<Vec<u8>, Error> {
        let path = socket.as_os_str().as_bytes();
        let address = crate::platform::unix_socket_address(path).ok_or_else(node_unavailable)?;
        #[cfg(not(target_os = "macos"))]
        let fd = rustix::net::socket_with(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            rustix::net::SocketFlags::CLOEXEC,
            None,
        );
        // Apple has no SOCK_CLOEXEC; mark the descriptor before anything can exec.
        #[cfg(target_os = "macos")]
        let fd = rustix::net::socket(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            None,
        )
        .and_then(|fd| rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).map(|()| fd));
        let stream = UnixStream::from(fd.map_err(|_| node_unavailable())?);
        stream
            .set_nonblocking(true)
            .map_err(|_| node_unavailable())?;
        match rustix::net::connect(&stream, &address) {
            Ok(()) => {}
            Err(
                rustix::io::Errno::INPROGRESS
                | rustix::io::Errno::WOULDBLOCK
                | rustix::io::Errno::ALREADY,
            ) => {
                poll_fd(&stream, rustix::event::PollFlags::OUT, processes, deadline)?;
                if stream
                    .take_error()
                    .map_err(|_| node_unavailable())?
                    .is_some()
                {
                    return Err(node_unavailable());
                }
            }
            Err(_) => return Err(node_unavailable()),
        }
        let mut wire = Vec::new();
        command
            .to_writer(&mut wire)
            .map_err(|_| node_unavailable())?;
        let mut pending = wire.as_slice();
        while !pending.is_empty() {
            processes.check_cancelled()?;
            if std::time::Instant::now() >= deadline {
                return Err(node_deadline());
            }
            match (&stream).write(pending) {
                Ok(0) => return Err(node_unavailable()),
                Ok(n) => pending = &pending[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    poll_fd(&stream, rustix::event::PollFlags::OUT, processes, deadline)?;
                }
                Err(_) => return Err(node_unavailable()),
            }
        }
        let mut response = Vec::new();
        loop {
            processes.check_cancelled()?;
            if std::time::Instant::now() >= deadline {
                return Err(node_deadline());
            }
            let mut byte = [0u8; 1];
            match (&stream).read(&mut byte) {
                Ok(0) => return Err(node_unavailable()),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) if response.len() >= 64 * 1024 => return Err(node_unavailable()),
                Ok(_) => response.push(byte[0]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    poll_fd(&stream, rustix::event::PollFlags::IN, processes, deadline)?;
                }
                Err(_) => return Err(node_unavailable()),
            }
        }
        Ok(response)
    }
    fn call<T: serde::de::DeserializeOwned>(
        socket: &Path,
        command: &::radicle::node::Command,
        processes: &Processes,
        deadline: std::time::Instant,
    ) -> Result<T, Error> {
        match serde_json::from_slice::<CommandResult<T>>(&exchange(
            socket, command, processes, deadline,
        )?)
        .map_err(|_| node_unavailable())?
        {
            CommandResult::Okay(value) => Ok(value),
            CommandResult::Error { .. } => Err(node_unavailable()),
        }
    }
    processes.check_cancelled()?;
    if std::time::Instant::now() >= deadline {
        return Err(node_deadline());
    }

    let socket = &prepared.socket;
    let connected = call::<Option<::radicle::node::Session>>(
        socket,
        &Command::Session { nid: prepared.nid },
        processes,
        deadline,
    )?
    .is_some_and(|session| session.is_connected());
    if !connected {
        let timeout = deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(Duration::from_secs(5));
        if timeout.is_zero() {
            return Err(node_deadline());
        }
        let connect = Command::Connect {
            addr: prepared.address.clone(),
            opts: ConnectOptions {
                persistent: true,
                timeout,
            },
        };
        match serde_json::from_slice::<::radicle::node::ConnectResult>(&exchange(
            socket, &connect, processes, deadline,
        )?)
        .map_err(|_| node_unavailable())?
        {
            ::radicle::node::ConnectResult::Connected => {}
            ::radicle::node::ConnectResult::Disconnected { .. } => return Err(node_unavailable()),
        }
        let connected = call::<Option<::radicle::node::Session>>(
            socket,
            &Command::Session { nid: prepared.nid },
            processes,
            deadline,
        )?
        .is_some_and(|session| session.is_connected());
        if !connected {
            return Err(node_unavailable());
        }
    }
    call::<Success>(
        socket,
        &Command::AddInventory { rid: prepared.rid },
        processes,
        deadline,
    )?;
    call::<Success>(socket, &Command::AnnounceInventory, processes, deadline)?;
    call::<::radicle::storage::refs::RefsAt>(
        socket,
        &Command::AnnounceRefsFor {
            rid: prepared.rid,
            namespaces: std::collections::HashSet::from([prepared.creator]),
        },
        processes,
        deadline,
    )?;
    Ok(())
}

impl crate::registry::flow::Announce for PreparedSeedConnection {
    fn announce(
        &mut self,
        processes: &Processes,
        deadline: std::time::Instant,
    ) -> Result<(), crate::registry::flow::AnnounceError> {
        use crate::registry::flow::AnnounceError;
        match connect_seed(self, processes, deadline) {
            Ok(()) => Ok(()),
            Err(error) if error.code == crate::report::ErrorCode::Interrupted => {
                Err(AnnounceError::Fatal(error))
            }
            Err(error)
                if retryable_seed_connection(&error) || std::time::Instant::now() >= deadline =>
            {
                Err(AnnounceError::Retryable(error))
            }
            Err(error) => Err(AnnounceError::Fatal(error)),
        }
    }
}

/// A failed native control exchange is retryable while the confirmation
/// deadline remains live. Deadline and cancellation errors must escape so the
/// caller does not turn them into another attempt.
pub(crate) fn retryable_seed_connection(error: &Error) -> bool {
    error.code == crate::report::ErrorCode::NodeUnavailable
        && error.message
            == "The selected native seed connection is unavailable; local work remains usable, then resume."
}

fn poll_fd(
    stream: &impl std::os::fd::AsFd,
    events: rustix::event::PollFlags,
    processes: &Processes,
    deadline: std::time::Instant,
) -> Result<(), Error> {
    processes.check_cancelled()?;
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Err(node_deadline());
    }
    let timeout = rustix::event::Timespec::try_from(remaining.min(Duration::from_millis(50)))
        .map_err(|_| node_unavailable())?;
    match rustix::event::poll(
        &mut [rustix::event::PollFd::new(stream, events)],
        Some(&timeout),
    ) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(_) => Err(node_unavailable()),
    }
}

fn node_deadline() -> Error {
    Error::new(
        crate::report::ErrorCode::NodeUnavailable,
        "Seed connection exceeded the public confirmation deadline; local work remains usable, then resume.",
    )
}
fn node_unavailable() -> Error {
    Error::new(
        crate::report::ErrorCode::NodeUnavailable,
        "The selected native seed connection is unavailable; local work remains usable, then resume.",
    )
}

/// The systemd user unit or launchd agent that starts the node at login.
#[derive(Clone, Debug)]
pub struct StartupService {
    pub name: String,
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub(crate) profile: PathBuf,
    pub(crate) executable: PathBuf,
}

impl StartupService {
    /// Build a systemd registration for the profile.
    ///
    /// # Errors
    ///
    /// Returns `state-conflict` when the executable or profile path is not absolute.
    pub fn systemd(home: &Path, exe: &Path, profile: &Path) -> Result<Self, Error> {
        if !exe.is_absolute() || !profile.is_absolute() {
            return Err(Error::new(
                crate::report::ErrorCode::StateConflict,
                "Service paths must be absolute.",
            ));
        }
        let key = format!(
            "{:x}",
            Sha256::digest(profile.as_os_str().as_encoded_bytes())
        );
        let name = format!("weforge-node-{}", &key[..16]);
        let path = home
            .join(".config/systemd/user")
            .join(format!("{name}.service"));
        let bytes = format!(
            "[Unit]\nDescription=WeForge Radicle node ({})\n\n[Service]\nType=simple\nExecStart={} node-runner --profile {}\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
            escape_systemd(profile), escape_systemd(exe), escape_systemd(profile)
        ).into_bytes();
        Ok(Self {
            name,
            path,
            bytes,
            profile: profile.to_path_buf(),
            executable: exe.to_path_buf(),
        })
    }

    /// Build a launchd registration for the profile.
    ///
    /// # Errors
    ///
    /// Returns `state-conflict` when the executable or profile path is not absolute.
    pub fn launchd(home: &Path, exe: &Path, profile: &Path) -> Result<Self, Error> {
        if !exe.is_absolute() || !profile.is_absolute() {
            return Err(Error::new(
                crate::report::ErrorCode::StateConflict,
                "Service paths must be absolute.",
            ));
        }
        let key = format!(
            "{:x}",
            Sha256::digest(profile.as_os_str().as_encoded_bytes())
        );
        let name = format!("dev.weforge.node.{}", &key[..16]);
        let path = home
            .join("Library/LaunchAgents")
            .join(format!("{name}.plist"));
        let bytes = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>{}</string>\n<key>ProgramArguments</key><array><string>{}</string><string>node-runner</string><string>--profile</string><string>{}</string></array>\n<key>RunAtLoad</key><true/>\n<key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n<key>ThrottleInterval</key><integer>5</integer>\n</dict></plist>\n",
            xml(&name), xml(&exe.to_string_lossy()), xml(&profile.to_string_lossy())
        ).into_bytes();
        Ok(Self {
            name,
            path,
            bytes,
            profile: profile.to_path_buf(),
            executable: exe.to_path_buf(),
        })
    }
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn escape_systemd(path: &Path) -> String {
    let mut escaped = String::new();
    for byte in path.as_os_str().as_encoded_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'_' | b'-' | b'.' => {
                escaped.push(*byte as char);
            }
            b'%' => escaped.push_str("%%"),
            other => {
                // Writing to a String cannot fail.
                let _ = write!(escaped, "\\x{other:02x}");
            }
        }
    }
    escaped
}

pub trait ServiceAdapter {
    /// Check whether the user service manager is available.
    ///
    /// # Errors
    ///
    /// Errors depend on the adapter. The native adapter reports unavailable managers
    /// as `Ok(false)` and does not return errors.
    fn available(&mut self, platform: Platform) -> Result<bool, Error>;
    /// Read an existing service registration.
    ///
    /// # Errors
    ///
    /// Errors depend on the adapter. The native adapter returns `state-conflict` for
    /// a foreign registration, a non-file path or a filesystem failure.
    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, Error>;
    /// Find an existing registration compatible with this profile.
    ///
    /// # Errors
    ///
    /// The default implementation does not return errors. Overrides may return
    /// adapter errors; the native adapter returns `state-conflict` for conflicting
    /// registrations or filesystem failures.
    fn find_compatible(
        &mut self,
        _platform: Platform,
        _registration: &StartupService,
    ) -> Result<Option<StartupService>, Error> {
        Ok(None)
    }
    /// Install a service registration without replacing an existing file.
    ///
    /// # Errors
    ///
    /// Errors depend on the adapter. The native adapter returns `state-conflict` for
    /// invalid paths or filesystem failures, including an existing registration.
    fn install(&mut self, path: &Path, bytes: &[u8]) -> Result<(), Error>;
    /// Activate the profile service through its user service manager.
    ///
    /// # Errors
    ///
    /// Errors depend on the adapter. The native adapter returns
    /// `startup-unavailable` when activation is rejected and `state-conflict` for a
    /// non-UTF-8 `LaunchAgent` path, and passes through process execution errors.
    fn activate(&mut self, platform: Platform, name: &str, path: &Path) -> Result<(), Error>;
    /// Check whether the service is registered.
    ///
    /// # Errors
    ///
    /// Passes through errors from `Self::active` by default. The native adapter also
    /// passes through process execution errors when checking systemd registration.
    fn registered(&mut self, platform: Platform, name: &str) -> Result<bool, Error> {
        self.active(platform, name)
    }
    /// Check whether the service is active.
    ///
    /// # Errors
    ///
    /// The default implementation does not return errors. Overrides may return
    /// adapter errors; the native adapter passes through process execution errors
    /// for systemd and reports launchd failures as `Ok(false)`.
    fn active(&mut self, _platform: Platform, _name: &str) -> Result<bool, Error> {
        Ok(false)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupState {
    Installed,
    Reused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeState {
    Healthy,
    Stopped,
    Foreign,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeAction {
    Reuse,
    Start,
    WaitForUnlock,
}

/// Choose the next action from node health and signer availability.
///
/// # Errors
///
/// Returns `state-conflict` when another identity owns the socket, or
/// `missing-prerequisite` when an externally managed node is stopped.
pub fn decide_node(
    state: NodeState,
    signer: SignerState,
    external: bool,
) -> Result<NodeAction, Error> {
    match state {
        NodeState::Healthy => Ok(NodeAction::Reuse),
        NodeState::Foreign => Err(Error::new(
            crate::report::ErrorCode::StateConflict,
            "The node socket belongs to another native identity; inspect it and stop that node before running the command again.",
        )),
        NodeState::Stopped if external => Err(Error::new(
            crate::report::ErrorCode::MissingPrerequisite,
            "The externally managed node is stopped; start it and resume.",
        )),
        NodeState::Stopped if signer == SignerState::Locked => Ok(NodeAction::WaitForUnlock),
        NodeState::Stopped => Ok(NodeAction::Start),
    }
}

/// Ensure the profile service is installed and running.
///
/// # Errors
///
/// Passes through `ensure_startup_with` errors: `startup-unavailable` when the
/// manager is unavailable or activation does not report a running service,
/// `state-conflict` for a foreign registration, and errors from the service adapter.
pub fn ensure_startup(
    adapter: &mut dyn ServiceAdapter,
    platform: Platform,
    registration: &StartupService,
) -> Result<StartupState, Error> {
    ensure_startup_with(adapter, platform, registration, true)
}

pub(crate) fn ensure_startup_with(
    adapter: &mut dyn ServiceAdapter,
    platform: Platform,
    registration: &StartupService,
    require_running: bool,
) -> Result<StartupState, Error> {
    if !adapter.available(platform)? {
        return Err(Error::new(
            crate::report::ErrorCode::StartupUnavailable,
            "The user service manager is unavailable; enable it or resume with --no-startup/--external-node.",
        ));
    }
    let (selected, state) = match adapter.read(&registration.path)? {
        Some(bytes) if bytes == registration.bytes => (registration.clone(), StartupState::Reused),
        Some(_) => {
            return Err(Error::new(
                crate::report::ErrorCode::StateConflict,
                "A foreign service registration occupies the profile unit; preserve it and use --no-startup or external management.",
            ));
        }
        None => {
            if let Some(compatible) = adapter.find_compatible(platform, registration)? {
                (compatible, StartupState::Reused)
            } else {
                adapter.install(&registration.path, &registration.bytes)?;
                (registration.clone(), StartupState::Installed)
            }
        }
    };
    adapter.activate(platform, &selected.name, &selected.path)?;
    if !(if require_running {
        adapter.active(platform, &selected.name)?
    } else {
        adapter.registered(platform, &selected.name)?
    }) {
        return Err(Error::new(
            crate::report::ErrorCode::StartupUnavailable,
            "The user service manager did not report the node supervisor active after activation.",
        ));
    }
    Ok(state)
}

pub(crate) fn startup_ready_with(
    adapter: &mut dyn ServiceAdapter,
    platform: Platform,
    registration: &StartupService,
    require_running: bool,
) -> Result<bool, Error> {
    let selected = match adapter.read(&registration.path)? {
        Some(bytes) if bytes == registration.bytes => Some(registration.clone()),
        Some(_) => {
            return Err(Error::new(
                crate::report::ErrorCode::StateConflict,
                "A foreign service registration occupies the profile unit; preserve it and use --no-startup or external management.",
            ));
        }
        None => adapter.find_compatible(platform, registration)?,
    };
    match selected {
        Some(selected) if require_running => adapter.active(platform, &selected.name),
        Some(selected) => adapter.registered(platform, &selected.name),
        None => Ok(false),
    }
}

pub struct NativeServices<'a> {
    pub processes: &'a Processes,
}

impl ServiceAdapter for NativeServices<'_> {
    fn available(&mut self, platform: Platform) -> Result<bool, Error> {
        let output = match platform {
            Platform::MacOs => self.processes.execute(
                Path::new("/"),
                "launchctl",
                &[
                    "print",
                    &format!("gui/{}", rustix::process::geteuid().as_raw()),
                ],
                Duration::from_secs(10),
            ),
            _ => self.processes.execute(
                Path::new("/"),
                "systemctl",
                &["--user", "show-environment"],
                Duration::from_secs(10),
            ),
        };
        Ok(output.is_ok_and(|output| output.status.success()))
    }

    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, Error> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => {
                if systemd_drop_in_exists(path)? {
                    return Err(foreign_registration());
                }
                fs::read(path).map(Some).map_err(|e| state::io_error(&e))
            }
            Ok(_) => Err(state::conflict(
                "Startup registration path is not an ordinary file; preserve it and use external management.",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(state::io_error(&error)),
        }
    }

    fn find_compatible(
        &mut self,
        platform: Platform,
        registration: &StartupService,
    ) -> Result<Option<StartupService>, Error> {
        let Some(parent) = registration.path.parent() else {
            return Ok(None);
        };
        let entries = match fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(state::io_error(&error)),
        };
        for entry in entries {
            let path = entry.map_err(|e| state::io_error(&e))?.path();
            if path == registration.path {
                continue;
            }
            let metadata = fs::symlink_metadata(&path).map_err(|e| state::io_error(&e))?;
            if !metadata.is_file() {
                continue;
            }
            let bytes = fs::read(&path).map_err(|e| state::io_error(&e))?;
            match compatible_name(
                platform,
                &path,
                &bytes,
                &registration.executable,
                &registration.profile,
            ) {
                Compatibility::Compatible(name) => {
                    if systemd_drop_in_exists(&path)? {
                        return Err(foreign_registration());
                    }
                    return Ok(Some(StartupService {
                        name,
                        path,
                        bytes,
                        profile: registration.profile.clone(),
                        executable: registration.executable.clone(),
                    }));
                }
                Compatibility::Conflict => return Err(foreign_registration()),
                Compatibility::Unrelated => {}
            }
        }
        Ok(None)
    }

    fn install(&mut self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        let parent = path
            .parent()
            .ok_or_else(|| state::conflict("Service path has no parent."))?;
        state::plain_path(path)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| state::io_error(&e))?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| state::io_error(&e))?;
        file.write_all(bytes).map_err(|e| state::io_error(&e))?;
        file.sync_all().map_err(|e| state::io_error(&e))?;
        state::sync_dir(parent)
    }

    fn activate(&mut self, platform: Platform, name: &str, path: &Path) -> Result<(), Error> {
        let success = |output: crate::process::ProcessOutput| {
            output.status.success().then_some(()).ok_or_else(|| {
                Error::new(
                    crate::report::ErrorCode::StartupUnavailable,
                    "The user service manager rejected node activation.",
                )
            })
        };
        if platform == Platform::MacOs {
            let domain = format!("gui/{}", rustix::process::geteuid().as_raw());
            let path = path
                .to_str()
                .ok_or_else(|| state::conflict("LaunchAgent path is not UTF-8."))?;
            if !self.active(platform, name)? {
                success(self.processes.execute(
                    Path::new("/"),
                    "launchctl",
                    &["bootstrap", &domain, path],
                    Duration::from_secs(10),
                )?)?;
            }
            success(self.processes.execute(
                Path::new("/"),
                "launchctl",
                &["kickstart", &format!("{domain}/{name}")],
                Duration::from_secs(10),
            )?)
        } else {
            success(self.processes.execute(
                Path::new("/"),
                "systemctl",
                &["--user", "daemon-reload"],
                Duration::from_secs(10),
            )?)?;
            success(self.processes.execute(
                Path::new("/"),
                "systemctl",
                &["--user", "enable", "--now", &format!("{name}.service")],
                Duration::from_secs(10),
            )?)
        }
    }

    fn registered(&mut self, platform: Platform, name: &str) -> Result<bool, Error> {
        if platform == Platform::MacOs {
            return self.active(platform, name);
        }
        Ok(self
            .processes
            .execute(
                Path::new("/"),
                "systemctl",
                &[
                    "--user",
                    "is-enabled",
                    "--quiet",
                    &format!("{name}.service"),
                ],
                Duration::from_secs(10),
            )?
            .status
            .success())
    }

    fn active(&mut self, platform: Platform, name: &str) -> Result<bool, Error> {
        if platform == Platform::MacOs {
            Ok(self
                .processes
                .execute(
                    Path::new("/"),
                    "launchctl",
                    &[
                        "print",
                        &format!("gui/{}/{}", rustix::process::geteuid().as_raw(), name),
                    ],
                    Duration::from_secs(10),
                )
                .is_ok_and(|output| output.status.success()))
        } else {
            let unit = format!("{name}.service");
            let enabled = self.processes.execute(
                Path::new("/"),
                "systemctl",
                &["--user", "is-enabled", "--quiet", &unit],
                Duration::from_secs(10),
            )?;
            if !enabled.status.success() {
                return Ok(false);
            }
            let active = self.processes.execute(
                Path::new("/"),
                "systemctl",
                &["--user", "is-active", "--quiet", &unit],
                Duration::from_secs(10),
            )?;
            Ok(active.status.success())
        }
    }
}

enum Compatibility {
    Compatible(String),
    Conflict,
    Unrelated,
}

fn foreign_registration() -> Error {
    Error::new(
        crate::report::ErrorCode::StateConflict,
        "A foreign startup registration claims the WeForge node command; preserve it and use --no-startup or external management.",
    )
}

fn systemd_drop_in_exists(path: &Path) -> Result<bool, Error> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("service") {
        return Ok(false);
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| state::conflict("Service registration has no UTF-8 file name."))?;
    let parent = path
        .parent()
        .ok_or_else(|| state::conflict("Service registration has no parent directory."))?;
    let mut roots = vec![parent.to_path_buf()];
    if parent.ends_with(Path::new(".config/systemd/user"))
        && let Some(home) = parent.ancestors().nth(3)
    {
        roots.push(home.join(".local/share/systemd/user"));
    }
    roots.extend([
        PathBuf::from(format!(
            "/run/user/{}/systemd/user",
            rustix::process::geteuid().as_raw()
        )),
        PathBuf::from("/etc/systemd/user"),
        PathBuf::from("/run/systemd/user"),
        PathBuf::from("/usr/local/lib/systemd/user"),
        PathBuf::from("/usr/local/share/systemd/user"),
        PathBuf::from("/usr/lib/systemd/user"),
        PathBuf::from("/usr/share/systemd/user"),
        PathBuf::from("/lib/systemd/user"),
    ]);
    let mut drop_ins = vec![format!("{name}.d")];
    let stem = name
        .strip_suffix(".service")
        .ok_or_else(|| state::conflict("Service registration has an invalid suffix."))?;
    let mut prefix = stem;
    while let Some(index) = prefix.rfind('-') {
        drop_ins.push(format!("{}.service.d", &prefix[..=index]));
        prefix = &prefix[..index];
    }
    for root in roots {
        for drop_in in &drop_ins {
            match fs::symlink_metadata(root.join(drop_in)) {
                Ok(_) => return Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(state::io_error(&error)),
            }
        }
        if systemd_type_drop_in_changes_execution(&root.join("service.d"))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn systemd_type_drop_in_changes_execution(path: &Path) -> Result<bool, Error> {
    let entries = match fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(state::io_error(&error)),
    };
    for entry in entries {
        let path = entry.map_err(|e| state::io_error(&e))?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("conf") {
            continue;
        }
        let bytes = fs::read(path).map_err(|e| state::io_error(&e))?;
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            state::conflict(
                "A systemd service drop-in is not valid UTF-8; preserve and inspect it.",
            )
        })?;
        let mut section = None;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                section = Some(name);
                continue;
            }
            let (key, _) = line.split_once('=').ok_or_else(|| {
                state::conflict("A systemd service drop-in is ambiguous; preserve and inspect it.")
            })?;
            let key = key.trim();
            if section == Some("Service")
                && (key.starts_with("Exec")
                    || key.starts_with("Root")
                    || key.starts_with("Environment")
                    || key.starts_with("Bind")
                    || key.starts_with("MountImages")
                    || key.starts_with("Extension")
                    || key == "TemporaryFileSystem"
                    || key == "PassEnvironment"
                    || key == "UnsetEnvironment")
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn compatible_name(
    platform: Platform,
    path: &Path,
    bytes: &[u8],
    executable: &Path,
    profile: &Path,
) -> Compatibility {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Compatibility::Unrelated;
    };
    match platform {
        Platform::MacOs => launchd_identity(text, executable, profile),
        _ => systemd_identity(text, path, executable, profile),
    }
}

fn systemd_identity(text: &str, path: &Path, executable: &Path, profile: &Path) -> Compatibility {
    let required_command = format!(
        "{} node-runner --profile {}",
        escape_systemd(executable),
        escape_systemd(profile)
    );
    let mut section = None;
    let mut fields = BTreeMap::new();
    let mut claimed = false;
    let mut ambiguous = false;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            if name.is_empty() {
                ambiguous = true;
            } else {
                section = Some(name);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            ambiguous = true;
            continue;
        };
        let Some(section) = section else {
            ambiguous = true;
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        claimed |= section == "Service" && key == "ExecStart" && value == required_command;
        if fields.insert((section, key), value).is_some() {
            ambiguous = true;
        }
    }
    if !claimed {
        return Compatibility::Unrelated;
    }
    let description = format!("WeForge Radicle node ({})", escape_systemd(profile));
    let expected = BTreeMap::from([
        (("Install", "WantedBy"), "default.target"),
        (("Service", "ExecStart"), required_command.as_str()),
        (("Service", "Restart"), "on-failure"),
        (("Service", "RestartSec"), "5"),
        (("Service", "Type"), "simple"),
        (("Unit", "Description"), description.as_str()),
    ]);
    if ambiguous || fields != expected {
        return Compatibility::Conflict;
    }
    let Some(name) = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_suffix(".service"))
        .filter(|name| !name.is_empty())
    else {
        return Compatibility::Conflict;
    };
    Compatibility::Compatible(name.to_owned())
}

#[derive(Debug)]
struct XmlNode {
    name: String,
    text: String,
    children: Vec<XmlNode>,
}

fn launchd_identity(text: &str, executable: &Path, profile: &Path) -> Compatibility {
    let Some(root) = parse_xml(text) else {
        return Compatibility::Unrelated;
    };
    if root.name != "plist" || !root.text.trim().is_empty() || root.children.len() != 1 {
        return Compatibility::Unrelated;
    }
    let Some(dictionary) = root.children.first() else {
        return Compatibility::Unrelated;
    };
    let (pairs, remainder) = dictionary.children.as_chunks::<2>();
    if dictionary.name != "dict" || !dictionary.text.trim().is_empty() || !remainder.is_empty() {
        return Compatibility::Unrelated;
    }
    let mut keys = BTreeSet::new();
    let mut label = None;
    let mut arguments = None;
    let mut program = None;
    let mut ambiguous = false;
    let mut claimed_arguments = false;
    let executable = executable.to_string_lossy();
    let profile = profile.to_string_lossy();
    let expected = [
        executable.as_ref(),
        "node-runner",
        "--profile",
        profile.as_ref(),
    ];
    for pair in pairs {
        let Some(key) = simple_xml_text(&pair[0], "key") else {
            return Compatibility::Unrelated;
        };
        if !keys.insert(key) {
            ambiguous = true;
        }
        match key {
            "Label" => label = simple_xml_text(&pair[1], "string"),
            "Program" => program = Some(simple_xml_text(&pair[1], "string")),
            "ProgramArguments" => {
                if pair[1].name != "array" || !pair[1].text.trim().is_empty() {
                    return Compatibility::Unrelated;
                }
                arguments = pair[1]
                    .children
                    .iter()
                    .map(|node| simple_xml_text(node, "string"))
                    .collect::<Option<Vec<_>>>();
                claimed_arguments |= arguments.as_deref() == Some(expected.as_slice());
            }
            _ => {}
        }
    }
    if !claimed_arguments {
        return Compatibility::Unrelated;
    }
    if ambiguous || arguments.as_deref() != Some(expected.as_slice()) {
        return Compatibility::Conflict;
    }
    if program.is_some_and(|program| program != Some(executable.as_ref())) {
        return Compatibility::Conflict;
    }
    let Some(label) = label.filter(|label| !label.is_empty()) else {
        return Compatibility::Conflict;
    };
    Compatibility::Compatible(label.to_owned())
}

fn simple_xml_text<'a>(node: &'a XmlNode, name: &str) -> Option<&'a str> {
    (node.name == name && node.children.is_empty()).then_some(node.text.as_str())
}

fn parse_xml(text: &str) -> Option<XmlNode> {
    let mut position = 0;
    let mut stack: Vec<XmlNode> = Vec::new();
    let mut root = None;
    while position < text.len() {
        if text.as_bytes()[position] != b'<' {
            let end = text[position..]
                .find('<')
                .map_or(text.len(), |offset| position + offset);
            let decoded = decode_xml(&text[position..end])?;
            if let Some(node) = stack.last_mut() {
                node.text.push_str(&decoded);
            } else if !decoded.trim().is_empty() {
                return None;
            }
            position = end;
            continue;
        }
        let rest = &text[position..];
        if rest.starts_with("<!--") {
            position += rest.find("-->")? + 3;
            continue;
        }
        if rest.starts_with("<?") {
            position += rest.find("?>")? + 2;
            continue;
        }
        if rest.starts_with("<!DOCTYPE") {
            position += rest.find('>')? + 1;
            continue;
        }
        if rest.starts_with("<!") {
            return None;
        }
        let end = rest.find('>')?;
        let mut tag = rest[1..end].trim();
        position += end + 1;
        if let Some(name) = tag.strip_prefix('/') {
            let name = name.trim();
            if name.is_empty() || name.chars().any(char::is_whitespace) {
                return None;
            }
            let node = stack.pop()?;
            if node.name != name {
                return None;
            }
            attach_xml_node(node, &mut stack, &mut root)?;
            continue;
        }
        let empty = tag.ends_with('/');
        if empty {
            tag = tag[..tag.len() - 1].trim_end();
        }
        let name = tag.split_whitespace().next()?;
        if name.is_empty() {
            return None;
        }
        let node = XmlNode {
            name: name.to_owned(),
            text: String::new(),
            children: Vec::new(),
        };
        if empty {
            attach_xml_node(node, &mut stack, &mut root)?;
        } else {
            stack.push(node);
        }
    }
    if stack.is_empty() { root } else { None }
}

fn attach_xml_node(node: XmlNode, stack: &mut [XmlNode], root: &mut Option<XmlNode>) -> Option<()> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else if root.replace(node).is_some() {
        return None;
    }
    Some(())
}

fn decode_xml(text: &str) -> Option<String> {
    let mut decoded = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        decoded.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        let end = rest.find(';')?;
        let entity = &rest[..end];
        match entity {
            "amp" => decoded.push('&'),
            "lt" => decoded.push('<'),
            "gt" => decoded.push('>'),
            "quot" => decoded.push('"'),
            "apos" => decoded.push('\''),
            _ => {
                let value = entity
                    .strip_prefix("#x")
                    .and_then(|value| u32::from_str_radix(value, 16).ok())
                    .or_else(|| entity.strip_prefix('#')?.parse().ok())?;
                decoded.push(char::from_u32(value)?);
            }
        }
        rest = &rest[end + 1..];
    }
    decoded.push_str(rest);
    Some(decoded)
}

/// Observe whether the native node belongs to the expected identity.
///
/// # Errors
///
/// Returns `state-conflict` when the Radicle executable path is not UTF-8. Passes
/// through process execution errors; a non-successful status command reports a
/// stopped node.
pub fn probe(
    processes: &Processes,
    rad: &Path,
    profile: &Path,
    did: &str,
) -> Result<NodeState, Error> {
    let rad = rad
        .to_str()
        .ok_or_else(|| state::conflict("Radicle path is not UTF-8."))?;
    let output = processes.execute(
        profile,
        rad,
        &["node", "status", "--only", "nid"],
        Duration::from_secs(10),
    )?;
    if !output.status.success() {
        return Ok(NodeState::Stopped);
    }
    let observed = output.stdout.trim();
    let expected = did.strip_prefix("did:key:").unwrap_or(did);
    if observed.is_empty() {
        Ok(NodeState::Stopped)
    } else if observed == expected {
        Ok(NodeState::Healthy)
    } else {
        Ok(NodeState::Foreign)
    }
}

pub(crate) fn start(
    processes: &Processes,
    rad: &Path,
    profile: &Path,
    passphrase: Option<&str>,
) -> Result<(), Error> {
    let rad = rad
        .to_str()
        .ok_or_else(|| state::conflict("Radicle path is not UTF-8."))?;
    let output = if let Some(passphrase) = passphrase {
        processes.execute_with_variable(
            profile,
            rad,
            &["node", "start"],
            Duration::from_secs(30),
            std::ffi::OsStr::new("RAD_PASSPHRASE"),
            std::ffi::OsStr::new(passphrase),
        )?
    } else {
        processes.execute(profile, rad, &["node", "start"], Duration::from_secs(30))?
    };
    output.status.success().then_some(()).ok_or_else(|| {
        Error::new(
            crate::report::ErrorCode::NodeUnavailable,
            "The native Radicle node did not start.",
        )
    })
}

/// Start a protected node and wait for its identity to become healthy.
///
/// # Errors
///
/// Returns `state-conflict` for filesystem failures or a foreign node socket, and
/// `node-unavailable` when startup exits or times out without becoming healthy.
/// Passes through cancellation, node probe and process termination errors.
pub fn start_protected(
    processes: &Processes,
    node: &Path,
    rad: &Path,
    profile: &Path,
    did: &str,
    passphrase: &str,
) -> Result<(), Error> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(node)
        .env_clear()
        .envs(&processes.variables)
        .env("RAD_PASSPHRASE", passphrase)
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| state::io_error(&e))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let result = (|| loop {
        if let Err(error) = processes.check_cancelled() {
            break Err(error);
        }
        match probe(processes, rad, profile, did) {
            Ok(NodeState::Healthy) => break Ok(()),
            Ok(NodeState::Foreign) => {
                break Err(state::conflict("Another identity owns the node socket."));
            }
            Err(error) => break Err(error),
            _ => {}
        }
        if child.try_wait().map_err(|e| state::io_error(&e))?.is_some()
            || std::time::Instant::now() >= deadline
        {
            if probe(processes, rad, profile, did)? == NodeState::Healthy {
                break Ok(());
            }
            break Err(Error::new(
                crate::report::ErrorCode::NodeUnavailable,
                "The passphrase-started node did not become healthy; check the credential and resume.",
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    })();
    if result.is_err() {
        crate::process::terminate(&mut child)?;
    }
    result
}

/// Whether this profile's artifact daemon answers `rad-artifact node status`.
pub(crate) fn artifact_running(
    processes: &Processes,
    rad_artifact: &Path,
    profile: &Path,
) -> Result<bool, Error> {
    artifact_running_with_timeout(processes, rad_artifact, profile, Duration::from_secs(10))
}

pub(crate) fn artifact_running_with_timeout(
    processes: &Processes,
    rad_artifact: &Path,
    profile: &Path,
    timeout: Duration,
) -> Result<bool, Error> {
    let program = rad_artifact
        .to_str()
        .ok_or_else(|| state::conflict("Artifact tool path is not UTF-8."))?;
    Ok(processes
        .execute(profile, program, &["node", "status"], timeout)?
        .status
        .success())
}

/// Run the daemon `rad-artifact node start` would launch, in its own process
/// group. `WeForge` runs it directly because detached `node start` gives up
/// after 6 s, before a daemon without relay connectivity is ready. A second
/// daemon for the same profile refuses to run, so a duplicate is harmless.
pub(crate) fn spawn_artifact_daemon(
    processes: &Processes,
    rad_artifact_node: &Path,
    profile: &Path,
    passphrase: Option<&str>,
) -> Result<std::process::Child, Error> {
    use std::process::{Command, Stdio};
    let mut command = Command::new(rad_artifact_node);
    command
        .env_clear()
        .envs(&processes.variables)
        .current_dir(profile)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(passphrase) = passphrase {
        command.env("RAD_PASSPHRASE", passphrase);
    }
    command.spawn().map_err(|e| state::io_error(&e))
}

/// Start the artifact daemon for this session and wait up to `wait` for it
/// to answer. `false` means downloads are unavailable; `init` reports that
/// rather than failing.
pub(crate) fn start_artifact_daemon(
    processes: &Processes,
    tools: &BTreeMap<String, PathBuf>,
    profile: &Path,
    passphrase: Option<&str>,
    wait: Duration,
) -> Result<bool, Error> {
    let (Some(cli), Some(daemon)) = (tools.get("rad-artifact"), tools.get("rad-artifact-node"))
    else {
        return Ok(false);
    };
    let mut child = spawn_artifact_daemon(processes, daemon, profile, passphrase)?;
    let deadline = std::time::Instant::now() + wait;
    loop {
        if let Err(error) = processes.check_cancelled() {
            crate::process::terminate(&mut child)?;
            return Err(error);
        }
        match artifact_status_before_deadline(processes, cli, profile, deadline, &mut child)? {
            Some(true) => return Ok(true),
            Some(false) => {}
            None => return Ok(false),
        }
        match child.try_wait() {
            Ok(Some(_)) => {
                return Ok(artifact_status_before_deadline(
                    processes, cli, profile, deadline, &mut child,
                )?
                .unwrap_or(false));
            }
            Ok(None) => {}
            Err(error) => {
                crate::process::terminate(&mut child)?;
                return Err(state::io_error(&error));
            }
        }
        if std::time::Instant::now() >= deadline {
            crate::process::terminate(&mut child)?;
            return Ok(false);
        }
        std::thread::sleep(
            Duration::from_millis(100)
                .min(deadline.saturating_duration_since(std::time::Instant::now())),
        );
    }
}

/// `None` means the deadline elapsed and the child was terminated.
fn artifact_status_before_deadline(
    processes: &Processes,
    cli: &Path,
    profile: &Path,
    deadline: std::time::Instant,
    child: &mut std::process::Child,
) -> Result<Option<bool>, Error> {
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        crate::process::terminate(child)?;
        return Ok(None);
    }
    match artifact_running_with_timeout(
        processes,
        cli,
        profile,
        remaining.min(Duration::from_secs(10)),
    ) {
        Ok(running) => Ok(Some(running)),
        Err(error) => {
            let timed_out = std::time::Instant::now() >= deadline;
            crate::process::terminate(child)?;
            if timed_out { Ok(None) } else { Err(error) }
        }
    }
}

/// Bring the profile's artifact daemon up beside the node if it is down.
/// The runner never waits for it and never fails because of it.
fn keep_artifact_daemon(
    processes: &Processes,
    tools: &BTreeMap<String, PathBuf>,
    profile: &Path,
    encrypted: bool,
    passphrase: Option<&str>,
) {
    let (Some(cli), Some(daemon)) = (tools.get("rad-artifact"), tools.get("rad-artifact-node"))
    else {
        return;
    };
    if encrypted && passphrase.is_none() {
        return;
    }
    let result = artifact_running(processes, cli, profile).and_then(|running| {
        if running {
            Ok(())
        } else {
            spawn_artifact_daemon(processes, daemon, profile, passphrase).map(drop)
        }
    });
    if let Err(error) = result {
        artifact_daemon_diagnostic(&error);
    }
}

/// The runner goes on without the artifact daemon, and says why on stderr.
fn artifact_daemon_diagnostic(error: &Error) {
    let _ = conventions::output::diagnostic(
        "weforge",
        &format!(
            "artifact daemon: {}",
            crate::report::sanitize(&error.to_string())
        ),
    );
}

/// Supervise the profile node using its saved or discovered toolset, as a
/// service: it watches until `stop` is requested or the node has stopped,
/// and then replaces itself with the node. A stop request returns `Ok(())`.
/// One seen at or before the final check, immediately before the `exec`,
/// prevents the node from being launched.
///
/// # Errors
///
/// Returns `state-conflict` for filesystem failures, invalid saved tools or PATH, an
/// absent profile or a foreign socket; `busy` when another runner holds the profile
/// lock; `unlock-required` when a protected node lacks a passphrase; and
/// `node-unavailable` for a persistent socket or failed node exec. Passes through
/// tool discovery, validation, execution configuration, profile inspection and node
/// probe errors.
pub fn run_runner(profile: &Path, stop: &Stop) -> Result<(), Error> {
    match watch_then_exec(profile, stop) {
        // A stop request interrupts a probe in flight; that is the stop.
        Err(error) if error.code == crate::report::ErrorCode::Interrupted => Ok(()),
        result => result,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
fn watch_then_exec(profile: &Path, stop: &Stop) -> Result<(), Error> {
    let profile = fs::canonicalize(profile).map_err(|e| state::io_error(&e))?;
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || profile.parent().unwrap_or(Path::new("/")).to_path_buf(),
            PathBuf::from,
        );
    let mut processes = Processes::new(&home);
    processes.stop = stop.clone();
    processes
        .variables
        .insert("RAD_HOME".into(), profile.as_os_str().to_owned());
    for key in ["IROH_RELAYS", "IROH_PKARR_URLS"] {
        if let Some(value) = std::env::var_os(key) {
            processes.variables.insert(key.into(), value);
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    processes.variables.insert("PATH".into(), path.clone());
    let saved = runner_tools_path(&home, &profile);
    let selected = if state::exists(&saved)? {
        let file = state::secure_file(&saved)?;
        let mut paths: BTreeMap<String, PathBuf> = serde_json::from_reader(file)
            .map_err(|_| state::conflict("Invalid saved runner toolset."))?;
        let mut artifact = BTreeMap::new();
        for name in ["rad-artifact", "rad-artifact-node"] {
            if let Some(path) = paths.remove(name) {
                artifact.insert(name.to_owned(), path);
            }
        }
        let mut selected = crate::tools::validate_composed(&paths, &processes)?;
        if !artifact.is_empty() {
            let mut candidates = selected.paths.clone();
            candidates.extend(artifact);
            let accepted = crate::tools::manifest()?.artifact_tools.accepted_versions;
            match crate::tools::validate_composed_with(&candidates, &accepted, &processes) {
                Ok(with_artifact) => selected = with_artifact,
                Err(error) => artifact_daemon_diagnostic(&error),
            }
        }
        selected
    } else {
        let path = std::env::join_paths(
            std::env::split_paths(&path).chain(std::iter::once(home.join(".local/bin"))),
        )
        .map_err(|_| state::conflict("Invalid runner PATH."))?;
        let mut toolset = crate::tools::discover_on_path(&path, &processes)?;
        let accepted = crate::tools::manifest()?.artifact_tools.accepted_versions;
        if let Some(pair) = crate::tools::discover_artifact_on_path(&path, &accepted, &processes)? {
            toolset.paths.extend(pair);
        }
        toolset
    };
    crate::tools::configure_execution(&home, &selected.paths, &mut processes)?;
    // Serialize WeForge runners for this profile. A native node remains governed
    // by its own socket lock; never stop a reused process to take ownership.
    let lock_path = saved.with_extension("lock");
    fs::create_dir_all(runner_tools_dir(&home)).map_err(|e| state::io_error(&e))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(lock_path)
        .map_err(|e| state::io_error(&e))?;
    if rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).is_err() {
        return Err(Error::new(
            crate::report::ErrorCode::Busy,
            "A runner already supervises this profile.",
        ));
    }
    let passphrase = std::env::var("RAD_PASSPHRASE")
        .ok()
        .filter(|p| !p.is_empty());
    let mut artifact_checked = false;
    loop {
        if stop.is_requested() {
            return Ok(());
        }
        let info = match crate::radicle::inspect_profile_with(&profile, None, &processes)? {
            crate::radicle::ProfileState::Ready(info) => info,
            crate::radicle::ProfileState::Absent => {
                return Err(state::conflict("Node runner profile is absent."));
            }
        };
        let rad = selected.paths["rad"].clone();
        match probe(&processes, &rad, &profile, &info.did)? {
            NodeState::Healthy => {
                if !artifact_checked {
                    artifact_checked = true;
                    keep_artifact_daemon(
                        &processes,
                        &selected.paths,
                        &profile,
                        info.encrypted,
                        passphrase.as_deref(),
                    );
                }
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            NodeState::Foreign => {
                return Err(state::conflict(
                    "Another identity owns the profile socket; the runner will not start a node.",
                ));
            }
            NodeState::Stopped => {}
        }
        if info.encrypted && passphrase.is_none() {
            return Err(Error::new(
                crate::report::ErrorCode::UnlockRequired,
                "Protected node startup requires a passphrase at each login. Start weforge node-runner --profile with RAD_PASSPHRASE supplied for that invocation.",
            ));
        }
        let socket = profile.join("node/control.sock");
        let cleanup_deadline = std::time::Instant::now() + Duration::from_secs(1);
        while state::exists(&socket)? && std::time::Instant::now() < cleanup_deadline {
            if stop.is_requested() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if state::exists(&socket)? {
            return Err(Error::new(
                crate::report::ErrorCode::NodeUnavailable,
                format!(
                    "{} remains after node health disappeared. Inspect native node processes and run rad node status; stop the owning process with rad node stop. Remove the socket only after verifying it is stale, then restart this runner. It was not replaced automatically.",
                    socket.display()
                ),
            ));
        }
        keep_artifact_daemon(
            &processes,
            &selected.paths,
            &profile,
            info.encrypted,
            passphrase.as_deref(),
        );
        if let Some(passphrase) = &passphrase {
            processes
                .variables
                .insert("RAD_PASSPHRASE".into(), passphrase.into());
        }
        let node = selected.paths["radicle-node"].clone();
        // The final check: after it, the process becomes the node.
        if stop.is_requested() {
            return Ok(());
        }
        let error = std::process::Command::new(&node)
            .env_clear()
            .envs(&processes.variables)
            .current_dir(&home)
            .exec();
        return Err(Error::new(
            crate::report::ErrorCode::NodeUnavailable,
            format!("Could not execute {}: {error}", node.display()),
        ));
    }
}

fn runner_tools_dir(home: &Path) -> PathBuf {
    state::state_home(home).join("node-tools")
}

fn runner_tools_path(home: &Path, profile: &Path) -> PathBuf {
    let key = format!(
        "{:x}",
        Sha256::digest(profile.as_os_str().as_encoded_bytes())
    );
    runner_tools_dir(home).join(format!("{key}.json"))
}

/// Save the selected tools for the profile runner.
///
/// # Errors
///
/// Returns `state-conflict` when tool paths cannot be serialized or the tools
/// directory cannot be created. Passes through path validation and atomic write
/// errors (`state-conflict`).
pub fn save_runner_tools(
    home: &Path,
    profile: &Path,
    paths: &BTreeMap<String, PathBuf>,
) -> Result<(), Error> {
    let path = runner_tools_path(home, profile);
    state::plain_path(&path)?;
    fs::create_dir_all(runner_tools_dir(home)).map_err(|e| state::io_error(&e))?;
    state::atomic_write(
        &path,
        &serde_json::to_vec(paths)
            .map_err(|_| state::conflict("Cannot serialize runner tools."))?,
    )
}
