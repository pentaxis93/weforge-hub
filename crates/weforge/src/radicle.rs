//! Native Heartwood types are confined to this adapter.

use crate::{process::Processes, report::Error};
use ::radicle::{
    crypto::{SigningKey, signature::Signer as _, ssh::Keystore},
    node::Alias,
    profile::{Config, Home},
};
use std::{
    path::{Path, PathBuf},
    str::FromStr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignerState {
    Active,
    Locked,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileInfo {
    pub(crate) path: PathBuf,
    pub alias: String,
    pub did: String,
    pub encrypted: bool,
    pub signer: SignerState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileState {
    Absent,
    Ready(ProfileInfo),
}

impl ProfileState {
    #[must_use]
    pub fn ready(self) -> Option<ProfileInfo> {
        match self {
            Self::Ready(info) => Some(info),
            Self::Absent => None,
        }
    }
}

/// Inspect the native profile and determine whether its signer is available.
///
/// # Errors
///
/// Passes through profile inspection errors: `profile-partial` for incomplete or
/// unreadable profile data, `credential-required` when the supplied credential or
/// signer fails, and `interrupted` on cancellation.
pub fn inspect_profile(path: &Path, passphrase: Option<&str>) -> Result<ProfileState, Error> {
    let mut processes = Processes::new(path.parent().unwrap_or(Path::new("/tmp")));
    if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
        processes.variables.insert("SSH_AUTH_SOCK".into(), socket);
    }
    inspect_profile_with(path, passphrase, &processes)
}

pub(crate) fn inspect_profile_with(
    path: &Path,
    passphrase: Option<&str>,
    processes: &Processes,
) -> Result<ProfileState, Error> {
    processes.check_cancelled()?;
    if !path.exists() {
        return Ok(ProfileState::Absent);
    }
    let home = Home::load(path).map_err(|_| partial())?;
    let config = Config::load(&home.config()).map_err(|_| partial())?;
    let keystore = Keystore::new(&home.keys());
    let public = keystore
        .public_key()
        .map_err(|_| partial())?
        .ok_or_else(partial)?;
    let encrypted = keystore.is_encrypted().map_err(|_| partial())?;
    let signer = if encrypted {
        if let Some(passphrase) = passphrase {
            if !keystore
                .is_valid_passphrase(&passphrase.to_owned().into())
                .map_err(|_| partial())?
            {
                return Err(Error::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "The supplied Radicle credential does not unlock the existing identity.",
                ));
            }
            exercise_signer(
                &SigningKey::load(&keystore, Some(passphrase.to_owned().into())).map_err(|_| {
                    Error::new(
                        crate::report::ErrorCode::CredentialRequired,
                        "The supplied Radicle credential could not load the existing signer.",
                    )
                })?,
            )?;
            SignerState::Active
        } else if agent_can_sign(&public, processes)? {
            SignerState::Active
        } else {
            SignerState::Locked
        }
    } else {
        exercise_signer(&SigningKey::load(&keystore, None).map_err(|_| partial())?)?;
        SignerState::Active
    };
    Ok(ProfileState::Ready(ProfileInfo {
        path: home.path().to_path_buf(),
        alias: config.alias().to_string(),
        did: ::radicle::identity::Did::from(public).to_string(),
        encrypted,
        signer,
    }))
}

fn agent_can_sign(
    public: &::radicle::crypto::PublicKey,
    processes: &Processes,
) -> Result<bool, Error> {
    let signer = NativeSigner::agent(public, processes)?;
    if signer.socket.is_none() {
        return Ok(false);
    }
    signer.agent_sign(b"weforge signer probe").map(|_| true)
}

// A scoped native signer with one deadline for connect/write/read. It uses the
// SSH agent's Ed25519 signing request, never private-key export or agent mutation.
pub(crate) struct NativeSigner {
    public: ::radicle::crypto::VerifyingKey,
    key: Option<SigningKey>,
    socket: Option<PathBuf>,
    stop: conventions::Stop,
    timeout: std::time::Duration,
}
impl AsRef<::radicle::crypto::PublicKey> for NativeSigner {
    fn as_ref(&self) -> &::radicle::crypto::PublicKey {
        self.public.public_key()
    }
}
impl AsRef<::radicle::crypto::VerifyingKey> for NativeSigner {
    fn as_ref(&self) -> &::radicle::crypto::VerifyingKey {
        &self.public
    }
}
impl ::radicle::crypto::signature::KeypairRef for NativeSigner {
    type VerifyingKey = ::radicle::crypto::VerifyingKey;
}
impl ::radicle::crypto::signature::Signer<::radicle::crypto::Signature> for NativeSigner {
    fn try_sign(
        &self,
        message: &[u8],
    ) -> Result<::radicle::crypto::Signature, ::radicle::crypto::signature::Error> {
        if let Some(key) = &self.key {
            return key.try_sign(message);
        }
        self.agent_sign(message)
            .map_err(::radicle::crypto::signature::Error::from_source)
    }
}
impl NativeSigner {
    /// The Ed25519 public key selected by the native profile.  The client uses
    /// this only to construct an SSHSIG envelope; private material never leaves
    /// the native signer.
    pub(crate) fn public_key_bytes(&self) -> [u8; 32] {
        let mut key = [0; 32];
        key.copy_from_slice(self.public.public_key().as_ref());
        key
    }

    /// Sign a caller supplied SSHSIG preimage without extending its absolute
    /// deadline.  This is intentionally narrower than exposing a key file or
    /// an SSH-agent protocol to the seed client.
    pub(crate) fn sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<[u8; 64], Error> {
        self.check(deadline)?;
        let signature = if let Some(key) = &self.key {
            key.try_sign(message).map_err(|_| {
                Error::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "The native signer could not sign the seed request.",
                )
            })?
        } else {
            self.agent_sign_before(message, deadline)?
        };
        self.check(deadline)?;
        Ok(signature.to_bytes())
    }
    fn agent(public: &::radicle::crypto::PublicKey, processes: &Processes) -> Result<Self, Error> {
        Ok(Self {
            public: public.try_into().map_err(|_| partial())?,
            key: None,
            socket: processes
                .variables
                .get(std::ffi::OsStr::new("SSH_AUTH_SOCK"))
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            stop: processes.stop.clone(),
            timeout: processes.probe_timeout,
        })
    }
    fn check(&self, deadline: std::time::Instant) -> Result<(), Error> {
        crate::process::cancellation(&self.stop)?;
        if std::time::Instant::now() >= deadline {
            return Err(Error::new(
                crate::report::ErrorCode::CredentialRequired,
                "SSH-agent signing exceeded its execution deadline. Unlock a responsive signer or supply RAD_PASSPHRASE, then resume.",
            ));
        }
        Ok(())
    }
    fn agent_sign(&self, message: &[u8]) -> Result<::radicle::crypto::Signature, Error> {
        self.agent_sign_before(message, std::time::Instant::now() + self.timeout)
    }
    #[expect(
        clippy::too_many_lines,
        reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
    )]
    fn agent_sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<::radicle::crypto::Signature, Error> {
        use ::radicle::crypto::signature::Verifier;
        use std::{
            io::{Read, Write},
            os::unix::{ffi::OsStrExt, net::UnixStream},
            time::{Duration, Instant},
        };
        fn failed() -> Error {
            Error::new(
                crate::report::ErrorCode::CredentialRequired,
                "SSH-agent signing failed. Unlock the native key or supply RAD_PASSPHRASE, then resume.",
            )
        }
        fn string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Error> {
            let length = u32::try_from(bytes.len()).map_err(|_| failed())?;
            out.extend_from_slice(&length.to_be_bytes());
            out.extend_from_slice(bytes);
            Ok(())
        }
        fn field<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
            let length = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
            let value = data.get(4..4 + length)?;
            *data = data.get(4 + length..)?;
            Some(value)
        }

        self.check(deadline)?;
        let path = self
            .socket
            .as_ref()
            .ok_or_else(failed)?
            .as_os_str()
            .as_bytes();
        let address = crate::platform::unix_socket_address(path).ok_or_else(failed)?;
        let socket = UnixStream::from(
            rustix::net::socket(
                rustix::net::AddressFamily::UNIX,
                rustix::net::SocketType::STREAM,
                None,
            )
            .map_err(|_| failed())?,
        );
        socket.set_nonblocking(true).map_err(|_| failed())?;
        rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC).map_err(|_| failed())?;
        let connected = match rustix::net::connect(&socket, &address) {
            Ok(()) => true,
            Err(rustix::io::Errno::INPROGRESS) => false,
            Err(_) => return Err(failed()),
        };
        let wait = |events| -> Result<(), Error> {
            self.check(deadline)?;
            let delay = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            let timeout = rustix::event::Timespec::try_from(delay).map_err(|_| failed())?;
            match rustix::event::poll(
                &mut [rustix::event::PollFd::new(&socket, events)],
                Some(&timeout),
            ) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(_) => return Err(failed()),
            }
            self.check(deadline)
        };
        if !connected {
            wait(rustix::event::PollFlags::OUT)?;
            if socket.take_error().map_err(|_| failed())?.is_some() {
                return Err(failed());
            }
        }

        let mut key = Vec::new();
        string(&mut key, b"ssh-ed25519")?;
        string(&mut key, self.public.public_key().as_ref())?;
        let mut request = vec![13];
        string(&mut request, &key)?;
        string(&mut request, message)?;
        request.extend_from_slice(&0u32.to_be_bytes());
        let mut wire = Vec::new();
        string(&mut wire, &request)?;
        let mut remaining = wire.as_slice();
        while !remaining.is_empty() {
            self.check(deadline)?;
            match (&socket).write(remaining) {
                Ok(0) => return Err(failed()),
                Ok(n) => remaining = &remaining[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    wait(rustix::event::PollFlags::OUT)?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(failed()),
            }
        }
        let read = |buffer: &mut [u8]| -> Result<(), Error> {
            let mut offset = 0;
            while offset < buffer.len() {
                self.check(deadline)?;
                match (&socket).read(&mut buffer[offset..]) {
                    Ok(0) => return Err(failed()),
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        wait(rustix::event::PollFlags::IN)?;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return Err(failed()),
                }
            }
            Ok(())
        };
        let mut length = [0; 4];
        read(&mut length)?;
        let length = u32::from_be_bytes(length) as usize;
        if length > 4096 {
            return Err(failed());
        }
        let mut response = vec![0; length];
        read(&mut response)?;

        let mut response = response.as_slice();
        if response.first() != Some(&14) {
            return Err(failed());
        }
        response = &response[1..];
        let mut signature = field(&mut response).ok_or_else(failed)?;
        if !response.is_empty() || field(&mut signature) != Some(b"ssh-ed25519".as_slice()) {
            return Err(failed());
        }
        let bytes: [u8; 64] = field(&mut signature)
            .ok_or_else(failed)?
            .try_into()
            .map_err(|_| failed())?;
        if !signature.is_empty() {
            return Err(failed());
        }
        let signature = ::radicle::crypto::Signature::from(bytes);
        self.public
            .verify(message, &signature)
            .map_err(|_| failed())?;
        // Closing the connection also cancels any outstanding transport operation.
        let _ = socket.shutdown(std::net::Shutdown::Both);
        Ok(signature)
    }
}

/// Create and authenticate a new native Radicle identity.
///
/// # Errors
///
/// Returns `profile-partial` if the profile already exists or is absent after
/// authentication, `state-conflict` for a relative or non-UTF-8 Radicle executable
/// path, `invalid-input` for an invalid native alias, and `credential-required` if
/// native authentication fails. Passes through process execution and profile
/// inspection errors.
pub fn authenticate_new(
    processes: &Processes,
    rad: &Path,
    path: &Path,
    alias: &str,
    passphrase: Option<&str>,
) -> Result<ProfileInfo, Error> {
    if path.exists() {
        return Err(partial());
    }
    if !rad.is_absolute() {
        return Err(Error::new(
            crate::report::ErrorCode::StateConflict,
            "Native authentication requires the discovered absolute rad path.",
        ));
    }
    Alias::from_str(alias).map_err(|error| {
        Error::new(
            crate::report::ErrorCode::InvalidInput,
            format!("Invalid native identity alias: {error}."),
        )
    })?;
    let program = rad.to_str().ok_or_else(|| {
        Error::new(
            crate::report::ErrorCode::StateConflict,
            "Radicle path is not UTF-8.",
        )
    })?;
    let mut native = Processes::new(path.parent().unwrap_or(Path::new("/")));
    native.variables = processes.variables.clone();
    native.stop = processes.stop.clone();
    native.probe_timeout = processes.probe_timeout;
    native
        .variables
        .insert("RAD_HOME".into(), path.as_os_str().to_owned());
    let input = format!("{}\n", passphrase.unwrap_or_default());
    let output = native.execute_with_input(
        path.parent().unwrap_or(Path::new("/")),
        program,
        &["auth", "--stdin", "--alias", alias],
        std::time::Duration::from_secs(60),
        input.as_bytes(),
    )?;
    if !output.status.success() {
        return Err(Error::new(
            crate::report::ErrorCode::CredentialRequired,
            "Native rad auth could not create and authenticate the Radicle identity.",
        ));
    }
    inspect_profile_with(path, passphrase, processes)?
        .ready()
        .ok_or_else(partial)
}

fn exercise_signer(signer: &SigningKey) -> Result<(), Error> {
    signer
        .try_sign(b"weforge signer probe")
        .map(|_| ())
        .map_err(|_| {
            Error::new(
                crate::report::ErrorCode::CredentialRequired,
                "The native signer could not sign.",
            )
        })
}

fn partial() -> Error {
    Error::new(
        crate::report::ErrorCode::ProfilePartial,
        "The native Radicle profile is unreadable or partial; repair it with native Radicle tools and run the command again.",
    )
}

use crate::{setup::Environment, state};
use ::radicle::{
    identity::{Did, RepoId, Visibility},
    node::policy::{self, Scope},
    storage::{ReadRepository, git::Repository},
};

fn native_error(error: impl std::fmt::Display) -> Error {
    // Native errors can include paths, but never include secret key material.
    state::conflict(&format!(
        "Native repository readback or mutation failed: {error}. Inspect the repository with rad inspect, correct the problem and run the command again."
    ))
}

pub(crate) fn profile_signer(path: &Path, env: &Environment) -> Result<NativeSigner, Error> {
    if !path.exists() {
        return Err(Error::new(
            crate::report::ErrorCode::MissingPrerequisite,
            format!(
                "No Radicle identity exists at {}; removal is signed by a delegate's key.",
                path.display()
            ),
        ));
    }
    let home = Home::load(path).map_err(|_| partial())?;
    let info = inspect_profile_with(path, env.passphrase.as_deref(), &env.processes)?
        .ready()
        .ok_or_else(partial)?;
    prepared_signer(&home, info.encrypted, env)
}

fn prepared_signer(home: &Home, encrypted: bool, env: &Environment) -> Result<NativeSigner, Error> {
    let keys = Keystore::new(&home.keys());
    let public = keys
        .public_key()
        .map_err(native_error)?
        .ok_or_else(partial)?;
    let mut signer = NativeSigner::agent(&public, &env.processes)?;
    if !encrypted || env.passphrase.is_some() {
        signer.key = Some(
            SigningKey::load(
                &keys,
                env.passphrase.clone().filter(|_| encrypted).map(Into::into),
            )
            .map_err(native_error)?,
        );
    }
    signer
        .try_sign(b"weforge repository readiness")
        .map_err(|_| {
            env.processes.check_cancelled().err().unwrap_or_else(|| {
                Error::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "The Radicle key cannot sign. Supply RAD_PASSPHRASE or unlock it with rad auth and run the command again.",
                )
            })
        })?;
    Ok(signer)
}

/// A Radicle repository in the profile's storage, as `weforge init` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRepository {
    /// The identity document's project name, description and default
    /// branch: the inputs that, with the sole delegate, hash to the RID.
    pub name: String,
    pub description: String,
    pub default_branch: String,
    /// Whether the identity document makes the repository public.
    pub public: bool,
    /// The delegates' DIDs, `did:key:…`, in the document's order.
    pub delegates: Vec<String>,
    /// Whether the profile's key has signed refs in the repository. `rad init`
    /// signs them last and writes no other namespace: an unsigned creation
    /// is interrupted only when no other identity's refs are present.
    pub signed: bool,
    /// Whether any ref belongs to a namespace other than the profile's key.
    /// Such storage came from the network, never from interrupted `rad init`.
    pub others: bool,
}

/// What the profile's storage holds at a RID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageState {
    /// No profile, or no directory for the RID.
    Absent,
    /// A directory for the RID that Git cannot open as a repository; the
    /// detail is Git's message. Never an interrupted `rad init`, which
    /// creates the Git repository first.
    Unopenable(String),
    /// A Git repository for the RID whose Radicle repository or identity
    /// document cannot be read; the detail is the library's message.
    /// `signed` and `others` are read through Git independently of the
    /// document. `rad init` writes no other namespace: storage with another
    /// identity's refs is never an interrupted creation.
    Unreadable {
        detail: String,
        signed: bool,
        others: bool,
    },
    Present(StoredRepository),
}

/// The profile's identity as a DID, read from its public key without
/// unlocking the key. `None` when there is no profile at `profile`.
///
/// # Errors
///
/// Returns `profile-partial` when the profile exists but its public key
/// cannot be read.
pub fn profile_did(profile: &Path) -> Result<Option<String>, Error> {
    if !profile.try_exists().map_err(|_| partial())? {
        return Ok(None);
    }
    let home = Home::load(profile).map_err(|_| partial())?;
    let public = Keystore::new(&home.keys())
        .public_key()
        .map_err(|_| partial())?
        .ok_or_else(partial)?;
    Ok(Some(Did::from(public).to_string()))
}

/// Read `rid`'s identity document, this profile's signed refs and the presence
/// of other identities' namespaces from the profile's storage.
///
/// # Errors
///
/// Returns `invalid-input` for an RID that is not canonical and
/// `profile-partial` for an unreadable profile. A directory whose repository
/// or identity document cannot be read is [`StorageState::Unreadable`], not
/// an error: `init` decides what it means.
pub fn stored_repository(profile: &Path, rid: &str) -> Result<StorageState, Error> {
    let rid = parse_rid(rid)?;
    if !profile.try_exists().map_err(|_| partial())? {
        return Ok(StorageState::Absent);
    }
    let home = Home::load(profile).map_err(|_| partial())?;
    let path = home
        .storage()
        .join(rid.to_string().trim_start_matches("rad:"));
    if !path
        .try_exists()
        .map_err(|error| storage_error(&rid, error))?
    {
        return Ok(StorageState::Absent);
    }
    let key = Keystore::new(&home.keys())
        .public_key()
        .map_err(|_| partial())?
        .ok_or_else(partial)?;
    // This identity's signed refs, read through Git on their own, so that a
    // repository whose Radicle layer cannot be read is still known to be
    // signed or not.
    let raw = match ::radicle::git::raw::Repository::open_bare(&path) {
        Ok(raw) => raw,
        Err(error) => return Ok(StorageState::Unopenable(error.to_string())),
    };
    let signed = match raw.find_reference(&format!("refs/namespaces/{key}/refs/rad/sigrefs")) {
        Ok(_) => true,
        Err(error) if error.code() == ::radicle::git::raw::ErrorCode::NotFound => false,
        Err(error) => return Err(storage_error(&rid, error)),
    };
    let local = key.to_string();
    let mut others = false;
    for reference in raw
        .references_glob("refs/namespaces/*")
        .map_err(|error| storage_error(&rid, error))?
    {
        let reference = reference.map_err(|error| storage_error(&rid, error))?;
        if let Some(namespace) = reference
            .name_bytes()
            .strip_prefix(b"refs/namespaces/")
            .and_then(|name| name.split(|byte| *byte == b'/').next())
            && namespace != local.as_bytes()
        {
            others = true;
            break;
        }
    }
    drop(raw);
    let repository = match Repository::open(&path, rid) {
        Ok(repository) => repository,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
                others,
            });
        }
    };
    let doc = match repository.identity_doc() {
        Ok(doc) => doc.doc,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
                others,
            });
        }
    };
    let project = match doc.project() {
        Ok(project) => project,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
                others,
            });
        }
    };
    Ok(StorageState::Present(StoredRepository {
        name: project.name().to_string(),
        description: project.description().to_string(),
        default_branch: project.default_branch().to_string(),
        public: matches!(doc.visibility(), Visibility::Public),
        delegates: doc
            .delegates()
            .as_ref()
            .iter()
            .map(ToString::to_string)
            .collect(),
        signed,
        others,
    }))
}

/// The RID `rad init --public` creates for a project with this name,
/// description and default branch by the identity `did`: the object ID of the
/// initial identity document, as `radicle::rad::init` and `Repository::init`
/// compute it. Nothing in the document varies between runs.
///
/// # Errors
///
/// Returns `invalid-input` when the name, description or branch breaks
/// Radicle's project rules, or `did` is not a `did:key:…`.
pub fn would_be_rid(
    name: &str,
    description: &str,
    default_branch: &str,
    did: &str,
) -> Result<String, Error> {
    let invalid = |message: String| Error::new(crate::report::ErrorCode::InvalidInput, message);
    let name = ::radicle::identity::project::ProjectName::from_str(name).map_err(|error| {
        invalid(format!(
            "{name:?} is not a valid Radicle repository name: {error}."
        ))
    })?;
    let branch = ::radicle::git::fmt::RefString::try_from(default_branch).map_err(|error| {
        invalid(format!(
            "{default_branch:?} is not a valid branch name: {error}."
        ))
    })?;
    let project = ::radicle::identity::project::Project::new(name, description.to_owned(), branch)
        .map_err(|errors| {
            invalid(format!(
                "The repository's project payload is invalid: {}.",
                errors
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    let did = Did::from_str(did).map_err(|_| invalid(format!("{did:?} is not a did:key.")))?;
    let doc = ::radicle::identity::Doc::initial(project, did, Visibility::Public);
    let (oid, _) = doc
        .encode()
        .map_err(|e| invalid(format!("The identity document cannot be encoded: {e}.")))?;
    Ok(RepoId::from(oid).to_string())
}

/// Seed `rid` with scope `all`, as `rad seed <rid>` does, unless the node's
/// policy already allows it. Returns whether the policy changed.
///
/// # Errors
///
/// Returns `invalid-input` for an RID that is not canonical, `profile-partial`
/// for an unreadable profile, and `state-conflict` when the policy blocks
/// `rid` or the policy store cannot be read or written.
pub fn ensure_seeded(profile: &Path, rid: &str) -> Result<bool, Error> {
    let rid = parse_rid(rid)?;
    let home = Home::load(profile).map_err(|_| partial())?;
    let mut store = home.policies_mut().map_err(|e| policy_error(&rid, e))?;
    match store
        .seed_policy(&rid)
        .map_err(|e| policy_error(&rid, e))?
        .map(|seed| seed.policy)
    {
        Some(policy::SeedingPolicy::Allow { .. }) => Ok(false),
        Some(policy::SeedingPolicy::Block) => Err(Error::new(
            crate::report::ErrorCode::StateConflict,
            format!(
                "The node's seeding policy blocks {rid}. Seed it with rad seed {rid}, then run weforge init again."
            ),
        )),
        None => {
            store
                .seed(&rid, Scope::All)
                .map_err(|e| policy_error(&rid, e))?;
            Ok(true)
        }
    }
}

/// Check a repository name against Radicle's project-name rules.
///
/// # Errors
///
/// Returns `invalid-input` naming the rule the name breaks.
pub fn validate_name(name: &str) -> Result<(), Error> {
    ::radicle::identity::project::ProjectName::from_str(name)
        .map(|_| ())
        .map_err(|error| {
            Error::new(
                crate::report::ErrorCode::InvalidInput,
                format!("{name:?} is not a valid Radicle repository name: {error}."),
            )
        })
}

/// Check a repository description against Radicle's project rules.
///
/// # Errors
///
/// Returns `invalid-input` when the description is longer than Radicle allows.
pub fn validate_description(description: &str) -> Result<(), Error> {
    if description.len() > ::radicle::identity::doc::MAX_STRING_LENGTH {
        return Err(Error::new(
            crate::report::ErrorCode::InvalidInput,
            format!(
                "A Radicle repository description is at most {} bytes.",
                ::radicle::identity::doc::MAX_STRING_LENGTH
            ),
        ));
    }
    Ok(())
}

fn parse_rid(rid: &str) -> Result<RepoId, Error> {
    registry_api::canonical_rid(rid)
        .and_then(|rid| RepoId::from_str(&rid.to_string()).ok())
        .ok_or_else(|| {
            Error::new(
                crate::report::ErrorCode::InvalidInput,
                "Repository ID must be a canonical rad:z… identifier.",
            )
        })
}

fn storage_error(rid: &RepoId, error: impl std::fmt::Display) -> Error {
    Error::new(
        crate::report::ErrorCode::StateConflict,
        format!(
            "The Radicle storage of {rid} cannot be read: {error}. Inspect it with rad inspect {rid}."
        ),
    )
}

fn policy_error(rid: &RepoId, error: impl std::fmt::Display) -> Error {
    Error::new(
        crate::report::ErrorCode::StateConflict,
        format!("The node's seeding policy for {rid} cannot be read or written: {error}."),
    )
}

/// How long `rad init` may take: it pushes the current branch into storage.
const RAD_INIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// How much of `rad init`'s own message a report carries.
const RAD_INIT_MESSAGE_CHARS: usize = 500;

/// Create a public Radicle repository from the Git repository at `root` with
/// the native `rad init --public --no-seed`. Its default branch is the
/// current branch, as `rad init` chooses by default; it neither seeds nor adds
/// the repository to the node's inventory, so nothing is announced until the
/// seed accepts registration.
///
/// # Errors
///
/// Returns `tool-failed` carrying `rad init`'s own message when it fails,
/// `state-conflict` for a non-UTF-8 `rad` path, and passes through process
/// errors (`missing-prerequisite`, `tool-failed`, `interrupted`).
pub fn rad_init(
    processes: &Processes,
    rad: &Path,
    root: &Path,
    name: &str,
    description: &str,
    passphrase: Option<&str>,
) -> Result<(), Error> {
    run_rad_init(
        processes,
        rad,
        root,
        &[
            "init",
            "--public",
            "--no-seed",
            "--name",
            name,
            "--description",
            description,
            "--no-confirm",
        ],
        passphrase,
    )
}

/// Attach the Git repository at `root` to `rid`, already in storage, with
/// `rad init --existing`.
///
/// # Errors
///
/// As for [`rad_init`].
pub fn rad_init_existing(
    processes: &Processes,
    rad: &Path,
    root: &Path,
    rid: &str,
    passphrase: Option<&str>,
) -> Result<(), Error> {
    run_rad_init(
        processes,
        rad,
        root,
        &["init", "--existing", rid, "--no-confirm"],
        passphrase,
    )
}

/// Remove `rid` from the profile's storage as `rad clean <rid>` does: a
/// repository this identity has not signed goes, one it has signed stays.
/// `init` runs it on the repository an interrupted `rad init` left behind,
/// before running `rad init` again.
///
/// # Errors
///
/// As for [`rad_init`], with `rad clean`'s own message.
pub fn rad_clean(processes: &Processes, rad: &Path, root: &Path, rid: &str) -> Result<(), Error> {
    run_rad_init(processes, rad, root, &["clean", rid, "--no-confirm"], None)
}

/// Report a failed native command's diagnostic from trimmed stderr when it is
/// non-empty, otherwise from trimmed stdout, sanitized and bounded.
fn run_rad_init(
    processes: &Processes,
    rad: &Path,
    root: &Path,
    args: &[&str],
    passphrase: Option<&str>,
) -> Result<(), Error> {
    // The failure message names the subcommand, `rad init` or `rad clean`.
    let command = format!("rad {}", args.first().copied().unwrap_or_default());
    let program = rad.to_str().ok_or_else(|| {
        Error::new(
            crate::report::ErrorCode::StateConflict,
            "Radicle path is not UTF-8.",
        )
    })?;
    let output = match passphrase {
        Some(passphrase) => processes.execute_with_variable(
            root,
            program,
            args,
            RAD_INIT_TIMEOUT,
            std::ffi::OsStr::new("RAD_PASSPHRASE"),
            std::ffi::OsStr::new(passphrase),
        ),
        None => processes.execute(root, program, args, RAD_INIT_TIMEOUT),
    }?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = output.stderr.trim();
    let diagnostic = if stderr.is_empty() {
        output.stdout.trim()
    } else {
        stderr
    };
    let message: String = crate::report::sanitize(diagnostic)
        .chars()
        .take(RAD_INIT_MESSAGE_CHARS)
        .collect();
    Err(Error::new(
        crate::report::ErrorCode::ToolFailed,
        if message.is_empty() {
            format!("{command} failed ({}).", output.status)
        } else {
            format!("{command} failed: {message}")
        },
    ))
}
