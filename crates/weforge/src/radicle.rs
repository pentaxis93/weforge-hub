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
        "The native Radicle profile is unreadable or partial; preserve it and repair it with native Radicle tools before resuming.",
    )
}

/// Validate the native DID, retaining its exact encoded public key for Git email.
pub(crate) fn git_email_key(did: &str) -> Result<&str, Error> {
    let parsed = ::radicle::identity::Did::from_str(did).map_err(|_| {
        Error::new(
            crate::report::ErrorCode::StateConflict,
            "Invalid recorded native DID; restore the original profile and journal.",
        )
    })?;
    if parsed.to_string() != did {
        return Err(Error::new(
            crate::report::ErrorCode::StateConflict,
            "Recorded native DID is not canonical.",
        ));
    }
    did.strip_prefix("did:key:").ok_or_else(|| {
        Error::new(
            crate::report::ErrorCode::StateConflict,
            "Native DID has no did:key: prefix.",
        )
    })
}

use crate::{
    setup::{Boundary, Environment},
    state::{self, FileIdentity, Origin, Setup, Transition},
};
use ::radicle::{
    crypto::Signer as _,
    git::{self, UserInfo},
    identity::{Did, Doc, Project, RepoId, Visibility, doc::RawDoc},
    node::policy::{self, Scope},
    storage::{
        ReadRepository, SignRepository, ValidateRepository, WriteRepository,
        git::{Repository, Storage},
    },
};
use std::{fs, os::unix::fs::DirBuilderExt};

fn native_error(error: impl std::fmt::Display) -> Error {
    // Native errors can include paths, but never include secret key material.
    state::conflict(&format!(
        "Native repository readback or mutation failed: {error}. Preserve the recorded storage and inspect it with native Radicle tools before resuming."
    ))
}
fn required<'a>(value: Option<&'a str>, name: &str) -> Result<&'a str, Error> {
    value.ok_or_else(|| state::conflict(&format!("Missing recorded {name}.")))
}
fn profile(setup: &Setup) -> Result<Home, Error> {
    let path = setup
        .profile
        .as_ref()
        .ok_or_else(|| state::conflict("Missing recorded native profile."))?;
    state::plain_path(path)?;
    Home::load(path).map_err(native_error)
}
fn signer(setup: &Setup, env: &Environment) -> Result<NativeSigner, Error> {
    let home = profile(setup)?;
    let info = inspect_profile_with(home.path(), env.passphrase.as_deref(), &env.processes)?
        .ready()
        .ok_or_else(partial)?;
    if Some(&info.did) != setup.did.as_ref() || setup.profile.as_ref() != Some(&info.path) {
        return Err(state::conflict(
            "Native profile differs from the recorded creator.",
        ));
    }
    prepared_signer(&home, info.encrypted, env)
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
                    "Unlock the recorded native signer before resuming.",
                )
            })
        })?;
    Ok(signer)
}

/// Prepare the recorded creator key for one foreground seed request.  This
/// preserves profile/key selection and any protected-key handling already used
/// by local readiness; callers receive no serializable key material.
pub(crate) fn prepare_seed_signer(setup: &Setup, env: &Environment) -> Result<NativeSigner, Error> {
    signer(setup, env)
}
fn saved_doc(setup: &Setup) -> Result<Doc, Error> {
    let bytes = setup
        .prepared_identity
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| state::conflict("Missing canonical native identity bytes."))?;
    let doc = RawDoc::from_json(bytes.as_bytes())
        .and_then(RawDoc::verified)
        .map_err(native_error)?;
    let (oid, encoded) = doc.encode().map_err(native_error)?;
    if encoded != bytes.as_bytes() || Some(RepoId::from(oid).to_string()) != setup.rid {
        return Err(state::conflict(
            "Recorded identity bytes and RID differ; restore the original journal.",
        ));
    }
    verify_access(&doc, setup)?;
    Ok(doc)
}
fn private_access(doc: &Doc, setup: &Setup) -> Result<(), Error> {
    let creator =
        Did::from_str(required(setup.did.as_deref(), "creator")?).map_err(native_error)?;
    if !doc.delegates().is_only(&creator)
        || doc.threshold() != 1
        || !matches!(doc.visibility(), Visibility::Private { allow } if allow.iter().all(|did| did == &creator))
    {
        return Err(state::conflict(
            "Native visibility or delegation changed. Preserve the owner's access choices; this setup cannot claim its original creator-only private readiness.",
        ));
    }
    Ok(())
}
fn public_access(doc: &Doc, setup: &Setup) -> Result<(), Error> {
    let creator =
        Did::from_str(required(setup.did.as_deref(), "creator")?).map_err(native_error)?;
    if !doc.delegates().is_only(&creator)
        || doc.threshold() != 1
        || !matches!(doc.visibility(), Visibility::Public)
    {
        return Err(state::conflict(
            "Native public visibility or delegation changed; this setup cannot claim public local readiness.",
        ));
    }
    Ok(())
}
fn verify_access(doc: &Doc, setup: &Setup) -> Result<(), Error> {
    if setup.choices.private {
        private_access(doc, setup)
    } else {
        public_access(doc, setup)
    }
}
fn repository_paths(setup: &Setup) -> Result<(PathBuf, PathBuf, PathBuf, PathBuf), Error> {
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    let storage = profile(setup)?.storage();
    state::plain_path(&storage)?;
    let staging = storage.join(format!(".weforge-{}", setup.id));
    let leaf = rid.to_string().trim_start_matches("rad:").to_owned();
    Ok((storage.join(&leaf), staging.join(&leaf), staging, storage))
}
fn check_worktree(setup: &Setup) -> Result<(), Error> {
    for (path, expected) in [
        (&setup.path, &setup.directory),
        (&setup.path.join(".git"), &setup.git_directory),
    ] {
        state::plain_path(path)?;
        if Some(FileIdentity::read(path)?) != *expected {
            return Err(state::conflict(
                "The owned working copy or Git directory was replaced.",
            ));
        }
    }
    state::plain_path(&setup.path.join(".git/config"))
}
fn verify_storage(setup: &Setup, path: &Path) -> Result<(), Error> {
    state::plain_path(path)?;
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    let repo = Repository::open(path, rid).map_err(native_error)?;
    let identity = repo.identity().map_err(native_error)?;
    let expected = saved_doc(setup)?;
    if identity.root().doc.encode().map_err(native_error)?.1
        != expected.encode().map_err(native_error)?.1
    {
        return Err(state::conflict(
            "Native identity root does not match the recorded private document.",
        ));
    }
    verify_access(identity.doc(), setup)?;
    verify_access(&repo.identity_doc().map_err(native_error)?.doc, setup)?;
    if !repo.validate().map_err(native_error)?.0.is_empty() {
        return Err(state::conflict(
            "Native signed references or identity validation failed.",
        ));
    }
    let key = git_email_key(required(setup.did.as_deref(), "creator")?)?;
    let branch = required(setup.branch.as_deref(), "branch")?;
    let initial =
        git::raw::Oid::from_str(required(setup.initial_commit.as_deref(), "initial commit")?)
            .map_err(native_error)?;
    let head = repo
        .raw()
        .refname_to_id(&format!("refs/namespaces/{key}/refs/heads/{branch}"))
        .map_err(native_error)?;
    repo.raw().find_commit(initial).map_err(native_error)?;
    if head != initial
        && !repo
            .raw()
            .graph_descendant_of(head, initial)
            .map_err(native_error)?
    {
        return Err(state::conflict(
            "Native storage no longer contains the initial commit on the creator branch.",
        ));
    }
    Ok(())
}
fn initialize_storage(
    setup: &mut Setup,
    env: &mut Environment,
    staging: &Path,
) -> Result<(), Error> {
    let signer = signer(setup, env)?;
    let info = UserInfo {
        alias: Alias::from_str(&setup.choices.alias).map_err(native_error)?,
        key: *signer.public_key(),
    };
    let (_, prepared, _, _) = repository_paths(setup)?;
    if !state::exists(&prepared)? {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&prepared)
            .map_err(|e| state::io_error(&e))?;
        state::sync_dir(staging)?;
        setup.native_directory = Some(FileIdentity::read(&prepared)?);
        setup.save()?;
    }
    check_staging(setup, staging, &prepared)?;
    env.checkpoint(Boundary::NativeDirectoryPrepared, setup)?;
    let storage = Storage::open(staging, info).map_err(native_error)?;
    let doc = saved_doc(setup)?;
    // Lower-level native init consumes the exact saved document. Unlike rad::init,
    // this does not invoke an unbounded Git child inheriting the operator's HOME.
    let (repo, identity) = Repository::init(&doc, &storage, &signer).map_err(|e| {
        env.processes
            .check_cancelled()
            .err()
            .unwrap_or_else(|| native_error(e))
    })?;
    env.checkpoint(Boundary::NativeIdentityInitialized, setup)?;
    check_worktree(setup)?;
    let namespace = format!(
        "{}:refs/namespaces/{}/refs/heads/{}",
        required(setup.initial_commit.as_deref(), "initial commit")?,
        signer.public_key(),
        required(setup.branch.as_deref(), "branch")?
    );
    let output = env.processes.git(
        repo.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            setup
                .path
                .to_str()
                .ok_or_else(|| state::conflict("Project path is not UTF-8."))?,
            &namespace,
        ],
    )?;
    if !output.status.success() {
        return Err(state::conflict(
            "Could not transfer the initial commit into owned native staging storage.",
        ));
    }
    repo.set_remote_identity_root_to(signer.public_key(), identity)
        .map_err(native_error)?;
    repo.set_identity_head_to(identity).map_err(native_error)?;
    repo.set_canonical_symbolic_refs("WeForge private initialization")
        .map_err(native_error)?;
    repo.set_default_branch_to_canonical_head()
        .map_err(native_error)?;
    repo.sign_refs(&signer).map_err(|e| {
        env.processes
            .check_cancelled()
            .err()
            .unwrap_or_else(|| native_error(e))
    })?;
    sync_tree(staging)
}
fn sync_tree(path: &Path) -> Result<(), Error> {
    for entry in fs::read_dir(path).map_err(|e| state::io_error(&e))? {
        let entry = entry.map_err(|e| state::io_error(&e))?;
        let kind = entry.file_type().map_err(|e| state::io_error(&e))?;
        if kind.is_dir() {
            sync_tree(&entry.path())?;
        } else if kind.is_file() {
            state::sync_file(&entry.path())?;
        } else {
            return Err(state::conflict(
                "Unexpected link in native staging storage.",
            ));
        }
    }
    state::sync_dir(path)
}

#[expect(
    clippy::too_many_lines,
    reason = "one recovery-sensitive flow, kept in one piece rather than split to meet a line count"
)]
pub(crate) fn ensure_repository(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    check_worktree(setup)?;
    signer(setup, env)?;
    if setup.prepared_identity.is_none() && setup.rid.is_none() {
        let creator =
            Did::from_str(required(setup.did.as_deref(), "creator")?).map_err(native_error)?;
        let project = Project::new(
            setup.name.parse().map_err(native_error)?,
            String::new(),
            git::fmt::RefString::try_from(required(setup.branch.as_deref(), "branch")?)
                .map_err(native_error)?,
        )
        .map_err(|_| state::conflict("Invalid native project name or default branch."))?;
        let visibility = if setup.choices.private {
            Visibility::private([])
        } else {
            Visibility::Public
        };
        let doc = Doc::initial(project, creator, visibility);
        let (oid, bytes) = doc.encode().map_err(native_error)?;
        setup.prepared_identity = Some(serde_json::Value::String(
            String::from_utf8(bytes).map_err(native_error)?,
        ));
        setup.rid = Some(RepoId::from(oid).to_string());
        setup.transition("native_document", Transition::Complete)?;
        env.checkpoint(Boundary::DocumentRecorded, setup)?;
    }
    saved_doc(setup)?;
    let (live, prepared, staging, storage) = repository_paths(setup)?;
    if state::exists(&live)? {
        if setup.native_directory.as_ref() != Some(&FileIdentity::read(&live)?)
            || !setup.transitions.contains_key("native_publish")
        {
            return Err(state::conflict(
                "The native RID already exists outside this setup. The same project name and creator produce the same RID; choose another name for a new project.",
            ));
        }
        verify_storage(setup, &live)?;
        if !setup.complete("native_publish") {
            state::sync_dir(&staging)?;
            state::sync_dir(&storage)?;
        }
        setup.transition("native_publish", Transition::Complete)?;
    } else {
        if setup.complete("native_publish")
            || setup.transitions.contains_key("native_publish") && !state::exists(&prepared)?
        {
            return Err(state::conflict(
                "Published native repository is missing; restore the recorded storage. Initialization will not be repeated.",
            ));
        }
        if state::exists(&staging)? {
            if setup.native_staging.as_ref() != Some(&FileIdentity::read(&staging)?) {
                return Err(state::conflict(
                    "Native staging storage has unknown ownership; preserve and inspect it.",
                ));
            }
        } else {
            if setup.transitions.contains_key("native_staging") {
                return Err(state::conflict(
                    "Recorded native staging disappeared; inspect it before resuming.",
                ));
            }
            setup.transition("native_staging", Transition::Intent)?;
            state::private_dir(&storage)?;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&staging)
                .map_err(|e| state::io_error(&e))?;
            state::sync_dir(&storage)?;
            setup.native_staging = Some(FileIdentity::read(&staging)?);
            setup.transition("native_staging", Transition::Complete)?;
        }
        if setup.transitions.contains_key("native_init") {
            if let Err(readback) = verify_storage(setup, &prepared) {
                if setup.complete("native_init") || setup.transitions.contains_key("native_publish")
                {
                    return Err(readback);
                }
                rebuild_staging(setup, &staging, &prepared, &live)?;
                setup.transition("native_init", Transition::Intent)?;
                let effect = initialize_storage(setup, env, &staging);
                finish_native_effect(
                    setup,
                    env,
                    "native_init",
                    Boundary::ScratchInitialized,
                    effect,
                    |setup, _| verify_prepared(setup, &staging, &prepared),
                )?;
            }
        } else {
            setup.transition("native_init", Transition::Intent)?;
            let effect = initialize_storage(setup, env, &staging);
            finish_native_effect(
                setup,
                env,
                "native_init",
                Boundary::ScratchInitialized,
                effect,
                |setup, _| verify_prepared(setup, &staging, &prepared),
            )?;
        }
        verify_prepared(setup, &staging, &prepared)?;
        if setup.native_staging.as_ref() != Some(&FileIdentity::read(&staging)?) {
            return Err(state::conflict(
                "Native staging parent was replaced; preserve the directories and restore recorded ownership before resuming.",
            ));
        }
        let observed = FileIdentity::read(&prepared)?;
        if setup
            .native_directory
            .as_ref()
            .is_some_and(|id| id != &observed)
        {
            return Err(state::conflict("Prepared native repository was replaced."));
        }
        setup.native_directory = Some(observed);
        setup.transition("native_init", Transition::Complete)?;
        setup.transition("native_publish", Transition::Intent)?;
        let effect = state::publish(&prepared, &live);
        finish_native_effect(
            setup,
            env,
            "native_publish",
            Boundary::StorageRenamed,
            effect,
            |setup, _| {
                if setup.native_directory.as_ref() != Some(&FileIdentity::read(&live)?) {
                    return Err(state::conflict("Published native storage was replaced."));
                }
                verify_storage(setup, &live)?;
                state::sync_dir(&staging)?;
                state::sync_dir(&storage)
            },
        )?;
    }
    ensure_link(setup, env)?;
    ensure_policy(setup, env)?;
    verify_repository(setup, env)
}

fn link_config(setup: &Setup) -> Result<Vec<(String, Vec<String>)>, Error> {
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    let creator =
        Did::from_str(required(setup.did.as_deref(), "creator")?).map_err(native_error)?;
    let url = git::Url::from(rid);
    let branch = required(setup.branch.as_deref(), "branch")?;
    let mut config = vec![
        ("remote.rad.url".into(), vec![url.to_string()]),
        (
            "remote.rad.pushurl".into(),
            vec![url.with_namespace(*creator.as_key()).to_string()],
        ),
        (
            "remote.rad.fetch".into(),
            vec![
                "+refs/heads/*:refs/remotes/rad/*".into(),
                "+refs/tags/*:refs/remotes/rad/tags/*".into(),
            ],
        ),
    ];
    if setup.origin == Origin::Created {
        config.extend([
            ("push.default".into(), vec!["upstream".into()]),
            (format!("branch.{branch}.remote"), vec!["rad".into()]),
            (
                format!("branch.{branch}.merge"),
                vec![format!("refs/heads/{branch}")],
            ),
        ]);
    }
    Ok(config)
}
fn expected_link_message(setup: &Setup) -> Result<String, Error> {
    let entries = link_config(setup)?
        .into_iter()
        .filter(|(key, _)| key.starts_with("remote.rad."))
        .flat_map(|(key, values)| {
            values
                .into_iter()
                .map(move |value| format!("{key}={value}"))
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok(format!(
        "Native working-copy configuration is partial or conflicts with this setup. Expected exactly these owned entries: {entries}. Before resuming, inspect local remote.rad configuration and restore these entries; unrelated Git configuration must remain unchanged."
    ))
}
fn link_matches(setup: &Setup, env: &Environment) -> Result<bool, Error> {
    check_worktree(setup)?;
    let mut forbidden = vec!["remote.rad.push".to_owned(), "remote.rad.mirror".into()];
    if setup.origin == Origin::Created {
        forbidden.extend([
            "remote.pushDefault".into(),
            format!(
                "branch.{}.pushRemote",
                required(setup.branch.as_deref(), "branch")?
            ),
        ]);
    }
    for key in forbidden {
        let out = env
            .processes
            .git(&setup.path, &["config", "--get-all", &key])?;
        if out.status.code() != Some(1) {
            return Err(if setup.origin == Origin::Adopted {
                state::conflict(&expected_link_message(setup)?)
            } else {
                state::conflict(&format!(
                    "Conflicting native push override {key}; preserve it and resolve the working-copy link before resuming."
                ))
            });
        }
    }
    let mut complete = true;
    for (key, mut expected) in link_config(setup)? {
        let out = env
            .processes
            .git(&setup.path, &["config", "--get-all", &key])?;
        if out.status.code() == Some(1) {
            complete = false;
            continue;
        }
        let mut values: Vec<_> = out.stdout.lines().map(str::to_owned).collect();
        if setup.origin == Origin::Adopted {
            values.sort_unstable();
            expected.sort_unstable();
        }
        if !out.status.success() || values != expected {
            return Err(if setup.origin == Origin::Adopted {
                state::conflict(&expected_link_message(setup)?)
            } else {
                state::conflict(&format!(
                    "Native working-copy configuration {key} conflicts with this setup; preserve it and restore the intended recorded link before resuming."
                ))
            });
        }
    }
    Ok(complete)
}
fn configure_adopted_link(setup: &Setup) -> Result<(), Error> {
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    let creator =
        Did::from_str(required(setup.did.as_deref(), "creator")?).map_err(native_error)?;
    let url = git::Url::from(rid);
    let push = url.clone().with_namespace(*creator.as_key());
    let repo = git::raw::Repository::open(&setup.path).map_err(native_error)?;
    git::configure_remote(&repo, "rad", &url, &push)
        .map(|_| ())
        .map_err(native_error)
}
fn ensure_link(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if !link_matches(setup, env)? {
        if setup.transitions.contains_key("native_link") {
            return Err(if setup.origin == Origin::Adopted {
                state::conflict(&expected_link_message(setup)?)
            } else {
                state::conflict(
                    "Native link has unresolved or changed configuration; inspect it before resuming. It will not be replayed automatically.",
                )
            });
        }
        // The native CLI refuses an existing remote, including a partial one.
        let remote = env
            .processes
            .git(&setup.path, &["config", "--get-regexp", "^remote\\.rad\\."])?;
        if remote.status.success() {
            return Err(if setup.origin == Origin::Adopted {
                state::conflict(&expected_link_message(setup)?)
            } else {
                state::conflict(
                    "Working copy already has unrelated or partial Radicle setup; preserve it before resuming.",
                )
            });
        }
        setup.transition("native_link", Transition::Intent)?;
        check_worktree(setup)?;
        let effect = if setup.origin == Origin::Adopted {
            configure_adopted_link(setup)
        } else {
            let rad = setup
                .tools
                .get("rad")
                .and_then(|p| p.to_str())
                .ok_or_else(|| state::conflict("Missing native command."))?;
            env.processes
                .execute(
                    &setup.path,
                    rad,
                    &[
                        "init",
                        "--existing",
                        required(setup.rid.as_deref(), "RID")?,
                        "--no-confirm",
                        "--set-upstream",
                    ],
                    std::time::Duration::from_secs(30),
                )
                .and_then(|out| {
                    if out.status.success() {
                        Ok(())
                    } else {
                        Err(state::conflict(
                            "Native link command returned an unsuccessful result.",
                        ))
                    }
                })
        };
        finish_native_effect(
            setup,
            env,
            "native_link",
            Boundary::RemoteLinked,
            effect,
            |setup, env| {
                if !link_matches(setup, env)? {
                    return Err(state::conflict(
                        "Native working-copy link could not be read back.",
                    ));
                }
                state::sync_file(&setup.path.join(".git/config"))?;
                state::sync_dir(&setup.path.join(".git"))
            },
        )?;
    }
    setup.transition("native_link", Transition::Complete)
}
fn seeded(setup: &Setup) -> Result<bool, Error> {
    let home = profile(setup)?;
    let store = policy::store::Store::reader(home.node().join(::radicle::node::POLICIES_DB_FILE))
        .map_err(native_error)?;
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    Ok(matches!(
        store.seed_policy(&rid).map_err(native_error)?,
        Some(policy::SeedPolicy {
            policy: policy::SeedingPolicy::Allow { scope: Scope::All },
            ..
        })
    ))
}
fn ensure_policy(setup: &mut Setup, env: &mut Environment) -> Result<(), Error> {
    if !seeded(setup)? {
        if setup.transitions.contains_key("native_seed") {
            return Err(state::conflict(
                "Local seeding policy is missing or changed; inspect it with rad seed before resuming.",
            ));
        }
        setup.transition("native_seed", Transition::Intent)?;
        let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
        let effect = profile(setup)
            .and_then(|home| home.policies_mut().map_err(native_error))
            .and_then(|mut store| {
                store
                    .seed(&rid, Scope::All)
                    .map(|_| ())
                    .map_err(native_error)
            });
        finish_native_effect(
            setup,
            env,
            "native_seed",
            Boundary::PolicySet,
            effect,
            |setup, _| {
                if seeded(setup)? {
                    Ok(())
                } else {
                    Err(state::conflict(
                        "Native seeding policy could not be read back.",
                    ))
                }
            },
        )?;
    }
    setup.transition("native_seed", Transition::Complete)
}
pub(crate) fn verify_repository(setup: &Setup, env: &Environment) -> Result<(), Error> {
    signer(setup, env)?;
    let (live, _, _, _) = repository_paths(setup)?;
    if setup.native_directory.as_ref() != Some(&FileIdentity::read(&live)?) {
        return Err(state::conflict("Published native storage was replaced."));
    }
    verify_storage(setup, &live)?;
    if !link_matches(setup, env)? || !seeded(setup)? {
        return Err(state::conflict(
            "Native link or local seeding is not ready.",
        ));
    }
    Ok(())
}

/// Reject foreign native configuration before scaffold, commit, or storage work.
pub(crate) fn reject_unrelated_setup(setup: &Setup, env: &Environment) -> Result<(), Error> {
    check_worktree(setup)?;
    if !setup.transitions.contains_key("native_link") {
        if setup.transitions.contains_key("native_publish") {
            if link_matches(setup, env)? {
                let (live, _, _, _) = repository_paths(setup)?;
                if setup.native_directory.as_ref() == Some(&FileIdentity::read(&live)?) {
                    // Complete native readback against this operation's published
                    // repository also permits a manually completed matching link.
                    verify_storage(setup, &live)?;
                    return Ok(());
                }
            } else if setup.origin == Origin::Adopted {
                let remote = env
                    .processes
                    .git(&setup.path, &["config", "--get-regexp", "^remote\\.rad\\."])?;
                if remote.status.success() {
                    return Err(state::conflict(&expected_link_message(setup)?));
                }
                if remote.status.code() != Some(1) {
                    return Err(state::conflict(
                        "Cannot inspect native remote configuration.",
                    ));
                }
            }
        }
        let out = env
            .processes
            .git(&setup.path, &["config", "--get-regexp", "^remote\\."])?;
        if out.status.success()
            && out
                .stdout
                .lines()
                .any(|line| line.starts_with("remote.rad.") || line.contains(" rad:"))
        {
            return Err(state::conflict(
                "Working copy already has unrelated Radicle setup; preserve it and restore the setup's original Git configuration before resuming.",
            ));
        }
        if !out.status.success() && out.status.code() != Some(1) {
            return Err(state::conflict(
                "Cannot inspect native remote configuration.",
            ));
        }
    }
    Ok(())
}

// Intent was saved by the caller before invoking the effect. An unsuccessful
// result or interrupted/failed readback is uncertain; successful effects remain
// Intent until their durable readback permits Complete.
fn finish_native_effect(
    setup: &mut Setup,
    env: &mut Environment,
    step: &str,
    boundary: Boundary,
    effect: Result<(), Error>,
    readback: impl FnOnce(&Setup, &Environment) -> Result<(), Error>,
) -> Result<(), Error> {
    let failure = effect.err();
    if failure.is_some() {
        setup.transition(step, Transition::Uncertain)?;
    }
    if let Err(interrupted) = env.checkpoint(boundary, setup) {
        setup.transition(step, Transition::Uncertain)?;
        return Err(interrupted);
    }
    if let Err(error) = readback(setup, env) {
        setup.transition(step, Transition::Uncertain)?;
        return Err(failure.unwrap_or(error));
    }
    setup.transition(step, Transition::Complete)
}

fn check_staging(setup: &Setup, staging: &Path, prepared: &Path) -> Result<(), Error> {
    state::plain_path(prepared)?;
    if setup.native_staging.as_ref() != Some(&FileIdentity::read(staging)?)
        || setup.native_directory.as_ref() != Some(&FileIdentity::read(prepared)?)
    {
        return Err(state::conflict(
            "Native staging or repository was replaced; preserve it and restore recorded ownership.",
        ));
    }
    Ok(())
}
fn verify_prepared(setup: &Setup, staging: &Path, prepared: &Path) -> Result<(), Error> {
    check_staging(setup, staging, prepared)?;
    verify_storage(setup, prepared)?;
    sync_tree(staging)
}

// Rebuild only a recorded, unpublished native attempt. Keep the entire partial
// tree under its old inode-derived name so recovery never destroys evidence.
fn rebuild_staging(
    setup: &mut Setup,
    staging: &Path,
    prepared: &Path,
    live: &Path,
) -> Result<(), Error> {
    let conflict = || {
        state::conflict(
            "Native staging is not proven owned and incomplete; preserve it and inspect it before resuming.",
        )
    };
    state::plain_path(prepared)?;
    if state::exists(live)?
        || setup.transitions.contains_key("native_publish")
        || setup.complete("native_init")
        || setup.native_staging.as_ref() != Some(&FileIdentity::read(staging)?)
    {
        return Err(conflict());
    }
    let old = setup.native_directory.as_ref().ok_or_else(conflict)?;
    let backup = staging.join(format!(".incomplete-{}-{}", old.device, old.inode));
    if state::exists(prepared)? {
        check_staging(setup, staging, prepared)?;
        if fs::read_dir(prepared)
            .map_err(|e| state::io_error(&e))?
            .next()
            .is_none()
        {
            return Ok(()); // Interrupted after owned mkdir, before native init.
        }
        prove_incomplete(setup, prepared)?;
        if state::exists(&backup)? {
            return Err(conflict());
        }
        setup.transition("native_rebuild", Transition::Intent)?;
        if let Err(error) = state::publish(prepared, &backup) {
            setup.transition("native_rebuild", Transition::Uncertain)?;
            return Err(error);
        }
    } else if !setup.transitions.contains_key("native_rebuild") {
        return Err(conflict());
    }
    if setup.native_directory.as_ref() != Some(&FileIdentity::read(&backup)?)
        || state::exists(prepared)?
    {
        setup.transition("native_rebuild", Transition::Uncertain)?;
        return Err(conflict());
    }
    state::sync_dir(staging)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(prepared)
        .map_err(|e| state::io_error(&e))?;
    state::sync_dir(staging)?;
    setup.native_directory = Some(FileIdentity::read(prepared)?);
    setup.transition("native_rebuild", Transition::Complete)
}

fn prove_incomplete(setup: &Setup, path: &Path) -> Result<(), Error> {
    let conflict = || {
        state::conflict(
            "Staged repository has conflicting or unrecognized native state; preserve it for inspection instead of rebuilding.",
        )
    };
    // Reject unexpected files and links before considering a native partial tree.
    for entry in fs::read_dir(path).map_err(|e| state::io_error(&e))? {
        let entry = entry.map_err(|e| state::io_error(&e))?;
        if !matches!(
            entry.file_name().to_str(),
            Some(
                "HEAD"
                    | "config"
                    | "objects"
                    | "refs"
                    | "hooks"
                    | "info"
                    | "description"
                    | "packed-refs"
                    | "logs"
            )
        ) {
            return Err(conflict());
        }
    }
    check_plain_tree(path)?;
    // Native Git initialization may stop after mkdir but before writing HEAD.
    // A tree containing only empty directories has no refs or objects to adopt.
    if !tree_has_files(path)? {
        return Ok(());
    }
    let rid = RepoId::from_str(required(setup.rid.as_deref(), "RID")?).map_err(native_error)?;
    let repo = Repository::open(path, rid).map_err(native_error)?;
    let key = git_email_key(required(setup.did.as_deref(), "creator")?)?;
    let branch = required(setup.branch.as_deref(), "branch")?;
    let namespace = format!("refs/namespaces/{key}/refs/");
    let initial =
        git::raw::Oid::from_str(required(setup.initial_commit.as_deref(), "initial commit")?)
            .map_err(native_error)?;
    let expected = saved_doc(setup)?.encode().map_err(native_error)?.1;
    let mut has_branch = false;
    let mut has_signature = false;
    for reference in repo.raw().references().map_err(native_error)? {
        let reference = reference.map_err(native_error)?;
        let name = reference.name().map_err(native_error)?;
        let resolved = reference.resolve().map_err(native_error)?;
        let target = resolved.target().ok_or_else(conflict)?;
        if name == format!("{namespace}heads/{branch}") || name == format!("refs/heads/{branch}") {
            if target != initial {
                return Err(conflict());
            }
            has_branch |= name.starts_with(&namespace);
        } else if name == format!("{namespace}rad/sigrefs") {
            has_signature = true;
        } else if name == "refs/rad/id"
            || name == format!("{namespace}rad/id")
            || name == format!("{namespace}rad/root")
            || name.starts_with(&format!("{namespace}cobs/xyz.radicle.id/"))
        {
            let doc = Doc::load_at(target.into(), &repo).map_err(native_error)?;
            if doc.encode().map_err(native_error)?.1 != expected
                || repo
                    .raw()
                    .find_commit(target)
                    .map_err(native_error)?
                    .parent_count()
                    != 0
            {
                return Err(conflict());
            }
        } else {
            return Err(conflict());
        }
    }
    // With the signed refs and initial branch both present this is not a known
    // initialization gap: corrupt signatures or changed identities must stop.
    if has_branch && has_signature {
        return Err(conflict());
    }
    Ok(())
}
fn check_plain_tree(path: &Path) -> Result<(), Error> {
    for entry in fs::read_dir(path).map_err(|e| state::io_error(&e))? {
        let entry = entry.map_err(|e| state::io_error(&e))?;
        let kind = entry.file_type().map_err(|e| state::io_error(&e))?;
        if kind.is_dir() {
            check_plain_tree(&entry.path())?;
        } else if !kind.is_file() {
            return Err(state::conflict(
                "Unexpected link in incomplete native staging.",
            ));
        }
    }
    Ok(())
}
fn tree_has_files(path: &Path) -> Result<bool, Error> {
    for entry in fs::read_dir(path).map_err(|e| state::io_error(&e))? {
        let entry = entry.map_err(|e| state::io_error(&e))?;
        if entry
            .file_type()
            .map_err(|e| state::io_error(&e))?
            .is_file()
            || tree_has_files(&entry.path())?
        {
            return Ok(true);
        }
    }
    Ok(false)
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
    /// signs them last, so a repository this identity created and never
    /// signed is one `rad init` did not finish.
    pub signed: bool,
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
    /// `signed` is read through Git on its own: an interrupted creation has
    /// no signed refs of this identity, damaged established storage has.
    Unreadable {
        detail: String,
        signed: bool,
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

/// Read `rid`'s identity document, and whether this profile's key has signed
/// refs there, from the profile's storage.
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
    drop(raw);
    let repository = match Repository::open(&path, rid) {
        Ok(repository) => repository,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
            });
        }
    };
    let doc = match repository.identity_doc() {
        Ok(doc) => doc.doc,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
            });
        }
    };
    let project = match doc.project() {
        Ok(project) => project,
        Err(error) => {
            return Ok(StorageState::Unreadable {
                detail: error.to_string(),
                signed,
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
/// the native `rad init`. Its default branch is the current branch, as
/// `rad init` chooses by default; it seeds the repository as `rad init` does.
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
