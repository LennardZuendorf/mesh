"""Headless end-to-end checks. Run with explicit mesh and meshed-daemon binaries."""

import argparse
import contextlib
import json
import os
import plistlib
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import socket
import subprocess
import tempfile
import termios
import time
import uuid
from types import SimpleNamespace


# One install approval can fingerprint both debug binaries several times
# before printing the next prompt. Bound each step, including JSON previews.
INSTALL_STEP_SECONDS = 90


def until(predicate, seconds=10):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(0.05)
    raise AssertionError(f"timeout waiting for {predicate}")


def record(line):
    item = json.loads(line)
    assert item["schema"] == "meshed.cli.v1"
    assert (item["data"] is None) == (item["kind"] == "error")
    assert (item["error"] is None) == (item["kind"] != "error")
    return item


class Fixture:
    def __init__(self, path, cli, daemon):
        self.cli = cli
        self.root = path
        self.runtime = path / "runtime"
        self.state = path / "state"
        self.logs = path / "logs"
        self.registry = path / "registry.json"
        self.config = path / "v1.json"
        self.work = path / "work"
        self.daemon = [daemon, "--runtime", self.runtime, "--registry", self.registry]
        for directory in [self.runtime, self.state, self.logs, self.work, path / "home"]:
            directory.mkdir(mode=0o700)
        # Pass no inherited Git routing variables or user configuration to any child.
        self.options = dict(cwd=path, env={
            "HOME": str(path / "home"), "TMPDIR": str(path), "PATH": "/usr/bin:/bin",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_ALLOW_PROTOCOL": "file", "GIT_TERMINAL_PROMPT": "0",
            "TOKIO_WORKER_THREADS": "2",
        })
        self.registry.write_text('{"version":2,"revision":1,"repositories":{}}')
        self.registry.chmod(0o600)
        self.run(*self.daemon, "--init")

    def run(self, *args, exit_code=0):
        installer = args[:2] in ((self.cli, "install"), (self.cli, "service"))
        result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=INSTALL_STEP_SECONDS if installer else 45, **self.options)
        assert result.returncode == exit_code, (args, result.returncode,
                                                 result.stdout, result.stderr)
        return result.stdout

    def query(self, *args, kind="status", exit_code=0):
        line = self.run(self.cli, *args, "--runtime", self.runtime, "--json",
                        exit_code=exit_code)
        assert line.count(b"\n") == 1 and line.endswith(b"\n"), line
        item = record(line)
        assert item["kind"] == kind, item
        return item["error"] if kind == "error" else item["data"]

    @contextlib.contextmanager
    def serve(self, mode, interval=86400):
        flags = {
            "observer": [],
            "admin": ["--admin-state", self.state],
            "writer": ["--writer-state", self.state, "--writer-logs", self.logs,
                       "--interval-seconds", str(interval)],
        }
        process = subprocess.Popen(self.daemon + flags[mode], stdin=subprocess.DEVNULL,
                                   start_new_session=True, **self.options)
        try:
            until(lambda: process.poll() is not None or (self.runtime / "daemon.sock").is_socket())
            assert process.poll() is None, "daemon exited during startup"
            yield process
        finally:
            process.terminate()
            try:
                assert process.wait(timeout=15) == 0
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(timeout=5)
                raise

    def git(self, directory, *args):
        return self.run("/usr/bin/git", "-C", directory, *args).strip()

    def repositories(self):
        self.git(self.work, "init", "-b", "main")
        self.git(self.work, "config", "user.name", "Fixture")
        self.git(self.work, "config", "user.email", "fixture@example.test")
        self.git(self.work, "config", "commit.gpgsign", "false")
        (self.work / "tracked").write_text("initial\n")
        self.git(self.work, "add", "tracked")
        self.git(self.work, "commit", "-m", "initial")
        self.remotes = {name: self.root / (name + ".git") for name in ("origin", "mirror")}
        for name, path in self.remotes.items():
            self.git(self.root, "init", "--bare", "-b", "main", path)
            self.git(self.work, "remote", "add", name, path)
            self.git(self.work, "push", name, "main")
        self.config.write_text(json.dumps({
            "version": 1, "commandTimeoutSeconds": 45,
            "repos": [{"id": "notes", "path": str(self.work), "branch": "main",
                       "commitMessage": "chore: sync notes",
                       "remotes": [{"name": n, "url": str(p)} for n, p in self.remotes.items()]}]
        }))

    def refs(self):
        return [self.git(repo, "show-ref") for repo in [self.work, *self.remotes.values()]]

    def registry_data(self):
        return json.loads(self.registry.read_bytes())

    def receipt(self, key):
        store = json.loads((self.runtime / "operations.json").read_bytes())
        matches = [r["operation"] for r in store["records"] if r["key"] == key]
        assert len(matches) <= 1
        return matches[0] if matches else None


# Only this isolated test peer can use the ownership-gated v1 mutations.
def send(sock, frame):
    payload = json.dumps(frame).encode()
    sock.sendall(len(payload).to_bytes(4, "big") + payload)


def receive(sock):
    def exact(size):
        data = bytearray()
        while len(data) < size:
            part = sock.recv(size - len(data))
            assert part, "early EOF"
            data.extend(part)
        return data

    size = int.from_bytes(exact(4), "big")
    assert 0 < size <= 2 * 1024 * 1024
    return json.loads(exact(size))


def native(f, command, key=None, *, lose_reply=False, error=None):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(30)
        sock.connect(str(f.runtime / "daemon.sock"))
        send(sock, {"authenticate": {"version": 1, "credential": list(
            (f.runtime / "admin.credential").read_bytes())}})
        assert receive(sock)["authenticated"]["client_id"] == f"native-admin:{os.geteuid()}"
        if "subscribe" in command:
            send(sock, command)
            return receive(sock)
        request_id = uuid.uuid4().hex
        send(sock, {"request": {"version": 1, "request_id": request_id, "command": command,
                                "idempotency_key": key}})
        if lose_reply:
            return
        response = receive(sock)["response"]
        assert response["request_id"] == request_id and response["version"] == 1
        result = response["result"]
        if error:
            assert result == {"Err": error}, result
            return
        return result["Ok"]


def mutate(f, action, key, *, state="succeeded", **fields):
    op = native(f, {action: fields}, key)["operation"]
    assert op["state"] == state, op
    return op


def guided_installation(f):
    home = f.root / "home"
    folder = f.root / "trial"
    folder.mkdir()
    (folder / "test.txt").write_bytes(b"first copy\n")
    # Force retained history to span multiple 100-entry detail pages.
    for index in range(101):
        (folder / f"retained-{index:03d}").write_bytes(b"history")
    for remote in ["primary.git", "copy.git"]:
        f.git(f.root, "init", "--bare", "-b", "main", remote)
        (f.root / remote).chmod(0o700)
    master, slave = pty.openpty()
    transcript = bytearray()

    def finish(process, start):
        # The wizard can spend ten seconds draining its daemon before it
        # fingerprints both binaries again. Keep reading the PTY throughout.
        deadline = time.monotonic() + INSTALL_STEP_SECONDS
        while process.poll() is None:
            if time.monotonic() >= deadline:
                raise AssertionError(("installer did not exit", transcript[start:][-2048:]))
            if select.select([master], [], [], 0.1)[0]:
                transcript.extend(os.read(master, 8192))
        while select.select([master], [], [], 0)[0]:
            transcript.extend(os.read(master, 8192))
        return process.returncode

    try:
        with subprocess.Popen([f.cli, "install"], stdin=slave, stdout=slave,
                              stderr=slave, start_new_session=True, **f.options) as child:
            def reply(prompt, answer, before_answer=None):
                start = len(transcript)
                deadline = time.monotonic() + INSTALL_STEP_SECONDS
                while prompt not in transcript[start:]:
                    if time.monotonic() >= deadline or child.poll() is not None:
                        raise AssertionError(("waiting for installer prompt", prompt,
                                              child.returncode, transcript[-2048:]))
                    if select.select([master], [], [], 0.1)[0]:
                        transcript.extend(os.read(master, 8192))
                if before_answer is not None:
                    before_answer()
                os.write(master, answer + b"\n")
            try:
                reply(b"Initialize private storage?", b"y")
                reply(b"Start this local session", b"y")
                reply(b"Choose [", b"local")
                reply(b"Local profile name?", b"disk")
                reply(b"Apply this exact preview", b"y")
                reply(b"Choose [", b"folder")
                reply(b"Absolute folder path?", bytes(folder))
                reply(b"Primary (", b"disk=" + bytes(f.root / "primary.git"))
                reply(b"Additional copy", b"disk=" + bytes(f.root / "copy.git"))
                reply(b"Additional copy", b"")
                reply(b"Exclude relative", b"")
                # This first enrollment can also have paginated incoming details.
                reply(b"Reviewed repository readers", b"y")
                reply(b"Apply this exact preview", b"y")
                reply(b"Choose [", b"status")
                reply(b"Choose [", b"done")
                reply(b"Approve this foreground writer", b"y")
                until(lambda: all((f.root / repo / "refs/heads/main").exists()
                                  for repo in ["primary.git", "copy.git"]), seconds=40)
                for repo in ["primary.git", "copy.git"]:
                    assert f.git(f.root / repo, "show", "main:test.txt") == b"first copy"
                tip = f.git(f.root / "primary.git", "rev-parse", "main")
                assert f.git(f.root / "copy.git", "rev-parse", "main") == tip
                registry = json.loads((home / ".local/share/mesh/registry.json").read_bytes())
                source, = registry["sources"]
                output = f.root / "trial-restore"
                reply(b"Check each copy", b"restore")
                for attempt in range(2):
                    reply(b"Source ID for the restore trial?", source.encode())
                    reply(b"Full version to restore?", tip)
                    reply(b"New output directory", bytes(output))
                    reply(b"Restore this version", b"y")
                    if attempt == 0:
                        until(lambda: (output / "test.txt").is_file())
                        # Wait for the next prompt before moving the successful extraction.
                        reply(b"Check each copy", b"restore")
                        output.rename(f.root / "first-restored")
                    else:
                        reply(b"Check each copy", b"stop")
                for restored in [output, f.root / "first-restored"]:
                    assert (restored / "test.txt").read_bytes() == (folder / "test.txt").read_bytes()
                if os.uname().sysname == "Darwin":
                    reply(b"optional mesh launcher", b"n")
                reply(b"agent skill installation", b"n")
                if os.uname().sysname == "Darwin":
                    reply(b"optional login startup", b"n")
                assert finish(child, 0) == 0, transcript
            finally:
                if child.poll() is None:
                    child.terminate()
        registry_path = home / ".local/share/mesh/registry.json"
        saved = registry_path.read_bytes()
        installed = record(f.run(f.cli, "install", "--preview", "--json"))["data"]
        assert installed["inventory"]["configured"]["active"]

        def check_finished(process, start, *, exit_code=0, forbidden=()):
            exit_status = finish(process, start)
            output = transcript[start:]
            assert exit_status == exit_code, output
            for prompt in (*forbidden, b"optional mesh launcher", b"agent skill installation",
                           b"optional login startup"):
                assert prompt not in output, output
            assert registry_path.read_bytes() == saved
            assert not (home / ".local/share/mesh/runtime/daemon.sock").exists()
            return output

        def check_paused(process, start, forbidden=()):
            refused = check_finished(process, start, forbidden=forbidden)
            assert b"Installation paused" in refused and b"again to resume" in refused

        start = len(transcript)
        with subprocess.Popen([f.cli, "install"], stdin=slave, stdout=slave,
                              stderr=slave, start_new_session=True, **f.options) as child:
            try:
                reply(b"Start this local session", b"n")
                check_paused(child, start, (b"Approve this foreground writer",))
            finally:
                if child.poll() is None:
                    child.terminate()
        with subprocess.Popen([f.cli, "install"], stdin=slave, stdout=slave,
                              stderr=slave, start_new_session=True, **f.options) as child:
            try:
                reply(b"Start this local session", b"y")
                for more in [b"n", b"y"]:
                    reply(b"Choose [", b"local")
                    reply(b"Local profile name?", b"disk")
                    start = len(transcript)
                    reply(b"Read the next page?", more)
                    assert b"retained-000" in transcript[start:]
                    if more == b"y":
                        reply(b"Allow the new destination", b"n")
                        assert b"retained-100" in transcript[start:]
                reply(b"Choose [", b"done")
                start = len(transcript)
                reply(b"Approve this foreground writer", b"n")
                check_paused(child, start)
            finally:
                if child.poll() is None:
                    child.terminate()
        journal = registry_path.with_name("managed-handoff.json")
        invalid_journal = b'{"pending":null,"prior":'

        def invalidate_journal():
            journal.write_bytes(invalid_journal)
            journal.chmod(0o600)

        def invalidate_after_rescan():
            # The first prompt can precede the startup scan. Wait for the
            # fresh edit on both copies before testing journal reinspection.
            def delivered():
                refs = [(f.root / repo / "refs/heads/main").read_bytes().strip()
                        for repo in ("primary.git", "copy.git")]
                return refs[0] == refs[1] and refs[0] != tip

            until(delivered, seconds=60)
            invalidate_journal()

        for foreground in (False, True):
            start = len(transcript)
            with subprocess.Popen([f.cli, "install"], stdin=slave, stdout=slave,
                                  stderr=slave, start_new_session=True, **f.options) as child:
                try:
                    reply(b"Start this local session", b"y")
                    if foreground:
                        (folder / "test.txt").write_bytes(b"second copy\n")
                        reply(b"Choose [", b"done")
                        reply(b"Approve this foreground writer", b"y")
                        reply(b"Check each copy", b"stop", invalidate_after_rescan)
                    else:
                        reply(b"Choose [", b"done", invalidate_journal)
                    forbidden = () if foreground else (b"Approve this foreground writer",)
                    output = check_finished(child, start, exit_code=6, forbidden=forbidden)
                    assert b"cannot verify the managed handoff journal" in output, output
                    assert journal.read_bytes() == invalid_journal
                finally:
                    if child.poll() is None:
                        child.terminate()
            journal.unlink()
    finally:
        os.close(master)
        os.close(slave)
    assert not (home / ".local/share/mesh/runtime/daemon.sock").exists()
    assert not (home / "Library/LaunchAgents").exists()
    assert record(f.run(f.cli, "install", "--json"))["data"]["stage"] == "setup"


def installation(f):
    def run(*args):
        return record(f.run(f.cli, *args, "--json"))["data"]

    home = f.root / "home"
    runtime = home / ".local/share/mesh/runtime"
    review = run("install", "--preview")
    assert review["stage"] == "initialize" and not runtime.exists()
    assert review["revision"] == review["resume"]["revision"] == "0"
    init = ("install", "--approve", "--preview", review["preview_id"],
            "--revision", str(review["revision"]), "--key", "first-run")
    assert run(*init)["runtime"] == str(runtime)
    assert run(*init)["replayed"]
    assert run("install", "--preview")["stage"] == "setup"
    for name in ("admin.credential", "observer.credential"):
        assert (runtime / name).stat().st_mode & 0o777 == 0o600
    plan = run("service", "preview")
    assert plan["action"] == "install" and plan["argv"][0] == str(f.daemon[0])
    def pending_inspection(pid, reason=None):
        # The old process can still own the socket after the installer has
        # journaled the reviewed stop and before launchd drains the writer.
        journal = runtime.parent / "managed-handoff.json"
        package = dict(daemon=plan["argv"][0], version="0.3.2", team="A1B2C3D4E5",
                       code_hash="a" * 40, daemon_sha256="b" * 64)
        candidate = dict(package, version="0.3.3", daemon=str(f.root / "candidate"))
        change = dict(old=package, new=candidate, rollback=False, base=[], runtime=[],
                      state=[], agents=[], registry="c" * 64)
        contents = json.dumps(dict(pending=change, prior=None)).encode()
        with journal.open("xb") as file:
            os.fchmod(file.fileno(), 0o600)
            file.write(contents)
        try:
            view = run("install", "--preview")
            assert view["blocking_code"] == "handoff_pending", view
            assert view["inventory"]["handoff_pending"]
            assert not any(view["capabilities"][key] for key in
                           ("attach", "temporary_session", "login_startup", "local_trial", "replace_writer"))
            inventory = view["inventory"]
            assert inventory.get("owner_pid") == pid
            assert inventory.get("owner_blocking_code") == reason
            if reason is None:
                assert inventory["delivery"]["connected"] and not inventory["delivery"]["stale"]
            else:
                assert inventory["delivery"]["unavailable"]
            assert journal.read_bytes() == contents
        finally:
            journal.unlink()

    with socket.socket(socket.AF_UNIX) as unavailable:
        unavailable.bind(str(runtime / "daemon.sock"))
        try:
            unverified = run("install", "--preview")
            assert unverified["blocking_code"] == "owner_unverified"
            assert unverified["inventory"]["owner_blocking_code"] == "owner_unverified"
            assert not unverified["capabilities"]["attach"]
            pending_inspection(None, "owner_unverified")
        finally:
            (runtime / "daemon.sock").unlink()

    # Closing the parent's private pipe must drain and release ownership,
    # including when the wizard disappears before the user finishes setup.
    for _ in range(2):
        child = subprocess.Popen([*plan["argv"], "--setup-session"],
                                 stdin=subprocess.PIPE, stderr=subprocess.PIPE, **f.options)
        try:
            until(lambda: child.poll() is not None or (runtime / "daemon.sock").exists())
            assert child.poll() is None, child.stderr.read()
            attached = run("install", "--preview")
            assert attached["stage"] == "attach" and attached["capabilities"]["attach"]
            assert attached["inventory"]["owner_pid"] == child.pid
            pending_inspection(child.pid)
            assert run("doctor")["mode"] == "daemon"
            # Even an authenticated admin (here the parent of the daemon)
            # may not submit normal writer mutations to the setup transport.
            native(SimpleNamespace(runtime=runtime), {"sync_now": {"repo_id": "unrelated"}},
                   "blocked-test", error="unauthorized")
            other = subprocess.run([*plan["argv"], "--setup-session"], input=b"",
                                   capture_output=True, timeout=5, **f.options)
            assert other.returncode != 0 and child.poll() is None
        finally:
            child.stdin.close()
            assert child.wait(timeout=10) == 0, child.stderr.read()
        assert not (runtime / "daemon.sock").exists()
        assert run("service", "preview")["action"] == "install"
    # A daemon at another path can authenticate using the same runtime but
    # cannot authorize setup with this installation's helpers or grants.
    foreign_daemon = f.root / "foreign-daemon"
    shutil.copy2(plan["argv"][0], foreign_daemon)
    child = subprocess.Popen([foreign_daemon, *plan["argv"][1:], "--setup-session"],
                             stdin=subprocess.PIPE, stderr=subprocess.PIPE, **f.options)
    try:
        until(lambda: child.poll() is not None or (runtime / "daemon.sock").is_socket())
        assert child.poll() is None, "foreign daemon exited during startup"
        review = run("install", "--preview")
        assert review["stage"] == "attach" and not review["capabilities"]["attach"]
        assert review["inventory"]["owner_pid"] == child.pid
        assert review["blocking_code"] == "owner_incompatible"
        assert review["inventory"]["owner_blocking_code"] == "owner_incompatible"
        pending_inspection(child.pid, "owner_incompatible")
        assert child.poll() is None
    finally:
        child.stdin.close()
        assert child.wait(timeout=10) == 0, child.stderr.read()
    assert not (runtime / "daemon.sock").exists()
    # Old foreground approvals cannot start a writer against a new registry.
    denied = subprocess.run([*plan["argv"], "--foreground-revision", "0"],
                            input=b"", capture_output=True, timeout=10, **f.options)
    assert denied.returncode != 0 and not (runtime / "daemon.sock").exists()
    revision = run("install", "--preview")["revision"]
    session = subprocess.Popen([*plan["argv"], "--foreground-revision", str(revision)],
                               stdin=subprocess.PIPE, stderr=subprocess.PIPE, **f.options)
    try:
        until(lambda: session.poll() is not None or (runtime / "daemon.sock").is_socket())
        assert session.poll() is None, session.stderr.read()
        native(SimpleNamespace(runtime=runtime), {"sync_now": {"repo_id": "unrelated"}},
               "blocked-foreground", error="unauthorized")
        assert run("doctor")["mode"] == "daemon"
    finally:
        session.stdin.close()
        assert session.wait(timeout=15) == 0, session.stderr.read()
    assert not (runtime / "daemon.sock").exists()
    if os.uname().sysname == "Darwin":
        job = home / "Library/LaunchAgents/mesh.backup.local.plist"
        assert not job.exists()
        runner = runtime.parent / "state/runner.lock"
        with runner.open("xb") as lock:
            lock.write(b"retained")
        try:
            f.run(f.cli, "service", "install", "--preview", run("service", "preview")["preview_id"],
                  "--approve", "--json", exit_code=3)
            assert not job.exists() and runner.read_bytes() == b"retained"
        finally:
            runner.unlink()
        for action in ("install", "uninstall", "rollback"):
            current = run("service", "preview")
            assert current["action"] == action
            result = run("service", action, "--preview", current["preview_id"], "--approve")
            assert not result["started"] and result["job"] == str(job)
            if action == "uninstall":
                assert not job.exists()
            else:
                assert plistlib.loads(job.read_bytes())["ProgramArguments"] == plan["argv"]
    assert not (runtime / "daemon.sock").exists()
    # Recreate an older owner between approval and the actual login launch.
    for rel in (".config/repo-sync/repos.json",
                "Library/LaunchAgents/com.lennarddib.repo-sync.plist",
                ".local/state/meshed/daemon.sock", ".local/state/meshed/admin.credential"):
        marker = home / rel
        marker.parent.mkdir(parents=True, exist_ok=True)
        marker.write_bytes(b"other owner")
        denied = subprocess.run(plan["argv"], input=b"", capture_output=True,
                                timeout=4, **f.options)
        assert denied.returncode == 1 and b"owner" in denied.stderr, denied
        assert not (runtime / "daemon.sock").exists()
        assert marker.read_bytes() == b"other owner"
        marker.unlink()


def legacy(f):
    f.repositories()
    before = f.refs()
    (f.work / "tracked").write_text("pending\n")
    flags = [f.cli, "--config", f.config, "--state-dir", f.state, "--log-dir", f.logs]
    assert f.run(*flags, "--repo", "notes", "--check") == b"Configuration OK: notes\n"
    f.run(*flags, "--repo", "absent", "--dry-run", exit_code=1)
    f.run(*flags, "--repo", "notes", "--dry-run")
    assert f.refs() == before and f.git(f.work, "diff", "--name-only") == b"tracked"
    plist = plistlib.loads(f.run(*flags, "--render-launch-agent"))
    assert plist["ProgramArguments"] == list(map(str, flags))
    assert plist["StartInterval"] == 900


def enroll(f, lose_reply=False):
    before = f.refs(), f.registry.read_bytes(), f.config.read_bytes()
    preview = f.query("repo", "enroll", "preview", "notes", "--config", f.config, kind="preview")
    assert preview["paused"] and not preview["write_capability_verified"]
    assert preview["revision"] == "1" and preview["repository_id"] == "notes"
    assert [row["sha"] for row in preview["advertised"]] == [
        f.git(r, "rev-parse", "main").decode() for r in f.remotes.values()]
    assert before == (f.refs(), f.registry.read_bytes(), f.config.read_bytes())
    scope = {"preview_id": preview["preview_id"], "expected_revision": 1}
    native(f, {"apply_enrollment": scope}, "import", lose_reply=lose_reply)
    until(lambda: f.registry_data()["revision"] == 2, seconds=30)
    assert f.registry_data()["repositories"]["notes"]["paused"]
    return scope


def admin(f):
    f.repositories()
    with f.serve("admin"):
        native(f, {"sync_now": {"repo_id": "notes"}}, "denied", error="unauthorized")
        scope = enroll(f, lose_reply=True)
    with f.serve("admin"):
        imported = mutate(f, "apply_enrollment", "import", **scope)
        assert f.receipt("import") == imported
        mutate(f, "apply_enrollment", "expired", state="blocked", **scope)
        assert f.registry_data()["revision"] == 2
        targets = f.root / "targets.json"
        proposed = f.registry_data()["repositories"]["notes"]["targets"][::-1]
        targets.write_text(json.dumps(proposed))
        before = f.refs(), f.registry.read_bytes(), f.config.read_bytes()
        args = ["repo", "destination", "preview", "notes", "--revision", "2", "--file", targets]
        preview = f.query(*args, kind="preview")
        assert not preview["write_capability_verified"] and preview["effects"] == ["replace_targets"]
        assert [row["id"] for row in preview["targets"]] == ["mirror", "origin"]
        assert before == (f.refs(), f.registry.read_bytes(), f.config.read_bytes())
    with f.serve("admin"):
        expired = mutate(f, "apply_targets", "restart", repo_id="notes", state="blocked",
                         preview_id=preview["preview_id"], expected_revision=2)
        assert expired["result"]["reason"] == "preview unavailable"
        preview = f.query(*args, kind="preview")
        apply = dict(preview_id=preview["preview_id"], expected_revision=2)
        mutate(f, "apply_enrollment", "wrong-kind", state="blocked", **apply)
        mutate(f, "apply_targets", "wrong-repo", repo_id="other", state="blocked", **apply)
        apply["repo_id"] = "notes"
        mutate(f, "apply_targets", "stale", state="blocked", **dict(apply, expected_revision=1))
        assert f.registry_data()["revision"] == 2
        # A new canonical path invalidates the reviewed repository identity.
        moved = f.work.rename(f.root / "moved")
        f.work.symlink_to(moved, target_is_directory=True)
        mutate(f, "apply_targets", "changed-identity", state="blocked", **apply)
        f.work.unlink()
        moved.rename(f.work)
        assert f.registry_data()["revision"] == 2

        # Filling the 64-slot cache must invalidate the previous preview.
        for _ in range(64):
            native(f, {"preview_targets": {"repo_id": "notes", "expected_revision": 2,
                                            "targets": proposed[:1]}})
        evicted = mutate(f, "apply_targets", "evicted", state="blocked", **apply)
        assert evicted["result"]["reason"] == "preview unavailable"
        apply["preview_id"] = f.query(*args, kind="preview")["preview_id"]
        mutate(f, "apply_targets", "reverse", **apply)
        assert f.registry_data()["repositories"]["notes"]["targets"] == proposed
        # No production command can activate the old daemon through v1.
        old = (f.runtime / "operations.json").read_bytes()
        common = ["--preview", apply["preview_id"], "--revision", "3"]
        for denied in [["resume", "notes"], ["sync", "notes"], ["enroll", "apply", *common],
                       ["destination", "apply", "notes", *common]]:
            f.query("repo", *denied, "--key", "forbidden", kind="error", exit_code=2)
        assert old == (f.runtime / "operations.json").read_bytes()
        mutate(f, "resume", "resume", repo_id="notes")
        native(f, {"pause": {"repo_id": "notes"}}, "lost", lose_reply=True)
        until(lambda: f.registry_data()["revision"] == 5)
    with f.serve("admin"):
        receipt = f.query("repo", "pause", "notes", "--key", "lost", "--wait", kind="operation")
        assert receipt["operation_id"] == f.receipt("lost")["operation_id"]
        assert receipt["state"] == "succeeded" and receipt["revision"] == "5"
        error = f.query("repo", "pause", "other", "--key", "lost", kind="error", exit_code=5)
        assert error["code"] == "key_conflict"
        assert f.registry_data()["revision"] == 5
        assert f.query("repo", "show", "notes")["any_paused"]


def container_login(f):
    """The login helper's reply stays private even if verification fails."""
    cli = f.root / "mesh"
    shutil.copy(f.cli, cli)
    helper = f.root / "mesh-identity"
    session = "ab" * 32
    account = 123456789
    reply = json.dumps({"container": {"session_id": session, "account_id": account}})
    helper.write_text(f"#!/bin/sh\nprintf '%s\\n' '{reply}'\n")
    helper.chmod(0o700)
    master, slave = pty.openpty()
    try:
        # An observer cannot authorize setup. No real container or account is used.
        with f.serve("observer"):
            result = subprocess.run(
                [cli, "destination", "setup", "archive", "--owner", "example",
                 "--method", "container", "--image", "fixture@sha256:" + "f" * 64,
                 "--runtime", f.runtime, "--json"],
                stdin=slave, stderr=slave, stdout=subprocess.PIPE, timeout=15, **f.options)
        diagnostics = os.read(master, 8192) if select.select([master], [], [], 0)[0] else b""
        for value in (session, str(account)):
            assert value.encode() not in diagnostics + result.stdout, "login identifier disclosed"
        assert result.returncode == 5
        assert record(result.stdout)["error"]["code"] == "unsupported"
    finally:
        os.close(slave)
        os.close(master)


def observer(f):
    with f.serve("observer"):
        status = f.query("status", "show")
        assert status["connected"] and not status["stale"]
        assert status["repositories"] == []
        assert f.query("repo", "list", kind="repositories")["repositories"] == []
        f.query("repo", "pause", "notes", "--key", "denied", kind="error", exit_code=4)


@contextlib.contextmanager
def terminal(f, *args):
    """Run a CLI in a private PTY. Bound both line reads and teardown."""
    master, slave = pty.openpty()
    data = bytearray()

    def read():
        deadline = time.monotonic() + 10
        while b"\n" not in data:
            remaining = deadline - time.monotonic()
            assert remaining > 0 and select.select([master], [], [], remaining)[0], args
            chunk = os.read(master, 8192)
            assert chunk and len(data) < 1024 * 1024
            data.extend(chunk)
        line, _, rest = data.partition(b"\n")
        data[:] = rest
        return record(line)

    try:
        proc = subprocess.Popen([f.cli, *args, "--runtime", f.runtime, "--json"],
                                stdin=slave, stdout=slave, stderr=slave,
                                start_new_session=True, **f.options)
        try:
            yield proc, read
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
    finally:
        os.close(slave)
        os.close(master)


@contextlib.contextmanager
def barrier(f):
    """The pre-commit hook blocks after a real sync starts, with its own deadline."""
    session = uuid.uuid4().hex
    entered = f.root / ("entered-" + session)
    release = f.root / ("release-" + session)
    hook = f.work / ".git/hooks/pre-commit"
    hook.write_text(f"""#!/bin/sh
touch '{entered}'
n=0
until test -f '{release}'; do
    n=$((n+1))
    test "$n" -lt 600 || exit 1
    sleep 0.05
done
""")
    hook.chmod(0o700)
    try:
        yield entered
    finally:
        release.touch()
        hook.unlink()


def sync(f, key):
    return native(f, {"sync_now": {"repo_id": "notes"}}, key)["operation"]["operation_id"]


def wait(f, op, exit_code=0):
    result = f.query("operation", "wait", op, "--timeout", "30",
                     kind="operation", exit_code=exit_code)
    assert result["operation_id"] == op
    return result


def terminal_text(stream):
    """Apply Ratatui's cursor moves and clears, including incremental redraws."""
    cells = {}
    row = col = 1
    for escape, args, op, char in re.findall(
            r"(\x1b\[([?;0-9]*)([a-zA-Z]))|([^\x1b])", stream.decode(errors="replace")):
        if not escape:
            cells[row, col] = char
            col += 1
        elif op == "H":
            row, col = map(int, args.split(";")) if args else (1, 1)
        elif (op == "J" and args == "2") or (args == "?1049" and op == "h"):
            cells.clear()
    rows = {}
    for (r, c), char in sorted(cells.items()):
        rows[r] = rows.get(r, "").ljust(c - 1) + char
    return "\n".join(rows.values()).encode()


@contextlib.contextmanager
def dashboard(f, *, color=False, term="xterm-256color"):
    """Drive the real client on a private terminal and check restoration on exit."""
    master, slave = pty.openpty()
    try:
        termios.tcsetwinsize(slave, (26, 100))
        original = termios.tcgetattr(slave)
        env = dict(f.options["env"], TERM=term, LANG="en_US.UTF-8")
        if not color:
            env["NO_COLOR"] = "1"
        with subprocess.Popen([f.cli, "tui", "--runtime", f.runtime],
                              cwd=f.root, env=env, start_new_session=True,
                              stdin=slave, stdout=slave, stderr=slave) as child:
            data = bytearray()

            cursor = 0

            def expect(needle, *, action=None):
                nonlocal cursor
                if isinstance(action, bytes):
                    os.write(master, action)
                elif action:
                    child.send_signal(action)
                deadline = time.monotonic() + 6
                while True:
                    if needle.startswith(b"\x1b"):
                        at = data.find(needle, cursor)
                        if at != -1:
                            cursor = at + len(needle)
                            return bytes(data[:cursor])
                    # Ratatui hides the cursor at the end of each differential frame.
                    # Always drain the entire frame on small PTY output buffers.
                    elif needle in terminal_text(data) and (
                            term == "dumb" or data.endswith(b"\x1b[?25l") or child.poll() is not None):
                        return bytes(data)
                    remaining = deadline - time.monotonic()
                    assert remaining > 0 and select.select([master], [], [], remaining)[0], (
                        needle, child.poll(), terminal_text(data)[-1500:])
                    data.extend(os.read(master, 8192))
                    assert len(data) < 1024 * 1024

            try:
                yield child, expect, slave
                status = child.wait(timeout=5)
                if term != "dumb":
                    expect(b"\x1b[?1049l")
                assert termios.tcgetattr(slave) == original, status
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait(timeout=5)
    finally:
        os.close(slave)
        os.close(master)


def tui(f):
    result = subprocess.run([f.cli, "tui", "--runtime", f.runtime], **f.options,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=5)
    assert result.returncode == 2 and not result.stdout
    assert b"terminal" in result.stderr and b"\x1b" not in result.stderr, result.stderr
    with dashboard(f, term="dumb") as (child, expect, _):
        assert b"\x1b" not in expect(b"terminal")
        assert child.wait(timeout=5) == 2
    for action, code in [(b"q", 0), (b"\x03", 130), (signal.SIGINT, 130),
                         (signal.SIGTERM, 143), (signal.SIGHUP, 129), (signal.SIGQUIT, 131)]:
        with dashboard(f) as (child, expect, _):
            first = expect(b"Disconnected")
            assert b"\x1b[?1049h" in first and b"38;2" not in first
            expect(b"\x1b[?25h", action=action)
            assert child.wait(timeout=5) == code
    f.repositories()
    with contextlib.ExitStack() as stack:
        with f.serve("admin"):
            enroll(f)
            child, expect, slave = stack.enter_context(dashboard(f, color=True))
            first = expect(b"Paused")
            assert b"38;2;154;154;162" in first, first
            expect(b"Keyboard", action=b"?")
            expect(b"Repositories", action=b"\x1b")
            expect(b"Esc Back", action=b"\r")
            expect(b"Repositories", action=b"\x1b")
            termios.tcsetwinsize(slave, (12, 42))
            expect(b"Changes unknown", action=signal.SIGWINCH)
            termios.tcsetwinsize(slave, (26, 100))
            expect(b"Local changes unknown", action=signal.SIGWINCH)
            expect(b"\x1b[?1049l", action=b"\x1a")
            until(lambda: os.waitpid(child.pid, os.WUNTRACED | os.WNOHANG)[0])
            assert termios.tcgetattr(slave)[3] & termios.ICANON
        # Now the daemon is down. Keep the selected repository across a failed reconnect.
        expect(b"\x1b[?1049h", action=signal.SIGCONT)
        expect(b"Stale")
        expect(b"Keyboard", action=b"?")
        expect(b"notes", action=b"\x1b")
        with f.serve("admin") as daemon:
            expect(b"Connected")
            expect(b"\x1b[?25h", action=b"q")
            assert child.wait(timeout=5) == 0 and daemon.poll() is None
            assert f.query("status", "show")["any_paused"]


def tui_terminal_edges(f):
    for partial in (True, False):
        master, slave = pty.openpty()
        try:
            termios.tcsetwinsize(slave, (26, 100) if partial else (120, 400))
            original = termios.tcgetattr(slave)
            env = dict(f.options["env"], TERM="xterm-256color")
            with subprocess.Popen([f.cli, "tui", "--runtime", f.runtime], cwd=f.root,
                                  env=env, start_new_session=True,
                                  stdin=slave, stdout=slave, stderr=slave) as child:
                try:
                    if partial:
                        until(lambda: select.select([master], [], [], 0)[0])
                        frame = bytearray()
                        deadline = time.monotonic() + 5
                        while b"\x1b[?25l" not in frame:
                            assert time.monotonic() < deadline and select.select([master], [], [], 2)[0]
                            frame.extend(os.read(master, 8192))
                        os.write(master, b"\x1b[")
                        time.sleep(.15)
                        child.send_signal(signal.SIGTERM)
                        assert child.wait(timeout=3) == 143
                    else:
                        # Stop draining the screen. A full tty must not prevent cleanup.
                        until(lambda: select.select([master], [], [], 0)[0])
                        os.write(master, b"?" * 256)
                        time.sleep(.4)
                        child.send_signal(signal.SIGTERM)
                        assert child.wait(timeout=4) in (1, 143)
                    assert termios.tcgetattr(slave) == original
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.wait(timeout=5)
        finally:
            os.close(slave)
            os.close(master)


def tui_replay(f):
    """A strict peer only allows authentication, status and confirmed subscriptions."""
    with socket.socket(socket.AF_UNIX) as server:
        server.settimeout(6)
        server.bind(str(f.runtime / "daemon.sock"))
        server.listen()

        def authenticate():
            sock, _ = server.accept()
            sock.settimeout(5)
            assert "authenticate" in receive(sock)
            send(sock, {"authenticated": {"client_id": "fixture"}})
            return sock

        def snapshot(state, seq=7):
            return {"sequence": seq, "registry_revision": 1, "aggregate": state,
                    "paused": False, "repositories": [
                        {"repository_id": "notes", "phase": "idle", "state": state,
                         "destinations": []}]}

        def connect():
            with authenticate() as probe:
                assert not probe.recv(1)
            sock = authenticate()
            request = receive(sock)["request"]
            assert request["command"] == "status"
            send(sock, {"response": {"request_id": request["request_id"], "version": 1,
                                    "result": {"Ok": {"status": snapshot("synchronized")}}}})
            assert receive(sock) == {"subscribe_confirmed": {"after_sequence": 7}}
            return sock

        with dashboard(f) as (child, expect, _):
            with connect() as sock:
                send(sock, {"error": "invalid_request"})
                assert child.wait(timeout=5) == 4
                expect(b"status show")

        with dashboard(f) as (child, expect, _):
            with connect() as sock:
                send(sock, {"subscribed": snapshot("pending")})
                initial = expect(b"Pending")
                assert b"Synchronized" not in initial
                send(sock, {"event": {"sequence": 9, "repository_id": "notes",
                                      "registry_revision": 1, "status": snapshot("running", 9)}})
                assert b"Running" not in expect(b"Stale")
                assert not sock.recv(1)
            with connect() as sock:
                send(sock, {"subscribed": snapshot("blocked")})
                expect(b"Blocked")
                child.send_signal(signal.SIGCONT)
                expect(b"Stale")
                assert not sock.recv(1)
            with connect() as sock:
                sock.sendall(b"\x00\x00")
                expect(b"\x1b[?25h", action=b"q")
                assert child.wait(timeout=5) == 0
                assert not sock.recv(1)


def writer(f):
    f.repositories()
    with f.serve("writer") as daemon:
        enroll(f)
        mutate(f, "resume", "resume", repo_id="notes")
        (f.work / "tracked").write_text("first update\n")
        with barrier(f) as entered:
            op = sync(f, "in-flight")
            until(entered.exists)
            active = f.query("operation", "show", op, kind="operation", exit_code=7)
            assert active["state"] == "running"
            with dashboard(f) as (client, expect, _):
                expect(b"Running")
                expect(b"\x1b[?25h", action=b"q")
                assert client.wait(timeout=5) == 0
            with terminal(f, "operation", "wait", op) as (waiter, receipt):
                with terminal(f, "status", "watch") as (watch, event):
                    status = event()["data"]
                    assert status["current_operation"] == op and status["aggregate"] == "running"
                    watch.send_signal(signal.SIGINT)
                    assert watch.wait(timeout=5) == 130
                timeout = f.query("operation", "wait", op, "--timeout", "1",
                                  kind="error", exit_code=6)
                assert timeout["operation_id"] == op and timeout["code"] == "wait_timeout"
                waiter.send_signal(signal.SIGINT)
                assert waiter.wait(timeout=5) == 130
                assert receipt()["error"]["operation_id"] == op
            assert daemon.poll() is None and f.receipt("in-flight")["state"] == "running"
            # A pause admitted behind pinned work cannot cancel it.
            native(f, {"pause": {"repo_id": "notes"}}, "queued-pause", lose_reply=True)
            until(lambda: f.receipt("queued-pause"))
            assert f.receipt("queued-pause")["state"] == "pending"
        assert wait(f, op)["outcome"] == "published"
        assert wait(f, f.receipt("queued-pause")["operation_id"])["state"] == "succeeded"
        assert f.query("status", "show")["any_paused"]
        mutate(f, "resume", "second-resume", repo_id="notes")
        good = f.query("repo", "show", "notes")["repositories"][0]
        verified = {d["id"]: d["last_verified_at"] for d in good["destinations"]}
        assert verified["mirror"] and verified["origin"]
        original = f.git(f.work, "rev-parse", "main")
        assert all(f.git(r, "rev-parse", "main") == original for r in f.remotes.values())
        reject = f.remotes["mirror"] / "hooks/pre-receive"
        reject.write_text("#!/bin/sh\nexit 1\n")
        reject.chmod(0o700)
        (f.work / "tracked").write_text("partial update\n")
        failed = sync(f, "partial")
        assert wait(f, failed, exit_code=1)["outcome"] == "partial"
        partial = f.query("status", "show")
        assert partial["aggregate"] == "partial", partial
        row = partial["repositories"][0]
        assert row["local_changes"] is None and row["phase"] == "idle"
        mirror, origin = row["destinations"]
        assert mirror["id"] == "mirror" and mirror["latest_result"] == "failed"
        assert mirror["last_verified_at"] == verified["mirror"] and mirror["reason"]
        assert origin["id"] == "origin" and origin["latest_result"] == "delivered"
        updated = f.git(f.work, "rev-parse", "main")
        assert updated != original and f.git(f.remotes["origin"], "rev-parse", "main") == updated
        assert f.git(f.remotes["mirror"], "rev-parse", "main") == original
        with dashboard(f) as (client, expect, _):
            expect(b"Partial")
            expect(b"Failed")
            expect(mirror["reason"].encode())
            expect(b"\x1b[?25h", action=b"q")
            assert client.wait(timeout=5) == 0
        reject.unlink()
        assert wait(f, sync(f, "repair"))["outcome"] == "published"
        assert f.query("status", "show")["aggregate"] == "synchronized"
        assert all(f.git(r, "rev-parse", "main") == updated for r in f.remotes.values())

    # Only the disposable daemon's built-in timer is running here.
    with f.serve("writer", interval=1):
        with barrier(f) as entered:
            (f.work / "tracked").write_text("timer update\n")
            until(entered.exists)
            scheduled = f.query("status", "show")["current_operation"]
            assert scheduled and scheduled != op
            refused = f.query("operation", "show", scheduled, kind="error", exit_code=5)
            assert refused["code"] == "rejected"
        until(lambda: f.git(f.remotes["mirror"], "rev-parse", "main") != updated)
    timer_tip = f.git(f.work, "rev-parse", "main")
    assert all(f.git(r, "rev-parse", "main") == timer_tip for r in f.remotes.values())


def watch_recovery(f):
    f.repositories()
    with contextlib.ExitStack() as stack:
        with f.serve("admin"):
            enroll(f)
            watch, read = stack.enter_context(terminal(f, "status", "watch"))
            first = read()["data"]
            assert first["connected"] and first["any_paused"]
            start = int(first["sequence"])
            watch.send_signal(signal.SIGSTOP)
            # The daemon retains 128 events. Force a gap while the terminal sleeps.
            for n in range(129):
                mutate(f, "pause", f"pause-{n}", repo_id="notes")
            gap = native(f, {"subscribe": {"after_sequence": start}})["resync_required"]
            assert gap["oldest_sequence"] > start + 1
            watch.send_signal(signal.SIGCONT)
            stale = read()["data"]
            assert stale["stale"] and not stale["connected"] and stale["aggregate"] is None
            assert stale["repositories"][0]["stale"]
            fresh = read()["data"]
            assert fresh["connected"] and int(fresh["sequence"]) == gap["latest_sequence"]
        offline = read()["data"]
        assert offline["stale"] and offline["current_operation"] is None
        with f.serve("admin"):
            latest = read()["data"]
            assert latest["connected"] and not latest["stale"]
            assert latest == f.query("status", "show")
            mutate(f, "resume", "awake", repo_id="notes")
            current = read()["data"]
            assert int(current["sequence"]) == int(latest["sequence"]) + 1
            assert not current["any_paused"]
            watch.send_signal(signal.SIGTERM)
            assert watch.wait(timeout=5) == 143


def recovery_blocked(f):
    # Seed a crash image before startup. A running pause without publication pins
    # cannot be resolved from the registry and must keep new work blocked.
    store = f.runtime / "operations.json"
    data = json.loads(store.read_bytes())
    op = uuid.uuid4().hex
    data["records"].append({
        "client": f"native-admin:{os.geteuid()}", "key": "interrupted",
        "command": {"pause": {"repo_id": "notes"}}, "uncertain": False,
        "operation": {"operation_id": op, "state": "running", "result": None},
    })
    store.write_text(json.dumps(data))
    with f.serve("admin"):
        blocked = f.query("repo", "pause", "notes", "--key", "interrupted",
                          kind="operation", exit_code=5)
        assert blocked["operation_id"] == op and blocked["reason"] == "inspection_required"
        assert blocked == f.query("operation", "show", op, kind="operation", exit_code=5)
        refused = f.query("repo", "pause", "notes", "--key", "new", kind="error", exit_code=6)
        assert refused["code"] == "submission_unknown" and refused["key"] == "new"
        assert f.receipt("new") is None and f.registry_data()["revision"] == 1


def main():
    if not __debug__:
        raise RuntimeError("Assertions must be enabled")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("meshed", type=Path)
    parser.add_argument("daemon", type=Path)
    args = parser.parse_args()
    binaries = [p.resolve(strict=True) for p in (args.meshed, args.daemon)]
    if binaries[0] == binaries[1] or not all(p.is_file() and os.access(p, os.X_OK)
                                           for p in binaries):
        parser.error("two different executable files required")
    for case in [guided_installation, installation, legacy, observer, container_login, admin, tui, tui_terminal_edges, tui_replay, writer, recovery_blocked, watch_recovery]:
        with tempfile.TemporaryDirectory(dir=Path("/tmp").resolve()) as temp:
            case(Fixture(Path(temp), *binaries))
            print(f"ok {case.__name__}", flush=True)


if __name__ == "__main__":
    main()
