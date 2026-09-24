#!/usr/bin/env python3
"""Real-process acceptance for WF-3.3.1 public-created recovery.

This deliberately imports the seed-tools native fixture from the checkout named
by ``WEFORGE_SEED_TOOLS``.  It does not copy the service, profile, node, TLS or
cleanup lifecycle: the small launcher below only supplies the Task 4 fault
seam (a reserved service port and durable, action-selective response drops).
"""

import hashlib
import json
import os
from contextlib import contextmanager
from pathlib import Path
import signal
import socket
import sqlite3
import subprocess
import sys
import time
import unittest


SEED_TOOLS = os.environ.get("WEFORGE_SEED_TOOLS")
BIN = os.environ.get("WEFORGE_TEST_BIN")
CLI_DEADLINE = 1.0
CLI_SCHEDULING_TOLERANCE = 2.0
CLI_SUBPROCESS_GUARD = 10
if not SEED_TOOLS or not Path(SEED_TOOLS).is_dir():
    raise SystemExit("missing prerequisite: set WEFORGE_SEED_TOOLS to the seed-tools checkout")
if not BIN or not Path(BIN).is_file():
    raise SystemExit("missing prerequisite: set WEFORGE_TEST_BIN to an absolute built weforge binary")
if not Path(BIN).is_absolute():
    raise SystemExit("missing prerequisite: WEFORGE_TEST_BIN must be absolute")

SEED_TOOLS = Path(SEED_TOOLS).resolve()
BIN = Path(BIN)
for required in ("tests/test_seed_remote_native.py", "tests/test_subscriptions.py", "tools/seed_remote.py"):
    if not (SEED_TOOLS / required).is_file():
        raise SystemExit(f"missing prerequisite: WEFORGE_SEED_TOOLS lacks {required}")
sys.path.insert(0, str(SEED_TOOLS / "tests"))
import test_seed_remote_native as remote  # noqa: E402


class PublicNativeTests(remote.SeedRemoteNativeTests):
    """CLI-only proof over seed-tools' disposable authenticated native fixture."""

    def setUp(self):
        super().setUp()
        self._service_port = None
        self._reservation = None

    def tearDown(self):
        if self._reservation is not None:
            self._reservation.close()
            self._reservation = None
        super().tearDown()

    def _reserve_service_port(self):
        if self._service_port is None:
            self._reservation = socket.socket()
            self._reservation.bind(("127.0.0.1", 0))
            self._service_port = self._reservation.getsockname()[1]
        return self._service_port

    def _free_port(self):
        # The inherited service helper asks this at every restart.  Returning
        # the original reservation is a guard that the recovery really uses
        # the same recorded endpoint, not a convenient new service binding.
        return self._reserve_service_port()

    def _start_service(self, home, certificate, tls_key, admission, *, fault=None):
        port = self._reserve_service_port()
        if self._reservation is not None:
            self._reservation.close()
            self._reservation = None
        fault_dir = self.root / "service-fault"
        fault_dir.mkdir(exist_ok=True)
        if fault is not None:
            (fault_dir / "mode").write_text(fault)
        else:
            (fault_dir / "mode").unlink(missing_ok=True)
        arguments = [
            "--rad-home", str(home), "--rad", str(remote.RAD),
            "--bind", "127.0.0.1", "--port", str(port),
            "--cert", str(certificate), "--key", str(tls_key),
            "--admission", str(admission),
        ]
        # A marker and append-only log are filesystem state because seed_remote
        # guardians fork; a closure or module boolean would not coordinate the
        # following connection/process restart.
        launcher = r'''
import json, os, sys, time
sys.path.insert(0, sys.argv[1])
from tools import seed_remote
fault = sys.argv[2]
original = seed_remote._send_frame
def logged(connection, value, maximum, *, deadline=None):
    action = value.get("action") if isinstance(value, dict) else None
    if action:
        with open(os.path.join(fault, "actions.jsonl"), "a", encoding="utf-8") as stream:
            stream.write(json.dumps({"action": action, "ok": value.get("ok")}) + "\n")
    mode_path = os.path.join(fault, "mode")
    mode = open(mode_path).read().strip() if os.path.exists(mode_path) else ""
    marker = os.path.join(fault, "dropped")
    if action and value.get("ok") and mode == "malformed":
        open(marker, "a").close()
        connection.sendall(b'{"not":"a seed response"}\n')
        return
    if action and value.get("ok") and mode == action and not os.path.exists(marker):
        open(marker, "x").close()
        return
    if action and os.path.exists(marker) and mode in {"accept", "resume"}:
        # Enough to outlive the short CLI deadline, but bounded so every
        # guardian can be reaped by the inherited service cleanup.
        time.sleep(3)
        return
    return original(connection, value, maximum, deadline=deadline)
seed_remote._send_frame = logged
sys.argv = [sys.argv[0], *sys.argv[3:]]
raise SystemExit(seed_remote.main())
'''
        log = self.root / f"seed-remote-{fault or 'normal'}.log"
        stream = log.open("wb")
        process = subprocess.Popen(
            [sys.executable, "-c", launcher, str(SEED_TOOLS), str(fault_dir), *arguments],
            cwd=SEED_TOOLS, env=self._clean_environment(), stdout=stream,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        stream.close()
        self._services.append((process, log))
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if process.poll() is not None:
                self.fail(f"remote service exited: {log.read_text(errors='replace')}")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                    return process, port
            except OSError:
                time.sleep(0.05)
        self.fail(f"remote service did not listen: {log.read_text(errors='replace')}")

    def _stop_service(self, process, log):
        """Stop this service and its forked guardians before waiting."""
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=10)
        if process in [item[0] for item in self._services]:
            self._services = [item for item in self._services if item[0] is not process]
        if process.returncode not in (0, -signal.SIGTERM):
            self.fail(f"remote service failed ({process.returncode}): {log.read_text(errors='replace')}")

    def _environment(self, home, config, *, agent=None, passphrase=None):
        env = self._clean_environment(agent=agent)
        native_bin = str(remote.RAD.parent)
        env.update({
            "HOME": str(home), "RAD_HOME": str(home),
            "WEFORGE_DEV_SEED_CONFIG": str(config),
            "PATH": native_bin + os.pathsep + env.get("PATH", ""),
            "GIT_CONFIG_NOSYSTEM": "1",
        })
        if passphrase is not None:
            env["RAD_PASSPHRASE"] = passphrase
        return env

    @contextmanager
    def _node_using_agent(self, home, agent):
        """Reuse the native node fixture while exposing the disposable agent."""
        previous = os.environ.get("SSH_AUTH_SOCK")
        original_popen = subprocess.Popen

        def launch(command, *args, **kwargs):
            if command and Path(command[0]).name == "radicle-node":
                environment = kwargs["env"].copy()
                environment["SSH_AUTH_SOCK"] = str(agent)
                # The pinned node launcher needs the profile credential during
                # startup; the product CLI below still signs through the agent.
                environment["RAD_PASSPHRASE"] = "weforge-test-pass"
                kwargs["env"] = environment
            return original_popen(command, *args, **kwargs)

        subprocess.Popen = launch
        os.environ["SSH_AUTH_SOCK"] = str(agent)
        try:
            with self._node(home) as port:
                yield port
        finally:
            subprocess.Popen = original_popen
            if previous is None:
                os.environ.pop("SSH_AUTH_SOCK", None)
            else:
                os.environ["SSH_AUTH_SOCK"] = previous

    def _cli(self, cwd, home, config, *args, timeout=20, agent=None, passphrase=None):
        result = subprocess.run(
            [str(BIN), *args], cwd=cwd,
            env=self._environment(home, config, agent=agent, passphrase=passphrase),
            text=True, capture_output=True, timeout=timeout,
        )
        self.assertTrue(result.stdout.strip(), result.stderr)
        try:
            return result, json.loads(result.stdout)
        except json.JSONDecodeError as exc:
            self.fail(f"CLI did not return JSON: {result.stdout!r}; {result.stderr!r}: {exc}")

    def _timed_cli(self, cwd, home, config, *args, agent=None, passphrase=None):
        started = time.monotonic()
        result, value = self._cli(
            cwd, home, config, *args, timeout=CLI_SUBPROCESS_GUARD,
            agent=agent, passphrase=passphrase,
        )
        elapsed = time.monotonic() - started
        self.assertLessEqual(
            elapsed, CLI_DEADLINE + CLI_SCHEDULING_TOLERANCE,
            f"{args!r} exceeded the one-second CLI deadline plus the "
            f"{CLI_SCHEDULING_TOLERANCE:g}s scheduling tolerance: {elapsed:.3f}s",
        )
        return result, value, elapsed

    def _seed_config(self, certificate, nid, node_port):
        config = self.root / "weforge-seed.json"
        config.write_text(json.dumps({
            "version": 1,
            "service": {"host": "127.0.0.1", "port": self._reserve_service_port(),
                        "server_name": "localhost", "ca_file": str(certificate)},
            "seed": {"nid": nid, "address": f"127.0.0.1:{node_port}"},
        }))
        return config

    def _tls_material(self, prefix="seed"):
        """Create a CA and leaf separately; rustls rejects a CA as a leaf."""
        ca, ca_key = self.root / f"{prefix}-ca.crt", self.root / f"{prefix}-ca.key"
        key = self.root / f"{prefix}-leaf.key"
        request = self.root / f"{prefix}-leaf.csr"
        certificate = self.root / f"{prefix}-leaf.crt"
        extension = self.root / f"{prefix}-leaf.ext"
        extension.write_text("subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\n")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", ca_key,
                        "-out", ca, "-days", "1", "-subj", "/CN=weforge test CA",
                        "-addext", "basicConstraints=critical,CA:TRUE"], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["openssl", "req", "-newkey", "rsa:2048", "-nodes", "-keyout", key, "-out", request,
                        "-subj", "/CN=localhost"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["openssl", "x509", "-req", "-in", request, "-CA", ca, "-CAkey", ca_key,
                        "-CAcreateserial", "-out", certificate, "-days", "1", "-extfile", extension], check=True,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return ca, certificate, key

    @staticmethod
    def _journal(home, project):
        pointer = subprocess.run(
            ["git", "-C", project, "config", "--get", "weforge.operation"],
            text=True, capture_output=True, check=True,
        ).stdout.strip()
        path = Path(pointer)
        assert path.is_file(), pointer
        return path, json.loads(path.read_text())

    def _actions(self):
        log = self.root / "service-fault" / "actions.jsonl"
        return [json.loads(line)["action"] for line in log.read_text().splitlines()] if log.exists() else []

    @staticmethod
    def _durable_service_record(home, rid):
        with sqlite3.connect(Path(home) / "weforge" / "seed-operations.sqlite3") as database:
            row = database.execute(
                "select rid, creator_nid, branch, initial_commit, receiver_nid, "
                "accepted_at, receipt_json from operations where rid = ?",
                (rid,),
            ).fetchone()
        if row is None:
            raise AssertionError(f"service has no durable operation row for {rid}")
        receipt = json.loads(row[6]) if row[6] is not None else None
        return {
            "rid": row[0],
            "target": {
                "creator_nid": row[1], "branch": row[2], "initial_commit": row[3],
            },
            "receiver_nid": row[4], "accepted_at": row[5], "receipt": receipt,
        }

    def _create_unrelated(self, operator):
        self.home = operator
        rid = self._repository("public", name="preserved-b")
        self._rad(operator, "seed", "--scope", "all", "--no-fetch", rid)
        return rid, self._fingerprint(operator), self._storage_fingerprint(operator, rid), self._policies()

    def _assert_not_ready(self, result, value):
        self.assertNotEqual(result.returncode, 0, (result.stdout, result.stderr))
        self.assertEqual(value["status"], "incomplete")
        self.assertEqual(value["visibility"], "public")

    def test_creation_timeout_then_real_service_receipt_preserves_unrelated_state(self):
        operator, creator = self.home, self.root / "creator"
        self._create_identity(creator, "creator")
        b_rid, _, _, _ = self._create_unrelated(operator)
        operator_nid = self._rad(operator, "self", "--did").stdout.strip().removeprefix("did:key:")
        ca, certificate, tls_key = self._tls_material()
        admission = self.root / "admission.json"
        with self._node(operator) as receiver_port, self._node(creator) as creator_port:
            operator_before = self._fingerprint(operator)
            b_before = self._storage_fingerprint(operator, b_rid)
            policies_before = self._policies()
            config = self._seed_config(ca, operator_nid, receiver_port)
            # Service intentionally absent: the short override proves local
            # readiness is useful without remote readiness.
            first, first_value, _unavailable_elapsed = self._timed_cli(
                self.root, creator, config, "new", "my-project", "--public", "--no-install",
                "--external-node", "--json", "--timeout", "1s",
            )
            self._assert_not_ready(first, first_value)
            project = self.root / "my-project"
            journal_path, journal = self._journal(creator, project)
            target = journal["public_seed"]["target"]
            self.assertEqual(journal["transitions"]["local_ready"], "complete")
            self.assertIsNone(journal["public_seed"]["receipt"])
            self.assertEqual(target["rid"], first_value["rid"])
            self.assertEqual(target["creator_nid"], self._rad(creator, "self", "--did").stdout.strip().removeprefix("did:key:"))
            self.assertEqual(target["initial_tree"], subprocess.run(["git", "-C", project, "show", "-s", "--format=%T", target["initial_commit"]], text=True, capture_output=True, check=True).stdout.strip())
            self._write_admission(admission, target["rid"], target["creator_nid"], target["creator_nid"])
            service, port = self._start_service(operator, certificate, tls_key, admission)
            self.assertEqual(port, self._service_port)
            resumed, ready = self._cli(project, creator, config, "init", "--json", "--timeout", "20s", timeout=35)
            self.assertEqual(resumed.returncode, 0, (resumed.stdout, resumed.stderr))
            self.assertEqual(ready["status"], "ready")
            self.assertEqual(ready["visibility"], "public")
            journal = json.loads(journal_path.read_text())
            receipt = journal["public_seed"]["receipt"]
            self.assertEqual(receipt["rid"], target["rid"])
            self.assertEqual(receipt["receiver_nid"], operator_nid)
            self.assertEqual(receipt["target"], {key: target[key] for key in ("creator_nid", "branch", "initial_commit")})
            storage = operator / "storage" / target["rid"].removeprefix("rad:")
            self.assertEqual(self._git_oid(storage, target["initial_commit"]), target["initial_commit"])
            self.assertEqual(subprocess.run(["git", "-C", storage, "show", "-s", "--format=%T", target["initial_commit"]], text=True, capture_output=True, check=True).stdout.strip(), target["initial_tree"])
            self.assertEqual(self._git_oid(storage, f"refs/namespaces/{target['creator_nid']}/refs/heads/main"), receipt["branch_tip"])
            with sqlite3.connect(operator / "weforge" / "seed-operations.sqlite3") as database:
                self.assertEqual(database.execute("select count(*) from operations where rid = ?", (target["rid"],)).fetchone()[0], 1)
            self.assertEqual(self._storage_fingerprint(operator, b_rid), b_before)
            self.assertEqual(self._fingerprint(operator), operator_before)
            self.assertEqual(self._policies(), sorted(policies_before + [(target["rid"], "all", "allow")]))
            self.assertEqual(self._actions()[:2], ["get", "accept"])
            self._stop_service(service, self.root / "seed-remote-normal.log")

    def test_dropped_accept_resumes_through_new_and_completed_rerun_preserves_work(self):
        operator, creator = self.home, self.root / "creator"
        self._create_identity(creator, "creator")
        ca, certificate, tls_key = self._tls_material()
        admission = self.root / "admission.json"
        operator_nid = self._rad(operator, "self", "--did").stdout.strip().removeprefix("did:key:")
        with self._node(operator) as receiver_port, self._node(creator) as _creator_port:
            config = self._seed_config(ca, operator_nid, receiver_port)
            first, value = self._cli(self.root, creator, config, "new", "my-project", "--public", "--no-install", "--external-node", "--json", "--timeout", "1s")
            self._assert_not_ready(first, value)
            project = self.root / "my-project"
            path, state = self._journal(creator, project)
            target = state["public_seed"]["target"]
            self._write_admission(admission, target["rid"], target["creator_nid"], target["creator_nid"])
            dropped, _ = self._start_service(operator, certificate, tls_key, admission, fault="accept")
            lost, lost_value, _dropped_elapsed = self._timed_cli(
                self.root, creator, config, "new", "my-project", "--json", "--timeout", "1s",
            )
            self._assert_not_ready(lost, lost_value)
            self.assertTrue((self.root / "service-fault" / "dropped").exists(), (lost.stdout, lost.stderr, self._actions()))
            with sqlite3.connect(operator / "weforge" / "seed-operations.sqlite3") as database:
                self.assertEqual(database.execute("select count(*) from operations where rid = ?", (target["rid"],)).fetchone()[0], 1)
            self._stop_service(dropped, self.root / "seed-remote-accept.log")
            (self.root / "service-fault" / "dropped").unlink()
            service, _ = self._start_service(operator, certificate, tls_key, admission)
            recovered, recovered_value = self._cli(self.root, creator, config, "new", "my-project", "--json", "--timeout", "20s", timeout=35)
            self.assertEqual(recovered.returncode, 0, recovered.stderr)
            self.assertEqual(recovered_value["status"], "ready")
            first_receipt = json.loads(path.read_text())["public_seed"]["receipt"]
            (project / "later").write_text("later\n")
            (project / "staged").write_text("staged\n")
            subprocess.run(["git", "-C", project, "add", "staged"], check=True)
            (project / "untracked").write_text("untracked\n")
            subprocess.run(["git", "-C", project, "add", "later"], check=True)
            subprocess.run(["git", "-C", project, "commit", "-qm", "later"], check=True)
            self._stop_service(service, self.root / "seed-remote-normal.log")
            # A completed CLI rerun needs no service action and must preserve
            # the immutable first receipt plus all later ordinary work.
            actions_before_rerun = self._actions()
            rerun, rerun_value = self._cli(project, creator, config, "init", "--json", "--timeout", "3s")
            self.assertEqual(rerun.returncode, 0, rerun.stderr)
            self.assertEqual(rerun_value["status"], "ready")
            self.assertEqual(json.loads(path.read_text())["public_seed"]["receipt"], first_receipt)
            self.assertEqual((project / "later").read_text(), "later\n")
            self.assertEqual((project / "staged").read_text(), "staged\n")
            self.assertEqual((project / "untracked").read_text(), "untracked\n")
            self.assertEqual(self._actions(), actions_before_rerun)

    def test_dropped_first_receipt_resumes_through_init_after_descendant_and_dirty_work(self):
        operator, creator = self.home, self.root / "creator"
        self._create_identity(creator, "creator")
        ca, certificate, tls_key = self._tls_material()
        admission = self.root / "admission.json"
        operator_nid = self._rad(operator, "self", "--did").stdout.strip().removeprefix("did:key:")
        with self._node(operator) as receiver_port, self._node(creator):
            config = self._seed_config(ca, operator_nid, receiver_port)
            creator_config_before = json.loads((creator / "config.json").read_text())
            creator_profile_before = self._fingerprint(creator)
            creator_key_before = {
                path: digest for path, digest in creator_profile_before.items()
                if path.startswith("keys/")
            }
            first, value = self._cli(self.root, creator, config, "new", "my-project", "--public", "--no-install", "--external-node", "--json", "--timeout", "1s")
            self._assert_not_ready(first, value)
            project = self.root / "my-project"
            path, state = self._journal(creator, project)
            target = state["public_seed"]["target"]
            self._write_admission(admission, target["rid"], target["creator_nid"], target["creator_nid"])
            dropped, _ = self._start_service(operator, certificate, tls_key, admission, fault="resume")
            lost, lost_value, _dropped_elapsed = self._timed_cli(
                self.root, creator, config, "new", "my-project", "--json", "--timeout", "1s",
            )
            self._assert_not_ready(lost, lost_value)
            self.assertTrue((self.root / "service-fault" / "dropped").exists())
            self.assertEqual(self._actions()[:3], ["get", "accept", "resume"])
            service_record_after_drop = self._durable_service_record(operator, target["rid"])
            self.assertIsNotNone(service_record_after_drop["receipt"])
            original_target = dict(target)
            self.assertEqual(service_record_after_drop["rid"], original_target["rid"])
            self.assertEqual(
                service_record_after_drop["target"],
                {key: original_target[key] for key in ("creator_nid", "branch", "initial_commit")},
            )
            self._stop_service(dropped, self.root / "seed-remote-resume.log")
            # The initial target is immutable while ordinary later developer
            # work remains untouched. Push only the descendant so receipt
            # readback can prove the seed saw it; leave staged/untracked work.
            (project / "descendant").write_text("descendant\n")
            subprocess.run(["git", "-C", project, "add", "descendant"], check=True)
            subprocess.run(["git", "-C", project, "commit", "-qm", "descendant"], check=True)
            pushed = subprocess.run(["git", "-C", project, "push"], env=self._environment(creator, config), text=True, capture_output=True)
            self.assertEqual(pushed.returncode, 0, (pushed.stdout, pushed.stderr))
            descendant = subprocess.run(["git", "-C", project, "rev-parse", "HEAD"], text=True, capture_output=True, check=True).stdout.strip()
            (project / "staged").write_text("staged\n")
            subprocess.run(["git", "-C", project, "add", "staged"], check=True)
            (project / "untracked").write_text("untracked\n")
            tracked = project / "README.md"
            tracked_before = tracked.read_bytes()
            tracked.write_bytes(tracked_before + b"tracked but unstaged\n")
            service, port = self._start_service(operator, certificate, tls_key, admission)
            self.assertEqual(port, self._service_port)
            ready_process, ready = self._cli(project, creator, config, "init", "--json", "--timeout", "20s", timeout=35)
            self.assertEqual(ready_process.returncode, 0, ready_process.stderr)
            self.assertEqual(ready["status"], "ready")
            final_journal = self._journal(creator, project)[1]
            self.assertEqual(final_journal["public_seed"]["target"], original_target)
            receipt = json.loads(path.read_text())["public_seed"]["receipt"]
            self.assertEqual(receipt, service_record_after_drop["receipt"])
            self.assertEqual(receipt["rid"], original_target["rid"])
            self.assertEqual(receipt["target"], service_record_after_drop["target"])
            self.assertEqual(receipt["target"]["initial_commit"], original_target["initial_commit"])
            self.assertEqual(subprocess.run(["git", "-C", project, "rev-parse", "HEAD"], text=True, capture_output=True, check=True).stdout.strip(), descendant)
            self.assertEqual((project / "staged").read_text(), "staged\n")
            self.assertEqual((project / "untracked").read_text(), "untracked\n")
            self.assertEqual(tracked.read_bytes(), tracked_before + b"tracked but unstaged\n")
            status = subprocess.run(
                ["git", "-C", project, "status", "--short"],
                text=True, capture_output=True, check=True,
            ).stdout.splitlines()
            self.assertIn(" M README.md", status)
            self.assertIn("A  staged", status)
            self.assertIn("?? untracked", status)
            creator_config_after = json.loads((creator / "config.json").read_text())
            expected_seed_connection = f"{operator_nid}@127.0.0.1:{receiver_port}"
            self.assertEqual(
                creator_config_after["node"]["connect"],
                creator_config_before["node"]["connect"] + [expected_seed_connection],
            )
            before_without_connect = dict(creator_config_before)
            after_without_connect = dict(creator_config_after)
            before_node = dict(before_without_connect.pop("node"))
            after_node = dict(after_without_connect.pop("node"))
            before_node.pop("connect")
            after_node.pop("connect")
            self.assertEqual(after_without_connect, before_without_connect)
            self.assertEqual(after_node, before_node)
            creator_profile_after = self._fingerprint(creator)
            self.assertEqual(set(creator_profile_after), set(creator_profile_before))
            self.assertNotEqual(
                creator_profile_after["config.json"], creator_profile_before["config.json"],
            )
            self.assertEqual(
                {path: digest for path, digest in creator_profile_after.items() if path.startswith("keys/")},
                creator_key_before,
            )
            self.assertEqual(self._actions()[:4], ["get", "accept", "resume", "get"])
            with sqlite3.connect(operator / "weforge" / "seed-operations.sqlite3") as database:
                self.assertEqual(database.execute("select count(*) from operations where rid = ?", (target["rid"],)).fetchone()[0], 1)
            self._stop_service(service, self.root / "seed-remote-normal.log")

    def test_hostile_and_locked_signer_outcomes_never_mark_ready(self):
        operator, locked_creator = self.home, self.root / "protected"
        self._create_identity(locked_creator, "protected", "weforge-test-pass")
        key = locked_creator / "keys" / "radicle"
        key_before = hashlib.sha256(key.read_bytes()).hexdigest()
        ca, certificate, tls_key = self._tls_material()
        operator_nid = self._rad(operator, "self", "--did").stdout.strip().removeprefix("did:key:")
        admission = self.root / "empty-admission.json"
        admission.write_text(json.dumps({"version": 1, "repositories": {}}))
        # A protected profile cannot start a node or sign unattended.  The
        # first built-CLI process must refuse without changing key bytes.
        config = self._seed_config(ca, operator_nid, 8776)
        locked, locked_value = self._cli(self.root, locked_creator, config, "new", "locked", "--public", "--no-install", "--no-startup", "--json", "--timeout", "1s")
        self.assertNotEqual(locked.returncode, 0, (locked.stdout, locked.stderr))
        self.assertIn(locked_value["error"]["code"], {"credential_required", "unlock_required"})
        self.assertEqual(hashlib.sha256(key.read_bytes()).hexdigest(), key_before)
        # The inherited helper invokes pinned `rad auth --stdin` into a
        # disposable ssh-agent; its direct native request proves the protected
        # signing route without modifying the key file.
        agent = self._start_agent_for(locked_creator, "weforge-test-pass")
        self.assertEqual(hashlib.sha256(key.read_bytes()).hexdigest(), key_before)

        # Exercise the built public CLI itself through the unlocked disposable
        # agent.  The direct native helper above only proves that the agent was
        # populated; this proves the creator signer is usable at the product
        # boundary and that unlocking never rewrites the protected key.
        with self._node(operator) as receiver_port, self._node_using_agent(locked_creator, agent):
            agent_config = self._seed_config(ca, operator_nid, receiver_port)
            initial, initial_value, _agent_elapsed = self._timed_cli(
                self.root, locked_creator, agent_config, "new", "other-project", "--public",
                "--no-install", "--external-node", "--json", "--timeout", "1s", agent=agent,
            )
            self._assert_not_ready(initial, initial_value)
            agent_project = self.root / "other-project"
            agent_path, agent_state = self._journal(locked_creator, agent_project)
            agent_target = agent_state["public_seed"]["target"]
            self._write_admission(admission, agent_target["rid"], agent_target["creator_nid"], agent_target["creator_nid"])
            service, _ = self._start_service(operator, certificate, tls_key, admission)
            completed, completed_value = self._cli(
                agent_project, locked_creator, agent_config, "init", "--json", "--timeout", "20s",
                timeout=CLI_SUBPROCESS_GUARD + 25, agent=agent,
            )
            self.assertEqual(completed.returncode, 0, (completed.stdout, completed.stderr))
            self.assertEqual(completed_value["status"], "ready")
            self.assertEqual(completed_value["visibility"], "public")
            self.assertEqual(json.loads(agent_path.read_text())["public_seed"]["receipt"]["rid"], agent_target["rid"])
            self.assertEqual(hashlib.sha256(key.read_bytes()).hexdigest(), key_before)
            self._stop_service(service, self.root / "seed-remote-normal.log")

        creator = self.root / "hostile-creator"
        self._create_identity(creator, "hostile")
        with self._node(operator) as receiver_port, self._node(creator):
            config = self._seed_config(ca, operator_nid, receiver_port)
            initial, initial_value = self._cli(self.root, creator, config, "new", "my-project", "--public", "--no-install", "--external-node", "--json", "--timeout", "1s")
            self._assert_not_ready(initial, initial_value)
            project = self.root / "my-project"
            _, state = self._journal(creator, project)
            target = state["public_seed"]["target"]
            # Empty admission is an authenticated hostile refusal, then a
            # malformed TLS response is separately rejected. Neither is ready.
            service, _ = self._start_service(operator, certificate, tls_key, admission)
            refused, refused_value = self._cli(project, creator, config, "init", "--json", "--timeout", "1s")
            self._assert_not_ready(refused, refused_value)
            self.assertEqual(refused_value["error"]["code"], "tool_failed")
            self.assertIsNone(self._journal(creator, project)[1]["public_seed"]["receipt"])
            self._stop_service(service, self.root / "seed-remote-normal.log")
            self._write_admission(admission, target["rid"], target["creator_nid"], target["creator_nid"])
            untrusted_ca, untrusted_certificate, untrusted_tls_key = self._tls_material("untrusted")
            self.assertNotEqual(ca.read_bytes(), untrusted_ca.read_bytes())
            service, _ = self._start_service(operator, untrusted_certificate, untrusted_tls_key, admission)
            untrusted, untrusted_value = self._cli(project, creator, config, "init", "--json", "--timeout", "1s")
            self._assert_not_ready(untrusted, untrusted_value)
            self.assertEqual(untrusted_value["error"]["code"], "tool_verification_failed")
            self.assertIsNone(self._journal(creator, project)[1]["public_seed"]["receipt"])
            self._stop_service(service, self.root / "seed-remote-normal.log")
            service, _ = self._start_service(operator, certificate, tls_key, admission, fault="malformed")
            malformed, malformed_value = self._cli(project, creator, config, "init", "--json", "--timeout", "1s")
            self._assert_not_ready(malformed, malformed_value)
            self.assertEqual(malformed_value["error"]["code"], "tool_verification_failed")
            self.assertIsNone(self._journal(creator, project)[1]["public_seed"]["receipt"])
            self._stop_service(service, self.root / "seed-remote-malformed.log")


def load_tests(loader, _standard, _pattern):
    """Do not inherit seed-tools' own suite when this file is selected."""
    names = [
        "test_creation_timeout_then_real_service_receipt_preserves_unrelated_state",
        "test_dropped_accept_resumes_through_new_and_completed_rerun_preserves_work",
        "test_dropped_first_receipt_resumes_through_init_after_descendant_and_dirty_work",
        "test_hostile_and_locked_signer_outcomes_never_mark_ready",
    ]
    return unittest.TestSuite(PublicNativeTests(name) for name in names)


if __name__ == "__main__":
    unittest.main(verbosity=2)
