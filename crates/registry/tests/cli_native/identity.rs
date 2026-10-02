use super::*;

fn storage(home: &Path, rid: &str) -> PathBuf {
    home.join("storage").join(rid.trim_start_matches("rad:"))
}

fn git(
    home: &Path,
    repository: &Path,
    arguments: &[&str],
    input: Option<&[u8]>,
    check: bool,
    environment: &[(&str, &OsStr)],
) -> Output {
    let mut command = command(Path::new("git"), home);
    command
        .arg("-C")
        .arg(repository)
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in environment {
        command.env(name, value);
    }
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().expect("spawn Git command");
    if let Some(input) = input {
        child
            .stdin
            .take()
            .expect("piped Git stdin")
            .write_all(input)
            .expect("write Git input");
    }
    let output = child.wait_with_output().expect("wait for Git command");
    if check {
        assert!(
            output.status.success(),
            "git failed: {}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    }
    output
}

fn output_text(output: Output) -> String {
    String::from_utf8(output.stdout)
        .expect("UTF-8 command output")
        .trim()
        .to_owned()
}

fn ref_oid(home: &Path, rid: &str, reference: &str) -> String {
    output_text(git(
        home,
        &storage(home, rid),
        &["rev-parse", "--verify", reference],
        None,
        true,
        &[],
    ))
}

fn assert_ref_absent(home: &Path, rid: &str, reference: &str) {
    let output = git(
        home,
        &storage(home, rid),
        &["rev-parse", "--verify", reference],
        None,
        false,
        &[],
    );
    assert!(!output.status.success(), "unexpected ref {reference}");
}

fn wait_for_peer(rad: &Path, home: &Path, peer: &str) {
    let mut last = None;
    for _ in 0..200 {
        let output = run(rad, ["node", "status"], home, None, None, false);
        if output.status.success() && String::from_utf8_lossy(&output.stdout).contains(peer) {
            return;
        }
        last = Some(output);
        std::thread::sleep(Duration::from_millis(50));
    }
    let detail = last.map_or_else(
        || "no status result".to_owned(),
        |output| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&output.stdout)
            )
        },
    );
    panic!("node did not connect to {peer}: {detail}");
}

fn fetch(rad: &Path, home: &Path, rid: &str, seed: &str) {
    run(
        rad,
        ["sync", "--fetch", "--timeout", "30s", "--seed", seed, rid],
        home,
        None,
        None,
        true,
    );
}

struct Fixture {
    _creator_node: Node,
    _peer_node: Node,
    root: TempDir,
    seed: PathBuf,
    peer: PathBuf,
    checkout: PathBuf,
    creator_address: String,
    peer_address: String,
    creator_nid: String,
    creator_identity: String,
    peer_nid: String,
    peer_identity: Option<String>,
    peer_tip: Option<String>,
    rid: String,
}

impl Fixture {
    #[allow(clippy::too_many_lines)]
    fn new(rad: &Path) -> Self {
        let root = TempDir::new();
        let seed = root.0.join("seed");
        let creator = root.0.join("creator");
        let peer = root.0.join("peer");
        let checkout = root.0.join("peer-checkout");
        auth(rad, &seed, "seed");
        auth(rad, &creator, "creator");
        auth(rad, &peer, "peer");
        let (rid, _) = repository(rad, &root.0, &creator, "public");
        let creator_nid = nid(rad, &creator);
        let peer_nid = nid(rad, &peer);
        run(
            rad,
            ["seed", "--scope", "all", "--no-fetch", &rid],
            &creator,
            None,
            None,
            true,
        );
        let (creator_node, creator_port) = Node::start(rad, &creator, &[]);
        let creator_address = format!("{creator_nid}@127.0.0.1:{creator_port}");
        let (peer_node, peer_port) =
            Node::start(rad, &peer, std::slice::from_ref(&creator_address));
        wait_for_peer(rad, &peer, &creator_nid);
        run(
            rad,
            ["seed", "--scope", "all", "--no-fetch", &rid],
            &peer,
            None,
            None,
            true,
        );
        fetch(rad, &peer, &rid, &creator_nid);
        run(
            rad,
            [
                "clone",
                "--seed",
                &creator_nid,
                &rid,
                checkout.to_str().expect("UTF-8 checkout"),
            ],
            &peer,
            None,
            None,
            true,
        );
        git(
            &peer,
            &checkout,
            &["config", "user.name", "Peer"],
            None,
            true,
            &[],
        );
        let email = format!("peer@{peer_nid}");
        git(
            &peer,
            &checkout,
            &["config", "user.email", &email],
            None,
            true,
            &[],
        );
        Self::push(rad, &peer, &checkout);
        let requested_delegate = format!("did:key:{peer_nid}");
        let refused = run(
            rad,
            [
                "id",
                "update",
                "--delegate",
                &requested_delegate,
                "--title",
                "Peer self-delegation",
                "--description",
                "native identity boundary test",
                "--repo",
                &rid,
                "--no-confirm",
            ],
            &peer,
            None,
            None,
            false,
        );
        assert!(!refused.status.success());
        assert!(
            format!(
                "{}{}",
                String::from_utf8_lossy(&refused.stdout),
                String::from_utf8_lossy(&refused.stderr)
            )
            .contains("is not a delegate")
        );
        let creator_identity = ref_oid(&creator, &rid, "refs/rad/id");
        assert_eq!(ref_oid(&peer, &rid, "refs/rad/id"), creator_identity);
        Self {
            _creator_node: creator_node,
            _peer_node: peer_node,
            root,
            seed,
            peer,
            checkout,
            creator_address,
            peer_address: format!("{peer_nid}@127.0.0.1:{peer_port}"),
            creator_nid,
            creator_identity,
            peer_nid,
            peer_identity: None,
            peer_tip: None,
            rid,
        }
    }

    fn push(rad: &Path, home: &Path, checkout: &Path) {
        push(rad, home, checkout, "master");
    }

    fn seed_policy(&self, rad: &Path) {
        run(
            rad,
            ["seed", "--scope", "all", "--no-fetch", &self.rid],
            &self.seed,
            None,
            None,
            true,
        );
    }

    fn fetch_seed(&self, rad: &Path, address: &str, peer: &str) {
        let (node, _) = Node::start(rad, &self.seed, &[address.to_owned()]);
        wait_for_peer(rad, &self.seed, peer);
        fetch(rad, &self.seed, &self.rid, peer);
        drop(node);
    }

    #[allow(clippy::too_many_lines)]
    fn publish(&mut self, rad: &Path) {
        let peer_did = format!("did:key:{}", self.peer_nid);
        let identity_spec = format!("{}:embeds/radicle.json", self.creator_identity);
        let document = git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["show", &identity_spec],
            None,
            true,
            &[],
        );
        let mut document: Value =
            serde_json::from_slice(&document.stdout).expect("parse identity document");
        document["delegates"]
            .as_array_mut()
            .expect("identity delegates")
            .push(json!(peer_did));
        let document = serde_json::to_vec(&document).expect("serialize identity document");
        let identity_blob = output_text(git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["hash-object", "-w", "--stdin"],
            Some(&document),
            true,
            &[],
        ));
        let index = self.root.0.join("peer-identity.index");
        let index_environment = [("GIT_INDEX_FILE", index.as_os_str())];
        git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["read-tree", &self.creator_identity],
            None,
            true,
            &index_environment,
        );
        git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &[
                "update-index",
                "--cacheinfo",
                "100644",
                &identity_blob,
                "embeds/radicle.json",
            ],
            None,
            true,
            &index_environment,
        );
        let tree = output_text(git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["write-tree"],
            None,
            true,
            &index_environment,
        ));
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_secs();
        let unsigned = format!(
            "tree {tree}\nparent {}\nauthor peer <peer@{}> {timestamp} +0000\ncommitter peer <peer@{}> {timestamp} +0000\n\nAdd peer as delegate\n",
            self.creator_identity, self.peer_nid, self.peer_nid
        )
        .into_bytes();
        let key = self.peer.join("keys/radicle");
        let signature = run(
            Path::new("ssh-keygen"),
            [
                OsStr::new("-Y"),
                OsStr::new("sign"),
                OsStr::new("-f"),
                key.as_os_str(),
                OsStr::new("-n"),
                OsStr::new("radicle"),
                OsStr::new("-"),
            ],
            &self.peer,
            None,
            Some(&unsigned),
            true,
        )
        .stdout;
        let signature = signature.strip_suffix(b"\n").unwrap_or(&signature);
        assert!(signature.starts_with(b"-----BEGIN SSH SIGNATURE-----"));
        let split = unsigned
            .windows(2)
            .position(|pair| pair == b"\n\n")
            .expect("identity commit headers and message");
        let mut signed = Vec::new();
        signed.extend_from_slice(&unsigned[..split]);
        signed.extend_from_slice(b"\ngpgsig ");
        for (index, line) in signature.split(|byte| *byte == b'\n').enumerate() {
            if index > 0 {
                signed.extend_from_slice(b"\n ");
            }
            signed.extend_from_slice(line);
        }
        signed.extend_from_slice(b"\n\n");
        signed.extend_from_slice(&unsigned[split + 2..]);
        let peer_identity = output_text(git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(&signed),
            true,
            &[],
        ));
        let identity_ref = format!("refs/namespaces/{}/refs/rad/id", self.peer_nid);
        git(
            &self.peer,
            &storage(&self.peer, &self.rid),
            &["update-ref", &identity_ref, &peer_identity],
            None,
            true,
            &[],
        );
        let sigrefs = format!("refs/namespaces/{}/refs/rad/sigrefs", self.peer_nid);
        let sigrefs_before = ref_oid(&self.peer, &self.rid, &sigrefs);
        fs::write(self.checkout.join("peer-publication"), b"peer\n")
            .expect("write peer publication");
        git(
            &self.peer,
            &self.checkout,
            &["add", "peer-publication"],
            None,
            true,
            &[],
        );
        git(
            &self.peer,
            &self.checkout,
            &["commit", "-qm", "Publish peer refs"],
            None,
            true,
            &[],
        );
        Self::push(rad, &self.peer, &self.checkout);
        assert_ne!(ref_oid(&self.peer, &self.rid, &sigrefs), sigrefs_before);
        assert_eq!(ref_oid(&self.peer, &self.rid, &identity_ref), peer_identity);
        assert_eq!(
            ref_oid(&self.peer, &self.rid, "refs/rad/id"),
            self.creator_identity
        );
        self.peer_tip = Some(ref_oid(
            &self.peer,
            &self.rid,
            &format!("refs/namespaces/{}/refs/heads/master", self.peer_nid),
        ));
        self.peer_identity = Some(peer_identity);
    }

    fn status_delegates(&self, rad: &Path) -> Vec<String> {
        let ledger = self.root.0.join("identity-ledger.sqlite3");
        if !ledger.exists() {
            let (output, envelope) = registry(
                [
                    "--ledger",
                    ledger.to_str().expect("UTF-8 ledger"),
                    "--rad-home",
                    self.seed.to_str().expect("UTF-8 seed"),
                    "--rad",
                    rad.to_str().expect("UTF-8 Radicle binary"),
                    "add",
                    &self.rid,
                    "--signer",
                    &self.creator_nid,
                    "--no-reconcile",
                ],
                &self.seed,
            );
            assert!(output.status.success(), "{envelope}");
        }
        let (output, envelope) = registry(
            [
                "--ledger",
                ledger.to_str().expect("UTF-8 ledger"),
                "--rad-home",
                self.seed.to_str().expect("UTF-8 seed"),
                "--rad",
                rad.to_str().expect("UTF-8 Radicle binary"),
                "status",
                &self.rid,
            ],
            &self.seed,
        );
        assert!(output.status.success(), "{envelope}");
        envelope["status"]["delegates"]
            .as_array()
            .expect("status delegates")
            .iter()
            .map(|delegate| delegate["nid"].as_str().expect("delegate NID").to_owned())
            .collect()
    }

    fn assert_creator_identity(&self, rad: &Path) {
        let delegates = self.status_delegates(rad);
        assert_eq!(delegates.len(), 1);
        assert_eq!(delegates[0], self.creator_nid);
        assert_eq!(
            ref_oid(&self.seed, &self.rid, "refs/rad/id"),
            self.creator_identity
        );
    }

    fn assert_peer_namespace(&self) {
        let prefix = format!("refs/namespaces/{}/", self.peer_nid);
        assert_eq!(
            ref_oid(&self.seed, &self.rid, &format!("{prefix}refs/heads/master")),
            *self.peer_tip.as_ref().expect("published peer tip")
        );
        for reference in ["refs/rad/root", "refs/rad/sigrefs"] {
            ref_oid(&self.seed, &self.rid, &format!("{prefix}{reference}"));
        }
        assert_eq!(
            ref_oid(&self.seed, &self.rid, &format!("{prefix}refs/rad/id")),
            *self
                .peer_identity
                .as_ref()
                .expect("published peer identity")
        );
    }
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn first_native_fetch_from_non_delegate_preserves_creator_identity() {
    let rad = rad();
    let mut fixture = Fixture::new(&rad);
    fixture.publish(&rad);
    assert!(!storage(&fixture.seed, &fixture.rid).exists());
    fixture.seed_policy(&rad);
    assert!(!storage(&fixture.seed, &fixture.rid).exists());
    fixture.fetch_seed(&rad, &fixture.peer_address, &fixture.peer_nid);
    fixture.assert_creator_identity(&rad);
    fixture.assert_peer_namespace();
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn later_native_fetch_ignores_non_delegate_identity_revision() {
    let rad = rad();
    let mut fixture = Fixture::new(&rad);
    fixture.seed_policy(&rad);
    fixture.fetch_seed(&rad, &fixture.creator_address, &fixture.creator_nid);
    fixture.assert_creator_identity(&rad);
    let identity_ref = format!("refs/namespaces/{}/refs/rad/id", fixture.peer_nid);
    assert_ref_absent(&fixture.seed, &fixture.rid, &identity_ref);
    fixture.publish(&rad);
    fixture.fetch_seed(&rad, &fixture.peer_address, &fixture.peer_nid);
    fixture.assert_creator_identity(&rad);
    fixture.assert_peer_namespace();
}

#[test]
#[ignore = "requires pinned Radicle 1.10.3"]
fn raw_git_import_exposes_non_delegate_identity_revision() {
    let rad = rad();
    let mut fixture = Fixture::new(&rad);
    fixture.seed_policy(&rad);
    fixture.fetch_seed(&rad, &fixture.creator_address, &fixture.creator_nid);
    fixture.assert_creator_identity(&rad);
    fixture.publish(&rad);
    let peer_identity = fixture
        .peer_identity
        .as_ref()
        .expect("published peer identity");
    let source = storage(&fixture.peer, &fixture.rid);
    git(
        &fixture.seed,
        &storage(&fixture.seed, &fixture.rid),
        &[
            "fetch",
            "--no-tags",
            source.to_str().expect("UTF-8 source storage"),
            peer_identity,
        ],
        None,
        true,
        &[],
    );
    git(
        &fixture.seed,
        &storage(&fixture.seed, &fixture.rid),
        &["update-ref", "refs/rad/id", peer_identity],
        None,
        true,
        &[],
    );
    assert_eq!(
        fixture.status_delegates(&rad),
        [fixture.creator_nid.clone(), fixture.peer_nid.clone()]
    );
    assert_eq!(
        ref_oid(&fixture.seed, &fixture.rid, "refs/rad/id"),
        *peer_identity
    );
}
