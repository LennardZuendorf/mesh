"""folder-backup/17. Explicit binaries with temporary sockets, homes and remotes."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import pwd
import plistlib
import runpy
import signal
import subprocess
import sys
import tempfile
import time

shared = runpy.run_path(str(Path(__file__).with_name("cli-daemon.py")))
Fixture, until, record = (shared[k] for k in ("Fixture", "until", "record"))


def check_heads(expected, primary, copy):
    assert primary == copy == expected, "verified version mismatch"


class BackupFixture(Fixture):
    def __init__(self, path, cli, daemon, legacy):
        super().__init__(path, cli, daemon)
        self.repositories()
        self.daemon += ["--v1-config", self.config]
        self.options["env"]["USER"] = pwd.getpwuid(os.geteuid()).pw_name
        self.legacy = [legacy, "--config", self.config, "--state-dir", self.state,
                       "--log-dir", self.logs]

    def command(self, *args):
        return record(self.run(self.cli, *args, "--runtime", self.runtime, "--json"))["data"]

    def wait_for_rescan(self, source, expected):
        # The socket is live before the startup scan releases the source lock.
        # A previous save can already show the right version while still pending.
        def ready():
            rows = self.command("status", "show")["repositories"]
            return any(row["id"] == source and row["backup"]["version"] == expected
                       and not row["backup"]["pending"] for row in rows)

        until(ready, 30)

    def replay_file_write(self, key, destination, *args):
        result = self.command(*args, destination, "--key", key)
        receipt = self.receipt(key)
        assert receipt["state"] == "succeeded", receipt
        inode = destination.stat().st_ino
        assert self.command(*args, destination, "--key", key) == result
        assert destination.stat().st_ino == inode
        other = destination.with_name(destination.name + "-conflict")
        error = self.query(*args, other, "--key", key, kind="error", exit_code=5)
        assert error["code"] == "key_conflict" and not other.exists(), error
        assert self.receipt(key) == receipt
        status = self.query("operation", "show", receipt["operation_id"], kind="operation")
        assert status["state"] == "succeeded", status

    def confirm(self, group, preview, key):
        verb = "apply" if group == "destination" else "enable"
        args = [group, verb, "--preview", preview["preview_id"],
                "--revision", str(preview["revision"]), "--key", key, "--access"]
        if preview.get("history"):
            args.append("--history")
        op = self.command(*args)
        assert self.receipt(key)["state"] == "succeeded", op
        assert self.command(*args)["operation_id"] == op["operation_id"]
        return op

    def tip(self, repo, ref):
        return self.git(repo, "for-each-ref", "--format=%(objectname)", ref).decode()

    def sync(self, value):
        old = self.git(self.work, "rev-parse", "HEAD")
        (self.work / "tracked").write_text(value)
        result = subprocess.run(self.legacy, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=45, **self.options)
        assert result.returncode == 0 and not result.stderr, result
        synced = self.git(self.work, "rev-parse", "HEAD")
        assert synced != old and self.git(self.work, "rev-parse", "HEAD^") == old
        for name, remote in self.remotes.items():
            event = b" notes: " + name.encode() + b" OK " + synced
            assert sum(line.endswith(event) for line in result.stdout.splitlines()) == 1, result
            assert self.git(remote, "rev-parse", "refs/heads/main") == synced
            assert self.git(remote, "show", "main:tracked") == value.encode()
        return synced


@contextlib.contextmanager
def interrupt_writer(f, phase, *, holds_runner):
    """Crash only this writer. Retain its exact stale files for inspection."""
    socket = f.runtime / "daemon.sock"
    runner = f.state / "runner.lock"
    assert not socket.exists() and not runner.exists()
    command = [*f.daemon, "--writer-state", f.state, "--writer-logs", f.logs,
               "--interval-seconds", "86400"]
    proc = subprocess.Popen(command, stdin=subprocess.DEVNULL, start_new_session=True, **f.options)
    try:
        until(lambda: proc.poll() is not None or socket.is_socket())
        assert proc.poll() is None
        owned = socket.lstat()
        yield
    finally:
        proc.kill()
        assert proc.wait(timeout=5) == -signal.SIGKILL

    # Startup must not steal stale exclusions. Only the harness knows which
    # socket and runner belonged to its own dead child. Never touch Git locks.
    assert socket.is_socket() and os.path.samestat(owned, socket.lstat())
    socket.rename(f.root / (phase + ".sock"))
    if holds_runner:
        before = runner.lstat()
        contents = runner.read_bytes()
        assert json.loads(contents)["pid"] == proc.pid
        result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True,
                                timeout=10, **f.options)
        assert result.returncode == 1 and b"backup ownership or recovery unavailable" in result.stderr, result
        assert not result.stdout and os.path.samestat(before, runner.lstat())
        assert runner.read_bytes() == contents
        runner.rename(f.root / (phase + ".lock"))
    assert not runner.exists()


@contextlib.contextmanager
def hold_reply(remote):
    """The receiver has advanced its branch but the pushing process is waiting."""
    hook = remote / "hooks/post-receive"
    hook.write_text("""#!/bin/sh
cat >> received
n=0
until test -f release; do
    n=$((n+1))
    test "$n" -lt 900 || exit 1
    sleep 0.05
done
touch released
""")
    hook.chmod(0o700)
    try:
        yield remote / "received"
    finally:
        (remote / "release").touch()
        if (remote / "received").exists():
            until((remote / "released").exists)


def await_cut(ready):
    # Poll the evidence more frequently than the general status helper. A
    # completed operation is never accepted as an interruption.
    deadline = time.monotonic() + 30
    while not ready():
        assert time.monotonic() < deadline, "interruption point was not reached"
        time.sleep(0.002)


def interrupt_recovery(f, remote, ref, paths):
    """Interrupt the CLI while its helper holds a runner during extraction."""
    runner = f.state / "runner.lock"
    output = f.root / "standalone"
    args = [f.cli, "backup", "recovery", "extract", "--branch", ref, "--allow-unknown",
            "--location", remote, "--writer-state", f.state, "--to", output]
    assert not runner.exists()
    child = subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, start_new_session=True, **f.options)
    try:
        await_cut(lambda: child.poll() is not None or
                  any(f.root.glob(".mesh-restore-*/" + paths[0].name)))
        assert child.poll() is None, child.communicate(timeout=5)
        # Freeze the helper before sending TERM to the CLI alone. Leave the
        # session leader unreaped until its group has safely resumed.
        def leader_state():
            # macOS system Python lacks waitid. Observe only this child,
            # without reaping it and allowing its process group ID to be reused.
            return subprocess.check_output(
                ["/bin/ps", "-p", str(child.pid), "-o", "state="],
                timeout=3, text=True).strip()[:1]

        os.killpg(child.pid, signal.SIGSTOP)
        try:
            until(lambda: leader_state() == "T")
            stage, = f.root.glob(".mesh-restore-*")
            assert (stage / paths[0].name).is_file() and not (stage / paths[-1].name).exists()
            helper = json.loads(runner.read_bytes())["pid"]
            assert helper != child.pid and os.getpgid(helper) == child.pid
            os.kill(child.pid, signal.SIGTERM)
            os.kill(child.pid, signal.SIGCONT)
            until(lambda: leader_state() == "Z")
        finally:
            os.killpg(child.pid, signal.SIGCONT)
        stdout, stderr = child.communicate(timeout=10)
        assert child.returncode == 143, (stdout, stderr)
    finally:
        if child.poll() is None:
            child.terminate()
            child.communicate(timeout=5)
    until(lambda: not runner.exists())
    assert not output.exists()
    assert all(path.read_text() == "before" for path in paths)
    f.run(*args)
    assert all((output / path.name).read_text() == "before" for path in paths)
    print("ok standalone_recovery_interrupted", flush=True)


def interruptions(f):
    # Many small files keep the capture and restore boundaries observable on
    # fast disks. Wait for on-disk evidence and check both sides of each cut.
    notes = f.root / "notes"
    notes.mkdir()
    paths = [notes / f"note-{i:03d}" for i in range(64)]
    for path in paths:
        path.write_text("before")
    remote = f.root / "notes.git"
    f.git(f.root, "init", "--bare", "-b", "main", remote)
    remote.chmod(0o700)
    with f.serve("writer"):
        f.confirm("destination", f.command("destination", "preview", "disk", "--local"), "disk")
        preview = f.command("backup", "preview", notes, "--primary", f"disk={remote}",
                            "--reviewed-access")
        f.confirm("backup", preview, "enable")
        source = preview["sources"][0]["source_id"]
        binding = preview["bindings"][0]
        ref = binding["device_ref"]
        history = f.state / ("history-" + source)
        receipt = f.state / ("attempt-" + binding["binding_id"] + ".json")

        def verified():
            if receipt.exists():
                attempt = json.loads(receipt.read_bytes())
                if attempt["phase"] == "verified":
                    return attempt["last"]["commit"]

        first = until(verified, 30)
        assert f.tip(remote, ref) == first

    interrupt_recovery(f, remote, ref, paths)

    # No watcher is alive for these edits. Startup must find them.
    for path in paths:
        path.write_text("after")
    blob = f.git(history, "hash-object", "--no-filters", paths[0]).decode()
    loose = history / "objects" / blob[:2] / blob[2:]
    assert not loose.exists()
    with interrupt_writer(f, "capture", holds_runner=True):
        await_cut(loose.exists)
    assert f.git(history, "rev-parse", "HEAD").decode() == first == verified()
    assert f.tip(remote, ref) == first

    with hold_reply(remote) as received:
        with interrupt_writer(f, "push", holds_runner=False):
            until(lambda: received.exists() and received.stat().st_size, 30)
            saved = f.git(history, "rev-parse", "HEAD").decode()
            assert f.git(history, "rev-parse", "HEAD^").decode() == first
            assert f.tip(remote, ref) == saved != first
            assert f.git(remote, "ls-tree", "--format=%(objectname)", saved).splitlines() == [
                blob.encode()] * len(paths)
            print("ok capture_restart", source, first, saved, flush=True)
            synced = f.sync("during backup push")
            attempt = json.loads(receipt.read_bytes())
            assert attempt["phase"] == "pushing" and attempt["in_flight"] == saved
            assert attempt["last"]["commit"] == first
            print("ok two_writers_disjoint", source, saved, synced.decode(), flush=True)

    with f.serve("writer"):
        until(lambda: verified() == saved, 30)
        assert f.tip(remote, ref) == saved
        assert received.read_text().splitlines() == [f"{first} {saved} {ref}"]
        assert f.git(history, "rev-list", "--count", "HEAD") == b"2"
        print("ok push_restart", source, saved, flush=True)

    child = None
    try:
        with interrupt_writer(f, "restore", holds_runner=True):
            f.wait_for_rescan(source, saved)
            preview = f.command("backup", "restore", source, "--version", first, "--in-place")
            apply = ["backup", "restore-apply", "--in-place", "--preview", preview["preview_id"],
                     "--revision", str(preview["revision"]), "--key", "interrupted"]
            child = subprocess.Popen([f.cli, *apply, "--runtime", f.runtime, "--json"],
                                     stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                     stderr=subprocess.PIPE, **f.options)
            await_cut(lambda: paths[0].read_text() == "before" or child.poll() is not None)
            assert child.poll() is None, child.communicate()
        output, errors = child.communicate(timeout=10)
    finally:
        if child is not None and child.poll() is None:
            child.kill()
            child.communicate(timeout=5)
    assert child.returncode == 6 and record(output)["error"]["code"] == "submission_unknown", errors
    op = f.receipt("interrupted")["operation_id"]
    journal = f.state / ("restore-" + op + ".json")
    recovery = f.state / ("restore-" + op + ".files")
    assert json.loads(journal.read_bytes())["phase"] in ("prepared", "applied", "saving")
    assert paths[0].read_text() == "before" and (recovery / "0").read_text() == "after"
    paths[0].write_text("edited after interruption")
    contents = [p.read_bytes() for p in paths]
    with f.serve("writer"):
        result = f.query(*apply, kind="operation", exit_code=5)
        assert result["operation_id"] == op and result["state"] == "blocked", result
        assert f.receipt("interrupted")["state"] == "blocked"
        row, = f.command("status", "show")["repositories"]
        assert row["state"] == "blocked" and row["backup"]["problem"] == "conflict", row
        assert row["destinations"][0]["reason"] == "inspection required", row
        assert contents == [p.read_bytes() for p in paths]
        assert (recovery / "0").read_text() == "after"
        assert f.git(history, "rev-parse", "HEAD").decode() == saved == f.tip(remote, ref)
        assert f.git(history, "show", first + ":" + paths[0].name) == b"before"
        assert not (notes / ".git").exists()
    print("ok restore_restart_blocked", source, op, flush=True)


def creation(f):
    """Interrupt a GitHub POST after acceptance, before Mesh has a response."""
    context = f.root / "home/.config/gh"
    context.mkdir(parents=True, mode=0o700)
    gh = f.root / "gh"
    gh.write_text("""#!/usr/bin/python3
import json, os, sys, time
from pathlib import Path
args = sys.argv[1:]
assert args[0] == "api" and args[args.index("--hostname")+1] == "example.test"
method = args[args.index("--method")+1]
endpoint, = [v for v in args if v.startswith('/')]
context = Path(os.environ["GH_CONFIG_DIR"])
with (context / "ledger").open("a") as out:
    print(method, endpoint, file=out)
if method == "POST":
    assert endpoint == "/user/repos"
    body = json.load(sys.stdin)
    assert body["private"] is True and body["auto_init"] is False
    (context / "accepted").write_text(body["name"])
    for _ in range(600):
        if (context / "release").exists():
            break
        time.sleep(0.05)
    (context / "released").touch()
    sys.exit(1)
if endpoint == "/user":
    print("HTTP/2.0 200 OK\\r\\n\\r\\n" + json.dumps({"login":"alex","id":1}))
else:
    assert endpoint.startswith("/repos/alex/mesh-")
    print("HTTP/2.0 404 Missing\\r\\n\\r\\n{}")
    sys.exit(1)
""")
    gh.chmod(0o700)
    f.daemon += ["--github-cli", gh]
    notes = f.root / "Notes"
    notes.mkdir()
    (notes / "draft").write_text("local only")
    accepted = context / "accepted"
    try:
        with interrupt_writer(f, "create", holds_runner=False):
            dest = f.command("destination", "preview", "home", "--owner", "alex",
                             "--host", "example.test")
            f.confirm("destination", dest, "configure")
            plan = f.command("backup", "preview", notes, "--primary", "home")
            binding = plan["bindings"][0]["binding_id"]
            f.confirm("backup", plan, "enable")
            until(lambda: accepted.exists() and accepted.read_text() == "mesh-" + binding, 30)
            intent = f.state / ("provision-" + binding + ".json")
            assert json.loads(intent.read_bytes())["phase"] == "creating"
    finally:
        (context / "release").touch()
    until((context / "released").exists)
    requests = (context / "ledger").read_text().splitlines()
    assert requests.count("POST /user/repos") == 1
    with f.serve("writer"):
        until(lambda: json.loads(intent.read_bytes())["phase"] == "needs_review", 30)
        assert json.loads(intent.read_bytes())["remote_id"] is None
        assert (context / "ledger").read_text().splitlines() == requests
        assert (notes / "draft").read_text() == "local only"
    print("ok creation_restart_needs_review", binding, flush=True)


@contextlib.contextmanager
def rendered_writer(f):
    """Run the actual job arguments directly without registering a system job."""
    renderer = Path(__file__).resolve().parents[1] / "packaging/macos/render-daemon.py"
    original = f.daemon
    f.config.chmod(0o600)
    label = "mesh.backup." + f.root.name
    data = f.run(sys.executable, renderer, "--label", label, "--daemon", *original,
                 "--writer-state", f.state, "--writer-logs", f.logs, "--interval-seconds", "300")
    job = plistlib.loads(data)
    assert job["Label"] == label and job["RunAtLoad"] and job["Umask"] == 0o077
    if sys.platform == "darwin":
        plist = f.root / (label + ".plist")
        plist.write_bytes(data)
        f.run("/usr/bin/plutil", "-lint", plist)
    f.daemon = job["ProgramArguments"]
    try:
        # All writer flags are already in the rendered program arguments.
        with f.serve("observer"):
            yield
    finally:
        f.daemon = original


def exercise(f):
    notes = f.root / "documents" / "Notes"
    notes.mkdir(parents=True)
    (notes / "draft").write_bytes(b"first\x00version")
    (notes / "draft").chmod(0o755)
    (notes / "skip").write_bytes(b"ignored")
    (notes / ".gitignore").write_text("skip\n")
    repo = f.root / "projects" / "Notes"
    repo.parent.mkdir()
    f.git(f.root, "clone", f.remotes["origin"], repo)
    f.git(repo, "remote", "add", "mirror", f.remotes["mirror"])
    f.git(repo, "config", "commit.gpgSign", "true")
    (repo / "tracked").write_text("staged")
    f.git(repo, "add", "tracked")
    (repo / "tracked").write_text("working")
    git_paths = [repo / ".git" / name for name in ("config", "HEAD", "index")]
    hook = repo / ".git/hooks/pre-commit"
    hook.write_text("#!/bin/sh\nexit 1\n")
    hook.chmod(0o700)
    git_paths.append(hook)
    initial_head = f.git(repo, "rev-parse", "HEAD")
    original = [p.read_bytes() for p in git_paths]
    stores = [f.root / (name + ".git") for name in ("primary", "archive", "project")]
    for store in stores:
        f.git(f.root, "init", "--bare", "-b", "main", store)
        store.chmod(0o700)

    cli, confirm, tip = f.command, f.confirm, f.tip

    with f.serve("writer"):
        dest = cli("destination", "preview", "disk", "--local")
        confirm("destination", dest, "configure")
        before = f.registry.read_bytes()
        refs = f.refs()
        error = f.query("backup", "preview", f.work, "--primary", f"disk={stores[0]}",
                        "--reviewed-access", kind="error", exit_code=5)
        assert error["code"] == "conflict" and f.refs() == refs, error
        assert f.registry.read_bytes() == before
        print("ok v1_first", flush=True)
        preview = cli("backup", "preview", notes, "--primary", f"disk={stores[0]}",
                      "--copy", f"disk={stores[1]}", "--reviewed-access")
        assert f.registry.read_bytes() == before and not (notes / ".git").exists()
        assert all(not tip(path, "refs/heads") for path in stores)
        confirm("backup", preview, "enable")
        source = preview["sources"][0]["source_id"]
        targets = {b["role"]: b for b in preview["bindings"]}
        primary, copy = targets["primary"], targets["copy"]
        primary_ref, copy_ref = primary["device_ref"], copy["device_ref"]

        assert primary["binding_id"] != copy["binding_id"]
        assert primary_ref == copy_ref == "refs/heads/mesh-device"

        def equal():
            first, second = tip(stores[0], primary_ref), tip(stores[1], copy_ref)
            return first if first and first == second else None

        first = until(equal, 30)
        for store in stores[:2]:
            assert f.git(store, "for-each-ref", "--format=%(refname)", "refs/heads") == b"refs/heads/mesh-device"
        assert f.git(stores[0], "ls-tree", "--name-only", first).splitlines() == [b".gitignore", b"draft"]
        assert not (notes / ".git").exists()
        other = cli("backup", "preview", repo, "--primary", f"disk={stores[2]}", "--reviewed-access")
        confirm("backup", other, "second")
        assert source != other["sources"][0]["source_id"]
        project = until(lambda: tip(stores[2], other["bindings"][0]["device_ref"]), 30)
        assert f.git(stores[2], "show", project + ":tracked") == b"working"
        assert original == [p.read_bytes() for p in git_paths]
        project_id = other["sources"][0]["source_id"]
        offline = f.root / "offline.git"
        stores[0].rename(offline)
        (notes / "draft").write_text("second")
        newer = until(lambda: (v := tip(stores[1], copy_ref)) and v != first and v, 30)
        assert f.git(stores[1], "show", newer + ":draft") == b"second"
        assert tip(offline, primary_ref) == first
        until(lambda: '"partial"' in json.dumps(cli("status", "show")), 20)
        archive_offline = f.root / "archive-offline.git"
        stores[1].rename(archive_offline)
        (notes / "draft").write_text("saved offline")

        def offline_save():
            path = f.state / ("save-" + source + ".json")
            latest = json.loads(path.read_bytes())["commit"]
            return latest if latest not in (first, newer) else None

        local = until(offline_save, 30)
        assert tip(offline, primary_ref) == first
        assert tip(archive_offline, copy_ref) == newer
        assert f.git(f.state / ("history-" + source), "show", local + ":draft") == b"saved offline"
        def notes_row():
            return next(row for row in cli("status", "show")["repositories"] if row["id"] == source)
        until(lambda: notes_row()["backup"]["version"] == local, 30)
        print("ok both_offline", local, flush=True)

    # The observer can only use persisted evidence. Keep it visible as stale.
    writer = f.daemon
    try:
        f.daemon = writer[:-2]  # Omit the writer-only version 1 policy.
        with f.serve("observer"):
            observed = notes_row()
            assert observed["state"] == "unavailable" and observed["stale"], observed
            assert observed["backup"]["version"] == local
            assert {d["last_verified_version"] for d in observed["destinations"]} == {first, newer}
    finally:
        f.daemon = writer
    print("ok observer_backup_restart", local, flush=True)

    # Lose the source before either destination has received its latest save.
    absent = f.root / "disconnected"
    notes.rename(absent)
    with f.serve("writer"):
        assert cli("backup", "history", source)["version"]["commit"] == local
        recovered = f.root / "local-recovery"
        cli("backup", "restore", source, "--version", local, "--to", recovered, "--key", "offline-extract")
        assert (recovered / "draft").read_text() == "saved offline"
        assert not (recovered / "skip").exists() and not notes.exists()
        assert tip(offline, primary_ref) == first
        assert tip(archive_offline, copy_ref) == newer
    absent.rename(notes)
    print("ok restore_without_source_or_destinations", local, flush=True)

    # Add an already backed-up working tree to the authoritative v1 configuration.
    # Both processes must reject it even with the backup writer initially stopped.
    config = f.config.read_bytes()
    overlap = json.loads(config)
    overlap["repos"][0]["path"] = str(repo)
    f.config.write_text(json.dumps(overlap))
    (repo / "tracked").write_text("unsaved")
    previous = f.refs()
    failed = subprocess.run(f.legacy, stdin=subprocess.DEVNULL, capture_output=True,
                            timeout=45, **f.options)
    assert failed.returncode == 1 and not failed.stdout, failed
    assert b"notes: FAILED: backup ownership" in failed.stderr, failed
    with f.serve("writer"):
        def blocked():
            return any(row["id"] == project_id and row["state"] == "blocked"
                       and row["backup"]["problem"] == "identity_mismatch"
                       for row in cli("status", "show")["repositories"])
        until(blocked, 30)
    assert previous == f.refs() and original == [p.read_bytes() for p in git_paths]
    assert (repo / "tracked").read_text() == "unsaved"
    assert f.git(repo, "rev-parse", "HEAD") == initial_head
    assert not (repo / ".git/FETCH_HEAD").exists()
    assert f.git(f.state / ("history-" + project_id), "rev-parse", "HEAD").decode() == project
    assert tip(stores[2], other["bindings"][0]["device_ref"]) == project
    print("ok backup_first", project_id, project, flush=True)
    f.config.write_bytes(config)
    with f.serve("writer"):
        f.wait_for_rescan(source, local)
        assert cli("backup", "history", source)["version"]["commit"] == local
        archive_offline.rename(stores[1])
        offline.rename(stores[0])
        newer = local

    with f.serve("writer"):
        def rescanned():
            rows = cli("status", "show")["repositories"]
            return len(rows) == 2 and all(r["backup"]["version"] and not r["backup"]["pending"] for r in rows)

        until(rescanned, 30)
        until(lambda: equal() == newer, 30)
        check_heads(newer, tip(stores[0], primary_ref), tip(stores[1], copy_ref))
        print("ok outage_sleep_restart", newer, flush=True)
        cli("backup", "history", source)
        cli("backup", "compare", source, "--other", first)
        target = f.root / "restored"
        f.replay_file_write("extract-first", target, "backup", "restore", source, "--version", first, "--to")
        assert (target / "draft").read_bytes() == b"first\x00version"
        assert (target / "draft").stat().st_mode & 0o111
        assert not (target / "skip").exists()
        saved = f.root / "recovery.json"

        def verified():
            return all((f.state / ("attempt-" + b["binding_id"] + ".json")).is_file()
                       and (json.loads((f.state / ("attempt-" + b["binding_id"] + ".json")).read_bytes()).get("last") or {}).get("commit") == newer
                       for b in targets.values())

        until(verified, 30)
        f.replay_file_write("export-copy", saved, "backup", "recovery", "export", source,
                            "--target", copy["binding_id"], "--file")
        assert saved.stat().st_mode & 0o077 == 0
        review = cli("backup", "restore", source, "--version", first, "--in-place")
        assert (notes / "draft").read_text() == "saved offline" and review["edits"]
        apply = ["backup", "restore-apply", "--in-place", "--preview", review["preview_id"],
                 "--revision", str(review["revision"]), "--key", "undo"]
        receipt = cli(*apply)
        assert receipt["state"] == "succeeded", receipt
        assert cli(*apply)["operation_id"] == receipt["operation_id"]
        assert (notes / "draft").read_bytes() == b"first\x00version"
        assert (notes / "skip").read_bytes() == b"ignored"
        restored_tip = until(lambda: (v := equal()) and v != newer and v, 30)
        assert f.git(stores[1], "rev-parse", restored_tip + "^").decode() == newer
        print("ok restore_in_place_replay", restored_tip, flush=True)
        assert (f.state / ("history-" + source)).is_dir()
        check_heads(restored_tip, tip(stores[0], primary_ref), tip(stores[1], copy_ref))
        assert not (notes / ".git").exists()
    # Withdraw the backup job with the source still enrolled. A new version 1
    # process must continue to honor the same claims and advance both remotes.
    assert not (f.runtime / "daemon.sock").exists()
    claims = [f.registry, f.state / "backup-claims.required", f.state / "backup-claims.json"]
    enrolled = [p.read_bytes() for p in claims]
    assert source.encode() in enrolled[2]
    # A stopped writer still owns its sources and private directories.
    extract = [f.cli, "backup", "recovery", "extract", saved, "--location", stores[1]]
    f.run(*extract, "--to", f.root / "undeclared", exit_code=2)
    for blocked in (notes, f.state, f.logs, f.runtime, f.work, stores[0]):
        output = blocked / "must-not-exist"
        f.run(*extract, "--to", output, "--writer-state", f.state, exit_code=2)
        assert not output.exists()
    safe = f.root / "safe-output"
    f.run(*extract, "--to", safe, "--writer-state", f.state)
    assert (safe / "draft").read_text() == "saved offline"
    assert enrolled == [p.read_bytes() for p in claims]
    (notes / "draft").write_text("while stopped")
    synced = f.sync("after stopping backup")
    assert enrolled == [p.read_bytes() for p in claims]
    assert f.config.read_bytes() == config and original == [p.read_bytes() for p in git_paths]
    assert f.git(f.state / ("history-" + source), "rev-parse", "HEAD").decode() == restored_tip
    check_heads(restored_tip, tip(stores[0], primary_ref), tip(stores[1], copy_ref))
    with rendered_writer(f):
        until(rescanned, 30)
        resumed = until(lambda: (v := equal()) and v != restored_tip and v, 30)
        assert f.git(stores[0], "rev-parse", resumed + "^").decode() == restored_tip
        assert f.git(stores[1], "show", resumed + ":draft") == b"while stopped"
        assert enrolled == [p.read_bytes() for p in claims]
        assert f.git(f.work, "rev-parse", "HEAD") == synced
        confirm("backup", cli("backup", "detach", source), "detach")
        assert all(row["id"] != source for row in cli("status", "show")["repositories"])
        check_heads(resumed, tip(stores[0], primary_ref), tip(stores[1], copy_ref))
    print("ok rollback_keeps_history", restored_tip, synced.decode(), flush=True)

    f.registry.rename(f.root / "offline-registry")
    f.state.rename(f.root / "offline-state")
    restored = f.root / "recovered"
    f.run(f.cli, "backup", "recovery", "inspect", saved)
    f.run(f.cli, "backup", "recovery", "extract", saved, "--location", stores[1], "--to", restored, "--no-local-writer")
    assert (restored / "draft").read_text() == "saved offline" and not f.registry.exists()
    unknown = f.root / "recovered-unverified"
    f.run(f.cli, "backup", "recovery", "extract", "--branch", copy_ref, "--allow-unknown",
          "--location", stores[1], "--to", unknown, "--no-local-writer")
    assert (unknown / "draft").read_text() == "while stopped"
    print("ok restore_from_copy", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Enable assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("mesh", "daemon", "meshed"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--negative-control", action="store_true")
    args = parser.parse_args()
    try:
        check_heads("wrong", "saved", "saved")
    except AssertionError as error:
        if args.negative_control:
            raise
        assert str(error) == "verified version mismatch"
    else:
        raise AssertionError("incorrect tip was accepted")
    paths = [p.resolve(strict=True) for p in (args.mesh, args.daemon, args.meshed)]
    assert len(set(paths)) == 3 and all(p.is_file() and os.access(p, os.X_OK) for p in paths)
    print("Running rendered job arguments in disposable processes without launchd.", flush=True)
    for case in [creation, interruptions, exercise]:
        with tempfile.TemporaryDirectory(dir=Path("/tmp").resolve()) as tmp:
            case(BackupFixture(Path(tmp), *paths))
