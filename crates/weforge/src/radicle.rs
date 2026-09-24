//! Native Heartwood types are confined to this adapter.

use crate::{process::Processes, report::SetupError};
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
    pub path: PathBuf,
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
    pub fn ready(self) -> Option<ProfileInfo> {
        match self {
            Self::Ready(info) => Some(info),
            Self::Absent => None,
        }
    }
}

pub fn inspect_profile(path: &Path, passphrase: Option<&str>) -> Result<ProfileState, SetupError> {
    let mut processes = Processes::new(path.parent().unwrap_or(Path::new("/tmp")));
    if let Some(socket) = std::env::var_os("SSH_AUTH_SOCK") {
        processes.variables.insert("SSH_AUTH_SOCK".into(), socket);
    }
    inspect_profile_with(path, passphrase, &processes)
}

pub fn inspect_profile_with(
    path: &Path,
    passphrase: Option<&str>,
    processes: &Processes,
) -> Result<ProfileState, SetupError> {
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
                return Err(SetupError::new(
                    crate::report::ErrorCode::CredentialRequired,
                    "The supplied Radicle credential does not unlock the existing identity.",
                ));
            }
            exercise_signer(
                SigningKey::load(&keystore, Some(passphrase.to_owned().into())).map_err(|_| {
                    SetupError::new(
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
        exercise_signer(SigningKey::load(&keystore, None).map_err(|_| partial())?)?;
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
) -> Result<bool, SetupError> {
    let signer = NativeSigner::agent(public, processes)?;
    if signer.socket.is_none() {
        return Ok(false);
    }
    signer.agent_sign(b"weforge signer probe").map(|_| true)
}

// A scoped native signer with one deadline for connect/write/read. It uses the
// SSH agent's Ed25519 signing request, never private-key export or agent mutation.
pub struct NativeSigner {
    public: ::radicle::crypto::VerifyingKey,
    key: Option<SigningKey>,
    socket: Option<PathBuf>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicI32>,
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
    pub fn public_key_bytes(&self) -> [u8; 32] {
        let mut key = [0; 32];
        key.copy_from_slice(self.public.public_key().as_ref());
        key
    }

    /// Sign a caller supplied SSHSIG preimage without extending its absolute
    /// deadline.  This is intentionally narrower than exposing a key file or
    /// an SSH-agent protocol to the seed client.
    pub fn sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<[u8; 64], SetupError> {
        self.check(deadline)?;
        let signature = if let Some(key) = &self.key {
            key.try_sign(message).map_err(|_| {
                SetupError::new(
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
    fn agent(
        public: &::radicle::crypto::PublicKey,
        processes: &Processes,
    ) -> Result<Self, SetupError> {
        Ok(Self {
            public: public.try_into().map_err(|_| partial())?,
            key: None,
            socket: processes
                .variables
                .get(std::ffi::OsStr::new("SSH_AUTH_SOCK"))
                .filter(|s| !s.is_empty())
                .map(PathBuf::from),
            cancelled: processes.cancelled.clone(),
            timeout: processes.probe_timeout,
        })
    }
    fn check(&self, deadline: std::time::Instant) -> Result<(), SetupError> {
        let signal = self.cancelled.load(std::sync::atomic::Ordering::Relaxed);
        if signal != 0 {
            return Err(SetupError::signal(signal));
        }
        if std::time::Instant::now() >= deadline {
            return Err(SetupError::new(
                crate::report::ErrorCode::CredentialRequired,
                "SSH-agent signing exceeded its execution deadline. Unlock a responsive signer or supply RAD_PASSPHRASE, then resume.",
            ));
        }
        Ok(())
    }
    fn agent_sign(&self, message: &[u8]) -> Result<::radicle::crypto::Signature, SetupError> {
        self.agent_sign_before(message, std::time::Instant::now() + self.timeout)
    }
    fn agent_sign_before(
        &self,
        message: &[u8],
        deadline: std::time::Instant,
    ) -> Result<::radicle::crypto::Signature, SetupError> {
        use std::{
            io::{Read, Write},
            os::{
                fd::{AsRawFd, FromRawFd},
                unix::{ffi::OsStrExt, net::UnixStream},
            },
            time::{Duration, Instant},
        };
        let failed = || {
            SetupError::new(
                crate::report::ErrorCode::CredentialRequired,
                "SSH-agent signing failed. Unlock the native key or supply RAD_PASSPHRASE, then resume.",
            )
        };
        self.check(deadline)?;
        let path = self
            .socket
            .as_ref()
            .ok_or_else(failed)?
            .as_os_str()
            .as_bytes();
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        if path.len() >= address.sun_path.len() || path.contains(&0) {
            return Err(failed());
        }
        address.sun_family = libc::AF_UNIX as _;
        for (slot, byte) in address.sun_path.iter_mut().zip(path) {
            *slot = *byte as _;
        }
        #[cfg(target_os = "macos")]
        {
            address.sun_len = std::mem::size_of_val(&address) as _;
        }
        let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return Err(failed());
        }
        let socket = unsafe { UnixStream::from_raw_fd(fd) };
        socket.set_nonblocking(true).map_err(|_| failed())?;
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(failed());
        }
        let result = unsafe {
            libc::connect(
                fd,
                (&address as *const libc::sockaddr_un).cast(),
                std::mem::size_of_val(&address) as _,
            )
        };
        if result < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(failed());
        }
        let wait = |events| -> Result<(), SetupError> {
            self.check(deadline)?;
            let mut descriptor = libc::pollfd {
                fd: socket.as_raw_fd(),
                events,
                revents: 0,
            };
            let delay = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            if unsafe { libc::poll(&mut descriptor, 1, delay.as_millis() as i32) } < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
            {
                return Err(failed());
            }
            self.check(deadline)
        };
        if result < 0 {
            wait(libc::POLLOUT)?;
            if socket.take_error().map_err(|_| failed())?.is_some() {
                return Err(failed());
            }
        }
        fn string(out: &mut Vec<u8>, bytes: &[u8]) {
            out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        let mut key = Vec::new();
        string(&mut key, b"ssh-ed25519");
        string(&mut key, self.public.public_key().as_ref());
        let mut request = vec![13];
        string(&mut request, &key);
        string(&mut request, message);
        request.extend_from_slice(&0u32.to_be_bytes());
        let mut wire = Vec::new();
        string(&mut wire, &request);
        let mut remaining = wire.as_slice();
        while !remaining.is_empty() {
            self.check(deadline)?;
            match (&socket).write(remaining) {
                Ok(0) => return Err(failed()),
                Ok(n) => remaining = &remaining[n..],
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => wait(libc::POLLOUT)?,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(failed()),
            }
        }
        let read = |buffer: &mut [u8]| -> Result<(), SetupError> {
            let mut offset = 0;
            while offset < buffer.len() {
                self.check(deadline)?;
                match (&socket).read(&mut buffer[offset..]) {
                    Ok(0) => return Err(failed()),
                    Ok(n) => offset += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => wait(libc::POLLIN)?,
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
        fn field<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
            let length = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
            let value = data.get(4..4 + length)?;
            *data = data.get(4 + length..)?;
            Some(value)
        }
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
        use ::radicle::crypto::signature::Verifier;
        self.public
            .verify(message, &signature)
            .map_err(|_| failed())?;
        // Closing the connection also cancels any outstanding transport operation.
        let _ = socket.shutdown(std::net::Shutdown::Both);
        Ok(signature)
    }
}

pub fn authenticate_new(
    processes: &Processes,
    rad: &Path,
    path: &Path,
    alias: &str,
    passphrase: Option<&str>,
) -> Result<ProfileInfo, SetupError> {
    if path.exists() {
        return Err(partial());
    }
    if !rad.is_absolute() {
        return Err(SetupError::new(
            crate::report::ErrorCode::StateConflict,
            "Native authentication requires the discovered absolute rad path.",
        ));
    }
    Alias::from_str(alias).map_err(|error| {
        SetupError::new(
            crate::report::ErrorCode::InvalidInput,
            format!("Invalid native identity alias: {error}."),
        )
    })?;
    let program = rad.to_str().ok_or_else(|| {
        SetupError::new(
            crate::report::ErrorCode::StateConflict,
            "Radicle path is not UTF-8.",
        )
    })?;
    let mut native = Processes::new(path.parent().unwrap_or(Path::new("/")));
    native.variables = processes.variables.clone();
    native.cancelled = processes.cancelled.clone();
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
        return Err(SetupError::new(
            crate::report::ErrorCode::CredentialRequired,
            "Native rad auth could not create and authenticate the Radicle identity.",
        ));
    }
    inspect_profile_with(path, passphrase, processes)?
        .ready()
        .ok_or_else(partial)
}

fn exercise_signer(signer: SigningKey) -> Result<(), SetupError> {
    signer
        .try_sign(b"weforge signer probe")
        .map(|_| ())
        .map_err(|_| {
            SetupError::new(
                crate::report::ErrorCode::CredentialRequired,
                "The native signer could not sign.",
            )
        })
}

fn partial() -> SetupError {
    SetupError::new(
        crate::report::ErrorCode::ProfilePartial,
        "The native Radicle profile is unreadable or partial; preserve it and repair it with native Radicle tools before resuming.",
    )
}

/// Validate the native DID, retaining its exact encoded public key for Git email.
pub fn git_email_key(did: &str) -> Result<&str, SetupError> {
    let parsed = ::radicle::identity::Did::from_str(did).map_err(|_| {
        SetupError::new(
            crate::report::ErrorCode::StateConflict,
            "Invalid recorded native DID; restore the original profile and journal.",
        )
    })?;
    if parsed.to_string() != did {
        return Err(SetupError::new(
            crate::report::ErrorCode::StateConflict,
            "Recorded native DID is not canonical.",
        ));
    }
    did.strip_prefix("did:key:").ok_or_else(|| {
        SetupError::new(
            crate::report::ErrorCode::StateConflict,
            "Native DID has no did:key: prefix.",
        )
    })
}

use crate::{
    setup::{Boundary, Environment},
    state::{self, FileIdentity, Operation, Origin, Transition},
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

fn native_error(error: impl std::fmt::Display) -> SetupError {
    // Native errors can include paths, but never include secret key material.
    state::conflict(&format!(
        "Native repository readback or mutation failed: {error}. Preserve the recorded storage and inspect it with native Radicle tools before resuming."
    ))
}
fn required<'a>(value: &'a Option<String>, name: &str) -> Result<&'a str, SetupError> {
    value
        .as_deref()
        .ok_or_else(|| state::conflict(&format!("Missing recorded {name}.")))
}
fn profile(op: &Operation) -> Result<Home, SetupError> {
    let path = op
        .profile
        .as_ref()
        .ok_or_else(|| state::conflict("Missing recorded native profile."))?;
    state::plain_path(path)?;
    Home::load(path).map_err(native_error)
}
fn signer(op: &Operation, env: &Environment) -> Result<NativeSigner, SetupError> {
    let home = profile(op)?;
    let info = inspect_profile_with(home.path(), env.passphrase.as_deref(), &env.processes)?
        .ready()
        .ok_or_else(partial)?;
    if Some(&info.did) != op.did.as_ref() || info.path != *op.profile.as_ref().unwrap() {
        return Err(state::conflict(
            "Native profile differs from the recorded creator.",
        ));
    }
    let keys = Keystore::new(&home.keys());
    let public = keys
        .public_key()
        .map_err(native_error)?
        .ok_or_else(partial)?;
    let mut signer = NativeSigner::agent(&public, &env.processes)?;
    if !info.encrypted || env.passphrase.is_some() {
        signer.key = Some(
            SigningKey::load(
                &keys,
                env.passphrase
                    .clone()
                    .filter(|_| info.encrypted)
                    .map(Into::into),
            )
            .map_err(native_error)?,
        );
    }
    signer
        .try_sign(b"weforge repository readiness")
        .map_err(|_| {
            env.processes.check_cancelled().err().unwrap_or_else(|| {
                SetupError::new(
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
pub fn prepare_seed_signer(op: &Operation, env: &Environment) -> Result<NativeSigner, SetupError> {
    signer(op, env)
}
fn saved_doc(op: &Operation) -> Result<Doc, SetupError> {
    let bytes = op
        .prepared_identity
        .as_ref()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| state::conflict("Missing canonical native identity bytes."))?;
    let doc = RawDoc::from_json(bytes.as_bytes())
        .and_then(RawDoc::verified)
        .map_err(native_error)?;
    let (oid, encoded) = doc.encode().map_err(native_error)?;
    if encoded != bytes.as_bytes() || Some(RepoId::from(oid).to_string()) != op.rid {
        return Err(state::conflict(
            "Recorded identity bytes and RID differ; restore the original journal.",
        ));
    }
    verify_access(&doc, op)?;
    Ok(doc)
}
fn private_access(doc: &Doc, op: &Operation) -> Result<(), SetupError> {
    let creator = Did::from_str(required(&op.did, "creator")?).map_err(native_error)?;
    if !doc.delegates().is_only(&creator)
        || doc.threshold() != 1
        || !matches!(doc.visibility(), Visibility::Private { allow } if allow.iter().all(|did| did == &creator))
    {
        return Err(state::conflict(
            "Native visibility or delegation changed. Preserve the owner's access choices; this operation cannot claim its original creator-only private readiness.",
        ));
    }
    Ok(())
}
fn public_access(doc: &Doc, op: &Operation) -> Result<(), SetupError> {
    let creator = Did::from_str(required(&op.did, "creator")?).map_err(native_error)?;
    if !doc.delegates().is_only(&creator)
        || doc.threshold() != 1
        || !matches!(doc.visibility(), Visibility::Public)
    {
        return Err(state::conflict(
            "Native public visibility or delegation changed; this operation cannot claim public local readiness.",
        ));
    }
    Ok(())
}
fn verify_access(doc: &Doc, op: &Operation) -> Result<(), SetupError> {
    if op.policy.private {
        private_access(doc, op)
    } else {
        public_access(doc, op)
    }
}
fn repository_paths(op: &Operation) -> Result<(PathBuf, PathBuf, PathBuf), SetupError> {
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let storage = profile(op)?.storage();
    state::plain_path(&storage)?;
    let staging = storage.join(format!(".weforge-{}", op.id));
    let leaf = rid.to_string().trim_start_matches("rad:").to_owned();
    Ok((storage.join(&leaf), staging.join(&leaf), staging))
}
fn check_worktree(op: &Operation) -> Result<(), SetupError> {
    for (path, expected) in [
        (&op.path, &op.directory),
        (&op.path.join(".git"), &op.git_directory),
    ] {
        state::plain_path(path)?;
        if Some(FileIdentity::read(path)?) != *expected {
            return Err(state::conflict(
                "The owned working copy or Git directory was replaced.",
            ));
        }
    }
    state::plain_path(&op.path.join(".git/config"))
}
fn verify_storage(op: &Operation, path: &Path) -> Result<(), SetupError> {
    state::plain_path(path)?;
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let repo = Repository::open(path, rid).map_err(native_error)?;
    let identity = repo.identity().map_err(native_error)?;
    let expected = saved_doc(op)?;
    if identity.root().doc.encode().map_err(native_error)?.1
        != expected.encode().map_err(native_error)?.1
    {
        return Err(state::conflict(
            "Native identity root does not match the recorded private document.",
        ));
    }
    verify_access(identity.doc(), op)?;
    verify_access(&repo.identity_doc().map_err(native_error)?.doc, op)?;
    if !repo.validate().map_err(native_error)?.0.is_empty() {
        return Err(state::conflict(
            "Native signed references or identity validation failed.",
        ));
    }
    let key = git_email_key(required(&op.did, "creator")?)?;
    let branch = required(&op.branch, "branch")?;
    let initial = git::raw::Oid::from_str(required(&op.initial_commit, "initial commit")?)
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
    op: &mut Operation,
    env: &mut Environment,
    staging: &Path,
) -> Result<(), SetupError> {
    let signer = signer(op, env)?;
    let info = UserInfo {
        alias: Alias::from_str(&op.policy.alias).map_err(native_error)?,
        key: *signer.public_key(),
    };
    let (_, prepared, _) = repository_paths(op)?;
    if !state::exists(&prepared)? {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&prepared)
            .map_err(state::io_error)?;
        state::sync_dir(staging)?;
        op.native_directory = Some(FileIdentity::read(&prepared)?);
        op.save()?;
    }
    check_staging(op, staging, &prepared)?;
    env.checkpoint(Boundary::NativeDirectoryPrepared, op)?;
    let storage = Storage::open(staging, info).map_err(native_error)?;
    let doc = saved_doc(op)?;
    // Lower-level native init consumes the exact saved document. Unlike rad::init,
    // this does not invoke an unbounded Git child inheriting the operator's HOME.
    let (repo, identity) = Repository::init(&doc, &storage, &signer).map_err(|e| {
        env.processes
            .check_cancelled()
            .err()
            .unwrap_or_else(|| native_error(e))
    })?;
    env.checkpoint(Boundary::NativeIdentityInitialized, op)?;
    check_worktree(op)?;
    let namespace = format!(
        "{}:refs/namespaces/{}/refs/heads/{}",
        required(&op.initial_commit, "initial commit")?,
        signer.public_key(),
        required(&op.branch, "branch")?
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
            op.path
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
fn sync_tree(path: &Path) -> Result<(), SetupError> {
    for entry in fs::read_dir(path).map_err(state::io_error)? {
        let entry = entry.map_err(state::io_error)?;
        let kind = entry.file_type().map_err(state::io_error)?;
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

pub fn ensure_repository(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    check_worktree(op)?;
    signer(op, env)?;
    if op.prepared_identity.is_none() && op.rid.is_none() {
        let creator = Did::from_str(required(&op.did, "creator")?).map_err(native_error)?;
        let project = Project::new(
            op.name.parse().map_err(native_error)?,
            String::new(),
            git::fmt::RefString::try_from(required(&op.branch, "branch")?).map_err(native_error)?,
        )
        .map_err(|_| state::conflict("Invalid native project name or default branch."))?;
        let visibility = if op.policy.private {
            Visibility::private([])
        } else {
            Visibility::Public
        };
        let doc = Doc::initial(project, creator, visibility);
        let (oid, bytes) = doc.encode().map_err(native_error)?;
        op.prepared_identity = Some(serde_json::Value::String(
            String::from_utf8(bytes).map_err(native_error)?,
        ));
        op.rid = Some(RepoId::from(oid).to_string());
        op.transition("native_document", Transition::Complete)?;
        env.checkpoint(Boundary::DocumentRecorded, op)?;
    }
    saved_doc(op)?;
    let (live, prepared, staging) = repository_paths(op)?;
    if state::exists(&live)? {
        if op.native_directory.as_ref() != Some(&FileIdentity::read(&live)?)
            || !op.transitions.contains_key("native_publish")
        {
            return Err(state::conflict(
                "The native RID already exists outside this operation. The same project name and creator produce the same RID; choose another name for a new project.",
            ));
        }
        verify_storage(op, &live)?;
        if !op.complete("native_publish") {
            state::sync_dir(&staging)?;
            state::sync_dir(live.parent().unwrap())?;
        }
        op.transition("native_publish", Transition::Complete)?;
    } else {
        if op.complete("native_publish")
            || op.transitions.contains_key("native_publish") && !state::exists(&prepared)?
        {
            return Err(state::conflict(
                "Published native repository is missing; restore the recorded storage. Initialization will not be repeated.",
            ));
        }
        if state::exists(&staging)? {
            if op.native_staging.as_ref() != Some(&FileIdentity::read(&staging)?) {
                return Err(state::conflict(
                    "Native staging storage has unknown ownership; preserve and inspect it.",
                ));
            }
        } else {
            if op.transitions.contains_key("native_staging") {
                return Err(state::conflict(
                    "Recorded native staging disappeared; inspect it before resuming.",
                ));
            }
            op.transition("native_staging", Transition::Intent)?;
            state::private_dir(live.parent().unwrap())?;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&staging)
                .map_err(state::io_error)?;
            state::sync_dir(live.parent().unwrap())?;
            op.native_staging = Some(FileIdentity::read(&staging)?);
            op.transition("native_staging", Transition::Complete)?;
        }
        if op.transitions.contains_key("native_init") {
            if let Err(readback) = verify_storage(op, &prepared) {
                if op.complete("native_init") || op.transitions.contains_key("native_publish") {
                    return Err(readback);
                }
                rebuild_staging(op, &staging, &prepared, &live)?;
                op.transition("native_init", Transition::Intent)?;
                let effect = initialize_storage(op, env, &staging);
                finish_native_effect(
                    op,
                    env,
                    "native_init",
                    Boundary::ScratchInitialized,
                    effect,
                    |op, _| verify_prepared(op, &staging, &prepared),
                )?;
            }
        } else {
            op.transition("native_init", Transition::Intent)?;
            let effect = initialize_storage(op, env, &staging);
            finish_native_effect(
                op,
                env,
                "native_init",
                Boundary::ScratchInitialized,
                effect,
                |op, _| verify_prepared(op, &staging, &prepared),
            )?;
        }
        verify_prepared(op, &staging, &prepared)?;
        if op.native_staging.as_ref() != Some(&FileIdentity::read(&staging)?) {
            return Err(state::conflict(
                "Native staging parent was replaced; preserve the directories and restore recorded ownership before resuming.",
            ));
        }
        let observed = FileIdentity::read(&prepared)?;
        if op
            .native_directory
            .as_ref()
            .is_some_and(|id| id != &observed)
        {
            return Err(state::conflict("Prepared native repository was replaced."));
        }
        op.native_directory = Some(observed);
        op.transition("native_init", Transition::Complete)?;
        op.transition("native_publish", Transition::Intent)?;
        let effect = state::publish(&prepared, &live);
        finish_native_effect(
            op,
            env,
            "native_publish",
            Boundary::StorageRenamed,
            effect,
            |op, _| {
                if op.native_directory.as_ref() != Some(&FileIdentity::read(&live)?) {
                    return Err(state::conflict("Published native storage was replaced."));
                }
                verify_storage(op, &live)?;
                state::sync_dir(&staging)?;
                state::sync_dir(live.parent().unwrap())
            },
        )?;
    }
    ensure_link(op, env)?;
    ensure_policy(op, env)?;
    verify_repository(op, env)
}

fn link_config(op: &Operation) -> Result<Vec<(String, Vec<String>)>, SetupError> {
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let creator = Did::from_str(required(&op.did, "creator")?).map_err(native_error)?;
    let url = git::Url::from(rid);
    let branch = required(&op.branch, "branch")?;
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
    if op.origin == Origin::Created {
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
fn expected_link_message(op: &Operation) -> Result<String, SetupError> {
    let entries = link_config(op)?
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
        "Native working-copy configuration is partial or conflicts with this operation. Expected exactly these owned entries: {entries}. Before resuming, inspect local remote.rad configuration and restore these entries; unrelated Git configuration must remain unchanged."
    ))
}
fn link_matches(op: &Operation, env: &Environment) -> Result<bool, SetupError> {
    check_worktree(op)?;
    let mut forbidden = vec!["remote.rad.push".to_owned(), "remote.rad.mirror".into()];
    if op.origin == Origin::Created {
        forbidden.extend([
            "remote.pushDefault".into(),
            format!("branch.{}.pushRemote", required(&op.branch, "branch")?),
        ]);
    }
    for key in forbidden {
        let out = env
            .processes
            .git(&op.path, &["config", "--get-all", &key])?;
        if out.status.code() != Some(1) {
            return Err(if op.origin == Origin::Adopted {
                state::conflict(&expected_link_message(op)?)
            } else {
                state::conflict(&format!(
                    "Conflicting native push override {key}; preserve it and resolve the working-copy link before resuming."
                ))
            });
        }
    }
    let mut complete = true;
    for (key, mut expected) in link_config(op)? {
        let out = env
            .processes
            .git(&op.path, &["config", "--get-all", &key])?;
        if out.status.code() == Some(1) {
            complete = false;
            continue;
        }
        let mut values: Vec<_> = out.stdout.lines().map(str::to_owned).collect();
        if op.origin == Origin::Adopted {
            values.sort_unstable();
            expected.sort_unstable();
        }
        if !out.status.success() || values != expected {
            return Err(if op.origin == Origin::Adopted {
                state::conflict(&expected_link_message(op)?)
            } else {
                state::conflict(&format!(
                    "Native working-copy configuration {key} conflicts with this operation; preserve it and restore the intended recorded link before resuming."
                ))
            });
        }
    }
    Ok(complete)
}
fn configure_adopted_link(op: &Operation) -> Result<(), SetupError> {
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let creator = Did::from_str(required(&op.did, "creator")?).map_err(native_error)?;
    let url = git::Url::from(rid);
    let push = url.clone().with_namespace(*creator.as_key());
    let repo = git::raw::Repository::open(&op.path).map_err(native_error)?;
    git::configure_remote(&repo, "rad", &url, &push)
        .map(|_| ())
        .map_err(native_error)
}
fn ensure_link(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    if !link_matches(op, env)? {
        if op.transitions.contains_key("native_link") {
            return Err(if op.origin == Origin::Adopted {
                state::conflict(&expected_link_message(op)?)
            } else {
                state::conflict(
                    "Native link has unresolved or changed configuration; inspect it before resuming. It will not be replayed automatically.",
                )
            });
        }
        // The native CLI refuses an existing remote, including a partial one.
        let remote = env
            .processes
            .git(&op.path, &["config", "--get-regexp", "^remote\\.rad\\."])?;
        if remote.status.success() {
            return Err(if op.origin == Origin::Adopted {
                state::conflict(&expected_link_message(op)?)
            } else {
                state::conflict(
                    "Working copy already has unrelated or partial Radicle setup; preserve it before resuming.",
                )
            });
        }
        op.transition("native_link", Transition::Intent)?;
        check_worktree(op)?;
        let effect = if op.origin == Origin::Adopted {
            configure_adopted_link(op)
        } else {
            let rad = op
                .tools
                .get("rad")
                .and_then(|p| p.to_str())
                .ok_or_else(|| state::conflict("Missing native command."))?;
            env.processes
                .execute(
                    &op.path,
                    rad,
                    &[
                        "init",
                        "--existing",
                        required(&op.rid, "RID")?,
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
            op,
            env,
            "native_link",
            Boundary::RemoteLinked,
            effect,
            |op, env| {
                if !link_matches(op, env)? {
                    return Err(state::conflict(
                        "Native working-copy link could not be read back.",
                    ));
                }
                state::sync_file(&op.path.join(".git/config"))?;
                state::sync_dir(&op.path.join(".git"))
            },
        )?;
    }
    op.transition("native_link", Transition::Complete)
}
fn seeded(op: &Operation) -> Result<bool, SetupError> {
    let home = profile(op)?;
    let store = policy::store::Store::reader(home.node().join(::radicle::node::POLICIES_DB_FILE))
        .map_err(native_error)?;
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    Ok(matches!(
        store.seed_policy(&rid).map_err(native_error)?,
        Some(policy::SeedPolicy {
            policy: policy::SeedingPolicy::Allow { scope: Scope::All },
            ..
        })
    ))
}
fn ensure_policy(op: &mut Operation, env: &mut Environment) -> Result<(), SetupError> {
    if !seeded(op)? {
        if op.transitions.contains_key("native_seed") {
            return Err(state::conflict(
                "Local seeding policy is missing or changed; inspect it with rad seed before resuming.",
            ));
        }
        op.transition("native_seed", Transition::Intent)?;
        let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
        let effect = profile(op)
            .and_then(|home| home.policies_mut().map_err(native_error))
            .and_then(|mut store| {
                store
                    .seed(&rid, Scope::All)
                    .map(|_| ())
                    .map_err(native_error)
            });
        finish_native_effect(
            op,
            env,
            "native_seed",
            Boundary::PolicySet,
            effect,
            |op, _| {
                if seeded(op)? {
                    Ok(())
                } else {
                    Err(state::conflict(
                        "Native seeding policy could not be read back.",
                    ))
                }
            },
        )?;
    }
    op.transition("native_seed", Transition::Complete)
}
pub fn verify_repository(op: &Operation, env: &Environment) -> Result<(), SetupError> {
    signer(op, env)?;
    let (live, _, _) = repository_paths(op)?;
    if op.native_directory.as_ref() != Some(&FileIdentity::read(&live)?) {
        return Err(state::conflict("Published native storage was replaced."));
    }
    verify_storage(op, &live)?;
    if !link_matches(op, env)? || !seeded(op)? {
        return Err(state::conflict(
            "Native link or local seeding is not ready.",
        ));
    }
    Ok(())
}

/// Bind a service receipt to the native repository evidence we actually own.
/// The RID is the identity-root blob, while `identity_root` is the root commit
/// of the canonical native identity history; neither is safely approximated by
/// a journal string alone.
pub fn validate_seed_receipt(
    op: &Operation,
    receipt: &state::SeedReceipt,
) -> Result<(), SetupError> {
    let evidence = prepare_seed_receipt_evidence(op)?;
    validate_seed_receipt_with(&evidence, receipt)
}

/// Native identity evidence required to decide whether a received service
/// receipt belongs to this local repository. It is prepared before remote
/// confirmation starts so a response cannot hide an unbounded repository read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeedReceiptEvidence {
    identity_root_blob: String,
    identity_root_commit: String,
}

pub fn prepare_seed_receipt_evidence(op: &Operation) -> Result<SeedReceiptEvidence, SetupError> {
    let (live, _, _) = repository_paths(op)?;
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let repo = Repository::open(&live, rid).map_err(native_error)?;
    let root = repo.identity_root().map_err(native_error)?;
    Ok(SeedReceiptEvidence {
        identity_root_blob: format!("{}", *repo.id()),
        identity_root_commit: root.to_string(),
    })
}

pub fn validate_seed_receipt_with(
    evidence: &SeedReceiptEvidence,
    receipt: &state::SeedReceipt,
) -> Result<(), SetupError> {
    if receipt.identity_root_blob != evidence.identity_root_blob
        || receipt.identity_root_commit != evidence.identity_root_commit
    {
        return Err(state::conflict(
            "Public seed receipt identity evidence does not match the local native repository; preserve the receipt and repository before resuming.",
        ));
    }
    Ok(())
}

/// Reject foreign native configuration before scaffold, commit, or storage work.
pub fn reject_unrelated_setup(op: &Operation, env: &Environment) -> Result<(), SetupError> {
    check_worktree(op)?;
    if !op.transitions.contains_key("native_link") {
        if op.transitions.contains_key("native_publish") {
            if link_matches(op, env)? {
                let (live, _, _) = repository_paths(op)?;
                if op.native_directory.as_ref() == Some(&FileIdentity::read(&live)?) {
                    // Complete native readback against this operation's published
                    // repository also permits a manually completed matching link.
                    verify_storage(op, &live)?;
                    return Ok(());
                }
            } else if op.origin == Origin::Adopted {
                let remote = env
                    .processes
                    .git(&op.path, &["config", "--get-regexp", "^remote\\.rad\\."])?;
                if remote.status.success() {
                    return Err(state::conflict(&expected_link_message(op)?));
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
            .git(&op.path, &["config", "--get-regexp", "^remote\\."])?;
        if out.status.success()
            && out
                .stdout
                .lines()
                .any(|line| line.starts_with("remote.rad.") || line.contains(" rad:"))
        {
            return Err(state::conflict(
                "Working copy already has unrelated Radicle setup; preserve it and restore the operation's original Git configuration before resuming.",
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
    op: &mut Operation,
    env: &mut Environment,
    step: &str,
    boundary: Boundary,
    effect: Result<(), SetupError>,
    readback: impl FnOnce(&Operation, &Environment) -> Result<(), SetupError>,
) -> Result<(), SetupError> {
    let failure = effect.err();
    if failure.is_some() {
        op.transition(step, Transition::Uncertain)?;
    }
    if let Err(interrupted) = env.checkpoint(boundary, op) {
        op.transition(step, Transition::Uncertain)?;
        return Err(interrupted);
    }
    if let Err(error) = readback(op, env) {
        op.transition(step, Transition::Uncertain)?;
        return Err(failure.unwrap_or(error));
    }
    op.transition(step, Transition::Complete)
}

fn check_staging(op: &Operation, staging: &Path, prepared: &Path) -> Result<(), SetupError> {
    state::plain_path(prepared)?;
    if op.native_staging.as_ref() != Some(&FileIdentity::read(staging)?)
        || op.native_directory.as_ref() != Some(&FileIdentity::read(prepared)?)
    {
        return Err(state::conflict(
            "Native staging or repository was replaced; preserve it and restore recorded ownership.",
        ));
    }
    Ok(())
}
fn verify_prepared(op: &Operation, staging: &Path, prepared: &Path) -> Result<(), SetupError> {
    check_staging(op, staging, prepared)?;
    verify_storage(op, prepared)?;
    sync_tree(staging)
}

// Rebuild only a recorded, unpublished native attempt. Keep the entire partial
// tree under its old inode-derived name so recovery never destroys evidence.
fn rebuild_staging(
    op: &mut Operation,
    staging: &Path,
    prepared: &Path,
    live: &Path,
) -> Result<(), SetupError> {
    let conflict = || {
        state::conflict(
            "Native staging is not proven owned and incomplete; preserve it and inspect it before resuming.",
        )
    };
    state::plain_path(prepared)?;
    if state::exists(live)?
        || op.transitions.contains_key("native_publish")
        || op.complete("native_init")
        || op.native_staging.as_ref() != Some(&FileIdentity::read(staging)?)
    {
        return Err(conflict());
    }
    let old = op.native_directory.as_ref().ok_or_else(conflict)?;
    let backup = staging.join(format!(".incomplete-{}-{}", old.device, old.inode));
    if state::exists(prepared)? {
        check_staging(op, staging, prepared)?;
        if fs::read_dir(prepared)
            .map_err(state::io_error)?
            .next()
            .is_none()
        {
            return Ok(()); // Interrupted after owned mkdir, before native init.
        }
        prove_incomplete(op, prepared)?;
        if state::exists(&backup)? {
            return Err(conflict());
        }
        op.transition("native_rebuild", Transition::Intent)?;
        if let Err(error) = state::publish(prepared, &backup) {
            op.transition("native_rebuild", Transition::Uncertain)?;
            return Err(error);
        }
    } else if !op.transitions.contains_key("native_rebuild") {
        return Err(conflict());
    }
    if op.native_directory.as_ref() != Some(&FileIdentity::read(&backup)?)
        || state::exists(prepared)?
    {
        op.transition("native_rebuild", Transition::Uncertain)?;
        return Err(conflict());
    }
    state::sync_dir(staging)?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(prepared)
        .map_err(state::io_error)?;
    state::sync_dir(staging)?;
    op.native_directory = Some(FileIdentity::read(prepared)?);
    op.transition("native_rebuild", Transition::Complete)
}

fn prove_incomplete(op: &Operation, path: &Path) -> Result<(), SetupError> {
    let conflict = || {
        state::conflict(
            "Staged repository has conflicting or unrecognized native state; preserve it for inspection instead of rebuilding.",
        )
    };
    // Reject unexpected files and links before considering a native partial tree.
    for entry in fs::read_dir(path).map_err(state::io_error)? {
        let entry = entry.map_err(state::io_error)?;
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
    let rid = RepoId::from_str(required(&op.rid, "RID")?).map_err(native_error)?;
    let repo = Repository::open(path, rid).map_err(native_error)?;
    let key = git_email_key(required(&op.did, "creator")?)?;
    let branch = required(&op.branch, "branch")?;
    let namespace = format!("refs/namespaces/{key}/refs/");
    let initial = git::raw::Oid::from_str(required(&op.initial_commit, "initial commit")?)
        .map_err(native_error)?;
    let expected = saved_doc(op)?.encode().map_err(native_error)?.1;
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
fn check_plain_tree(path: &Path) -> Result<(), SetupError> {
    for entry in fs::read_dir(path).map_err(state::io_error)? {
        let entry = entry.map_err(state::io_error)?;
        let kind = entry.file_type().map_err(state::io_error)?;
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
fn tree_has_files(path: &Path) -> Result<bool, SetupError> {
    for entry in fs::read_dir(path).map_err(state::io_error)? {
        let entry = entry.map_err(state::io_error)?;
        if entry.file_type().map_err(state::io_error)?.is_file() || tree_has_files(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}
