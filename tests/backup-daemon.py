"""folder-backup/17. Explicit binaries with temporary sockets, homes and remotes."""
import argparse
import contextlib
import fcntl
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

    def offline_scan_complete(self, row):
        # The pending save survives restart. Only the new scan reports why
        # delivery is blocked after it has released the source.
        backup = row["backup"]
        return (row["phase"] == "idle" and row["state"] == "blocked"
                and backup["problem"] == "unavailable" and backup["pending"]
                and backup.get("sync") == "pending" and not (self.state / "runner.lock").exists())

    def wait_for_review(self, source, kind, *, declined=False, seconds=45):
        # Review reads share the runner with every folder's startup scan.
        # A declined deletion keeps its review kind but changes its sync status.
        phase = "remote_history" if kind == "approve_remote_history" else kind
        if declined:
            phase = "declined"

        def ready():
            rows = self.command("status", "show")["repositories"]
            if any(row["phase"] != "idle" for row in rows) or (self.state / "runner.lock").exists():
                return False
            return any(row["id"] == source and row["state"] == "blocked"
                       and row["backup"].get("sync") == phase for row in rows)

        until(ready, seconds)
        review = self.command("sync", "review", source)
        assert review["kind"] == kind, review["kind"]
        return review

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
            event = b" notes: " + name.encode() + b" OK " + synced + b" verified"
            assert sum(line.endswith(event) for line in result.stdout.splitlines()) == 1, result
            assert self.git(remote, "rev-parse", "refs/heads/main") == synced
            assert self.git(remote, "show", "main:tracked") == value.encode()
        return synced


def unlocked(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False
    finally:
        os.close(fd)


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

    # A child the daemon was spawning holds its locks until it execs.
    until(lambda: all(map(unlocked, (f.runtime, f.runtime / "daemon.lock",
                                     f.root, f.state, f.logs))))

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
        assert ref == "refs/heads/main"
        assert preview["sources"][0]["mode"] == "sync"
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
        with interrupt_writer(f, "push", holds_runner=True):
            until(lambda: received.exists() and received.stat().st_size, 30)
            saved = f.git(history, "rev-parse", "HEAD").decode()
            assert f.git(history, "rev-parse", "HEAD^").decode() == first
            assert f.tip(remote, ref) == saved != first
            assert f.git(remote, "ls-tree", "--format=%(objectname)", saved).splitlines() == [
                blob.encode()] * len(paths)
            print("ok capture_restart", source, first, saved, flush=True)
            # A complete cycle now retains runner exclusion through delivery.
            before = f.refs()
            assert f.run(*f.legacy) == b"Global sync lock occupied; skipped\n"
            assert f.refs() == before
            attempt = json.loads(receipt.read_bytes())
            assert attempt["phase"] == "pushing" and attempt["in_flight"] == saved
            assert attempt["last"]["commit"] == first
            assert (f.state / "runner.lock").is_file()
    synced = f.sync("after interrupted push")
    print("ok two_writers_disjoint", source, saved, synced.decode(), flush=True)

    with f.serve("writer"):
        until(lambda: verified() == saved, 30)
        assert f.tip(remote, ref) == saved
        assert received.read_text().splitlines() == [f"{first} {saved} {ref}"]
        assert f.git(history, "rev-list", "--count", "HEAD") == b"2"
        print("ok push_restart", source, saved, flush=True)

    def read_live(path):
        # A restore moves the old inode into recovery before publishing the new one.
        try:
            return path.read_bytes()
        except FileNotFoundError:
            return None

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
            await_cut(lambda: read_live(paths[0]) == b"before" or child.poll() is not None)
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
    assert json.loads(journal.read_bytes())["phase"] in ("prepared", "displaced", "applied", "saving")
    assert paths[0].read_text() == "before" and (recovery / "0").read_text() == "after"
    paths[0].write_text("edited after interruption")
    contents = [read_live(p) for p in paths]
    assert contents.count(None) <= 1
    for index, content in enumerate(contents):
        if content is None:
            assert (recovery / str(index)).read_bytes() == b"after"
            assert (recovery / f"new-{index}").read_bytes() == b"before"
    with f.serve("writer"):
        result = f.query(*apply, kind="operation", exit_code=5)
        assert result["operation_id"] == op and result["state"] == "blocked", result
        assert f.receipt("interrupted")["state"] == "blocked"
        row, = f.command("status", "show")["repositories"]
        assert row["state"] == "blocked" and row["backup"]["problem"] == "conflict", row
        assert row["destinations"][0]["reason"] == "inspection required", row
        assert contents == [read_live(p) for p in paths]
        assert (recovery / "0").read_text() == "after"
        assert f.git(history, "rev-parse", "HEAD").decode() == saved == f.tip(remote, ref)
        assert f.git(history, "show", first + ":" + paths[0].name) == b"before"
        assert not (notes / ".git").exists()
    print("ok restore_restart_blocked", source, op, flush=True)


def creation(f):
    """An old host context cannot authorize creation for a new sync.

    The provider's interrupted POST and no-retry checks are exercised in
    crates/meshed-daemon/tests/backup_create_interrupt.rs.
    """
    context = f.root / "home/.config/gh"
    context.mkdir(parents=True, mode=0o700)
    gh = f.root / "gh"
    gh.write_text("""#!/usr/bin/python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
assert args[0] == "api" and args[args.index("--hostname")+1] == "example.test"
method = args[args.index("--method")+1]
endpoint, = [v for v in args if v.startswith('/')]
context = Path(os.environ["GH_CONFIG_DIR"])
with (context / "ledger").open("a") as out:
    print(method, endpoint, file=out)
assert method == "GET" and endpoint == "/user"
print("HTTP/2.0 200 OK\\r\\n\\r\\n" + json.dumps({"login":"alex","id":1}))
""")
    gh.chmod(0o700)
    f.daemon += ["--github-cli", gh]
    notes = f.root / "Notes"
    notes.mkdir()
    (notes / "draft").write_text("local only")
    ledger = context / "ledger"
    with f.serve("writer"):
        dest = f.command("destination", "preview", "home", "--owner", "alex",
                         "--host", "example.test", "--context", str(context))
        f.confirm("destination", dest, "configure")
        before = f.registry.read_bytes()
        requests = ledger.read_text().splitlines()
        assert requests and set(requests) == {"GET /user"}
        denied = f.query("backup", "preview", notes, "--primary", "home",
                         kind="error", exit_code=5)
        assert denied["code"] == "sign_in_required", denied
        assert before == f.registry.read_bytes()
        assert not list(f.state.glob("provision-*.json"))
    with f.serve("writer"):
        assert not f.command("sync", "list")["sources"]
        assert before == f.registry.read_bytes()
        assert ledger.read_text().splitlines() == requests
        assert not list(f.state.glob("history-*"))
        assert not list(f.state.glob("provision-*.json"))
        assert (notes / "draft").read_text() == "local only"
    print("ok host_credential_cannot_create_storage", flush=True)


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
        assert primary_ref == copy_ref == "refs/heads/main"

        def equal():
            first, second = tip(stores[0], primary_ref), tip(stores[1], copy_ref)
            return first if first and first == second else None

        first = until(equal, 30)
        for store in stores[:2]:
            assert f.git(store, "for-each-ref", "--format=%(refname)", "refs/heads") == b"refs/heads/main"
        assert f.git(stores[0], "ls-tree", "--name-only", first).splitlines() == [b".gitignore", b"draft"]
        assert not (notes / ".git").exists()
        # Existing repositories need a separate ownership transfer. Even a
        # rejected preview must preserve the staged and unstaged versions.
        before = f.registry.read_bytes()
        denied = f.query("backup", "preview", repo, "--primary", f"disk={stores[2]}",
                         "--reviewed-access", kind="error", exit_code=5)
        assert denied["code"] == "conflict", denied
        assert f.registry.read_bytes() == before and not tip(stores[2], "refs/heads")
        assert original == [p.read_bytes() for p in git_paths]
        assert f.git(repo, "show", ":tracked") == b"staged"
        assert (repo / "tracked").read_text() == "working"

        # Distinct eligible folders with the same basename retain independent
        # identities and storage, even while one of them is offline.
        project_notes = f.root / "standalone" / "Notes"
        project_notes.mkdir(parents=True)
        (project_notes / "tracked").write_text("working")
        other = cli("sync", "preview", project_notes, "--primary", f"disk={stores[2]}",
                    "--reviewed-access")
        confirm("sync", other, "second")
        project_id = other["sources"][0]["source_id"]
        assert source != project_id
        project = until(lambda: tip(stores[2], other["bindings"][0]["device_ref"]), 60)
        assert f.git(stores[2], "show", project + ":tracked") == b"working"
        f.wait_for_rescan(source, first)
        f.wait_for_rescan(project_id, project)

        history = f.state / ("history-" + source)
        pending = f.state / ("sync-" + source + ".json")

        def notes_row():
            return next(row for row in cli("status", "show")["repositories"] if row["id"] == source)

        def offline_save(expected):
            manifest = json.loads(pending.read_bytes())
            tree = manifest["pending"]
            if not tree or f.git(history, "show", tree + ":draft") != expected:
                return None
            row = notes_row()
            if not f.offline_scan_complete(row):
                return None
            if row["backup"].get("pending_save", {}).get("version") != manifest["pending_version"]:
                return None
            assert row["backup"]["version"] == first and row["state"] != "synchronized", row
            assert f.git(history, "rev-parse", "HEAD").decode() == first
            assert f.git(history, "cat-file", "-t", tree) == b"tree"
            assert f.git(history, "rev-parse", "refs/mesh/pending/" + tree).decode() == tree
            return tree

        offline = f.root / "offline.git"
        stores[0].rename(offline)
        (notes / "draft").write_text("second")
        second = until(lambda: offline_save(b"second"), 30)
        # One failed required fetch blocks the local commit and all sends.
        check_heads(first, tip(offline, primary_ref), tip(stores[1], copy_ref))
        archive_offline = f.root / "archive-offline.git"
        stores[1].rename(archive_offline)
        (notes / "draft").write_text("saved offline")
        local = until(lambda: offline_save(b"saved offline"), 30)
        assert local != second and f.git(history, "show", second + ":draft") == b"second"
        check_heads(first, tip(offline, primary_ref), tip(archive_offline, copy_ref))
        assert f.git(history, "ls-tree", "--name-only", local).splitlines() == [b".gitignore", b"draft"]
        print("ok both_offline", local, flush=True)

    # The observer can only use persisted evidence. Keep it visible as stale.
    writer = f.daemon
    try:
        f.daemon = writer[:-2]  # Omit the writer-only version 1 policy.
        with f.serve("observer"):
            observed = notes_row()
            assert observed["state"] == "unavailable" and observed["stale"], observed
            assert observed["backup"]["version"] == first
            assert {d["last_verified_version"] for d in observed["destinations"]} == {first}
    finally:
        f.daemon = writer
    print("ok observer_backup_restart", local, flush=True)

    # Lose the source before either destination has received its latest save.
    absent = f.root / "disconnected"
    notes.rename(absent)
    with f.serve("writer"):
        # Offline history needs the runner held by the other folder's startup scan.
        # The disconnected folder must keep its pending save.
        f.wait_for_rescan(project_id, project)
        assert cli("backup", "history", source)["version"]["commit"] == first
        snapshot = cli("sync", "pending", source, "--path", "draft", "--byte-offset", "0")
        assert snapshot["tree"] == local and bytes(snapshot["contents"]) == b"saved offline"
        assert snapshot["length"] == len(b"saved offline")
        recovered = f.root / "local-recovery"
        cli("backup", "restore", source, "--version", first, "--to", recovered, "--key", "offline-extract")
        assert (recovered / "draft").read_bytes() == b"first\x00version"
        assert not (recovered / "skip").exists() and not notes.exists()
        check_heads(first, tip(offline, primary_ref), tip(archive_offline, copy_ref))
    absent.rename(notes)
    print("ok restore_without_source_or_destinations", local, flush=True)

    # An enrolled folder cannot be claimed by an edited v1 configuration.
    # Both processes must reject it even with the backup writer initially stopped.
    config = f.config.read_bytes()
    overlap = json.loads(config)
    overlap["repos"][0]["path"] = str(project_notes)
    f.config.write_text(json.dumps(overlap))
    (project_notes / "tracked").write_text("unsaved")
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
    assert (project_notes / "tracked").read_text() == "unsaved"
    assert (repo / "tracked").read_text() == "working" and f.git(repo, "show", ":tracked") == b"staged"
    assert f.git(repo, "rev-parse", "HEAD") == initial_head
    assert not (repo / ".git/FETCH_HEAD").exists()
    assert f.git(f.state / ("history-" + project_id), "rev-parse", "HEAD").decode() == project
    assert tip(stores[2], other["bindings"][0]["device_ref"]) == project
    print("ok backup_first", project_id, project, flush=True)
    f.config.write_bytes(config)
    with f.serve("writer"):
        # Restoring the configuration lets the sibling publish its edit too.
        project_ref = other["bindings"][0]["device_ref"]
        updated = until(lambda: (v := tip(stores[2], project_ref)) and v != project and v, 30)
        f.wait_for_rescan(project_id, updated)
        until(lambda: offline_save(b"saved offline") == local, 30)
        assert cli("backup", "history", source)["version"]["commit"] == first
        archive_offline.rename(stores[1])
        offline.rename(stores[0])

    with f.serve("writer"):
        def rescanned(expected):
            rows = cli("status", "show")["repositories"]
            versions = {r["id"]: r["backup"]["version"] for r in rows if not r["backup"]["pending"]}
            return len(rows) == 2 and versions == {source: expected, project_id: updated}

        newer = until(lambda: (v := equal()) and v != first and v, 45)
        until(lambda: rescanned(newer), 30)
        assert f.git(history, "rev-parse", newer + "^").decode() == first
        assert f.git(history, "rev-parse", newer + "^{tree}").decode() == local
        assert not json.loads(pending.read_bytes())["pending"]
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
        # The socket is ready before the two startup scans and both pushes.
        # Wait for the new remote commit before checking the writer's view.
        resumed = until(lambda: (v := equal()) and v != restored_tip and v, 60)
        until(lambda: rescanned(resumed), 30)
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


def unborn(f):
    notes = f.root / "empty"
    notes.mkdir()
    target = f.root / "empty.git"
    f.git(f.root, "init", "--bare", "-b", "main", target)
    target.chmod(0o700)
    cli = f.command
    with f.serve("writer"):
        f.confirm("destination", cli("destination", "preview", "disk", "--local",
                                     "--byte-limit", "8"), "profile")
        preview = cli("backup", "preview", notes, "--primary", f"disk={target}",
                      "--exclude", "excluded", "--reviewed-access")
        assert preview["sources"][0]["mode"] == "sync"
        source = preview["sources"][0]["source_id"]
        f.confirm("sync", preview, "enable")
        def waiting():
            row, = cli("status", "show")["repositories"]
            backup = row["backup"]
            if row["phase"] != "idle" or backup["version"]:
                return False
            if path == "held":
                return backup.get("sync") == "pending" and backup.get("pending_save", {}).get("held") == 1
            return backup.get("sync") == "idle" and not backup["pending"] and not backup.get("pending_save")
        for path in (None, "excluded", "held"):
            if path:
                (notes / path).write_bytes(b"0123456789")
                cli("sync", "refresh", source)
            until(waiting, 45)
            assert not f.tip(target, "refs/heads")
            assert not f.tip(f.state / ("history-" + source), "refs/heads")
        previous = cli("sync", "pending", source)["pending"]
    offline = f.root / "offline.git"
    target.rename(offline)
    (notes / "eligible").write_text("first")

    def first_capture():
        row, = cli("status", "show")["repositories"]
        backup = row["backup"]
        current = backup.get("pending_save")
        if not current or not f.offline_scan_complete(row):
            return None
        if current["version"] == previous:
            return None
        read = cli("sync", "pending", source, "--version", current["version"], "--path", "eligible")
        assert bytes(read["contents"]) == b"first"
        assert not backup["version"] and not backup["saved_at"]
        assert current["saved_at"] and current["held"] == 1, current
        return current

    with f.serve("writer"):
        captured = until(first_capture, 45)
    with f.serve("writer"):
        assert until(first_capture, 45) == captured
    print("ok pending_before_first_commit_after_restart", flush=True)
    offline.rename(target)
    with f.serve("writer"):
        commit = until(lambda: f.tip(target, "refs/heads/main"), 45)
        assert f.git(target, "ls-tree", "--name-only", commit) == b"eligible"
    print("ok unborn_until_first_eligible_file", flush=True)


def overlapping_import(f):
    folder, peer, bare = [f.root / n for n in ("drafts", "peer", "base.git")]
    folder.mkdir()
    f.git(f.root, "init", "-b", "main", peer)
    f.git(peer, "config", "user.name", "Peer")
    f.git(peer, "config", "user.email", "peer@example.test")
    for path in ("note", "dir", "script"):
        (peer / path).write_bytes(b"remote")
    (peer / "script").chmod(0o700)
    f.git(peer, "add", ".")
    f.git(peer, "commit", "-m", "remote base")
    f.git(f.root, "clone", "--bare", peer, bare)
    bare.chmod(0o700)
    (folder / "note").write_bytes(b"mine")
    (folder / "dir").mkdir()
    (folder / "dir/file").write_bytes(b"child")
    (folder / "script").write_bytes(b"remote")
    cli = f.command
    with f.serve("writer"):
        f.confirm("destination", cli("destination", "preview", "disk", "--local"), "disk")
        start = cli("sync", "preview", folder, "--primary", f"disk={bare}", "--reviewed-access")
        sid = start["sources"][0]["source_id"]
        f.confirm("sync", start, "begin")
        first = f.wait_for_review(sid, "approve_remote_history")
        reused = f.query("sync", "decide", sid, "--key", "begin", "--preview", first["preview_id"],
                         kind="error", exit_code=5)
        assert reused["code"] == "key_conflict"
        assert cli("sync", "decide", sid, "--key", "allow", "--preview", first["preview_id"])["accepted"]
        overlap = f.wait_for_review(sid, "import")
        assert not (folder / "script").stat().st_mode & 0o111
        assert cli("sync", "review", sid, "--path", "dir")["entries"]["local"]["kind"] == "directory"
        assert cli("sync", "review", sid, "--path", "script")["entries"]["incoming"]["executable"]
        assert (folder / "note").read_bytes() == b"mine"
    for path in ("dir", "note", "script"):
        (folder / path).rename(f.root / ("kept-" + path))
    with f.serve("writer"):
        def edited():
            row, = cli("status", "show")["repositories"]
            return row["backup"].get("sync") == "remote_history" and row["phase"] == "idle"
        until(edited, 60)
        proposal = f.wait_for_review(sid, "approve_remote_history")
        assert proposal["import_required"] and proposal["result_tree"]
        assert proposal["preview_id"] != overlap["preview_id"]
        assert not list(folder.iterdir())
        assert bytes(cli("sync", "review", sid, "--path", "note")["contents"]["result"]) == b"remote"
        assert cli("sync", "decide", sid, "--preview", proposal["preview_id"], "--key", "accept-edited")["accepted"]
        until(lambda: (folder / "script").exists(), 60)
        f.wait_for_rescan(sid, f.tip(bare, "refs/heads/main"))
        assert (folder / "note").read_bytes() == b"remote"
        assert (folder / "script").stat().st_mode & 0o111
        assert (f.root / "kept-dir/file").read_bytes() == b"child"
    print("ok overlap_requires_fresh_import", flush=True)

    # Reusing the first folder's accepted key after a restart must never
    # authorize even a valid preview for a different source.
    second, remote = f.root / "second", f.root / "second.git"
    second.mkdir()
    f.git(f.root, "clone", "--bare", peer, remote)
    remote.chmod(0o700)
    with f.serve("writer"):
        f.wait_for_rescan(sid, f.tip(bare, "refs/heads/main"))
        start = cli("sync", "preview", second, "--primary", f"disk={remote}", "--reviewed-access")
        sid = start["sources"][0]["source_id"]
        reused = f.query("sync", "enable", "--preview", start["preview_id"],
                         "--revision", str(start["revision"]), "--access", "--history",
                         "--key", "allow", kind="error", exit_code=5)
        assert reused["code"] == "key_conflict"
        f.confirm("sync", start, "begin-second")
        token = f.wait_for_review(sid, "approve_remote_history")["preview_id"]
        choose = ["sync", "decide", sid, "--preview", token, "--key"]
        f.query(*choose, "allow", kind="error", exit_code=5)
        assert f.wait_for_review(sid, "approve_remote_history")["preview_id"] == token
        assert not list(second.iterdir())
        assert cli(*choose, "allow-second")["accepted"]
        until(lambda: (second / "note").exists(), 60)
        f.wait_for_rescan(sid, f.tip(remote, "refs/heads/main"))
    (second / "note").write_bytes(b"edited")
    (peer / "note").write_bytes(b"changed")
    f.git(peer, "commit", "-am", "second conflict")
    f.git(peer, "push", remote, "HEAD:refs/heads/main")
    with f.serve("writer"):
        import hashlib
        conflict = f.wait_for_review(sid, "conflict")
        proposal = f.root / "proposal"
        proposal.write_bytes(b"proposed")
        file = f.root / "resolution.json"
        file.write_text(json.dumps([{"path": conflict["paths"][0], "result": {
            "file": {"file": str(proposal), "sha256": hashlib.sha256(proposal.read_bytes()).hexdigest(),
                     "executable": False}}}]))
        history = f.state / ("history-" + sid)
        propose = ["sync", "propose", sid, "--preview", conflict["preview_id"],
                   "--resolutions", file, "--key"]
        assert not f.tip(history, "refs/mesh/proposals")
        f.query(*propose, "allow", kind="error", exit_code=5)
        assert not f.tip(history, "refs/mesh/proposals")
        assert cli(*propose, "second-proposal")["proposed"]
        assert f.tip(history, "refs/mesh/proposals")
    print("ok decision_key_scoped_across_sources", flush=True)


def renewed_destination(f):
    """Expose the committed and pending versions separately, even on renewal."""
    folder, peer, primary, copy = [f.root / n for n in ("drafts", "peer", "base.git", "new.git")]
    folder.mkdir()
    (folder / "note").write_bytes(b"committed")
    for remote in (primary, copy):
        f.git(f.root, "init", "--bare", "-b", "main", remote)
        remote.chmod(0o700)
    cli = f.command
    branch = "refs/heads/main"

    def revise(profile):
        change = cli("destination", "preview", profile, "--local", "--label", profile + " revised")
        f.confirm("destination", change, "revise-" + profile)

    with f.serve("writer"):
        for profile in ("disk", "spare"):
            f.confirm("destination", cli("destination", "preview", profile, "--local"), profile)
        start = cli("sync", "preview", folder, "--primary", f"disk={primary}", "--reviewed-access")
        sid = start["sources"][0]["source_id"]
        f.confirm("sync", start, "begin")
        committed = until(lambda: f.tip(primary, branch), 45)
        f.wait_for_rescan(sid, committed)
        f.confirm("sync", cli("sync", "pause", sid), "pause")
        targets = cli("sync", "rebind", sid, "--primary", f"disk={primary}",
                      "--copy", f"spare={copy}", "--reviewed-access")
        f.confirm("sync", targets, "add-copy")
        revise("disk")

    f.git(f.root, "clone", primary, peer)
    f.git(peer, "config", "user.name", "Peer")
    f.git(peer, "config", "user.email", "peer@example.test")
    (peer / "note").write_bytes(b"remote")
    f.git(peer, "commit", "-am", "change while paused")
    f.git(peer, "push", "origin", "main")
    remote = f.tip(primary, branch)
    (folder / "note").write_bytes(b"pending")
    with f.serve("writer"):
        f.confirm("sync", cli("sync", "resume", sid), "resume")
        history = f.wait_for_review(sid, "approve_remote_history", seconds=60)
        assert history["kind"] == "approve_remote_history"
        assert history["tips"] == [remote] and committed != remote
        assert {e["tip"] for e in history["history"]} == {remote, committed}
        assert set(history["path_sources"][0]) == {"pending", remote, committed}
        token = history["preview_id"]
        for tip, expected in [(committed, b"committed"), (remote, b"remote")]:
            details = cli("sync", "review", sid, "--path", "note", "--preview", token, "--tip", tip)
            assert bytes(details["contents"]["local"]) == b"pending"
            assert bytes(details["contents"]["incoming"]) == expected
        f.query("sync", "review", sid, "--path", "note", "--preview", token,
                "--tip", history["pending_tree"], kind="error", exit_code=5)
        assert cli("sync", "decide", sid, "--preview", token, "--key", "allow-history")["accepted"]
        initial = f.wait_for_review(sid, "conflict", seconds=60)
        assert initial["base"] == committed and initial["incoming"] == remote
        assert not f.tip(copy, branch)
        print("ok review_distinct_committed_pending_and_remote", flush=True)

        edits = f.root / "edits.json"
        edits.write_text(json.dumps([{"path": initial["paths"][0], "result": {
            "write": {"contents": list(b"combined"), "executable": False}}}]))
        assert cli("sync", "propose", sid, "--preview", initial["preview_id"],
                   "--key", "combine", "--resolutions", edits)["proposed"]
        proposed = cli("sync", "review", sid, "--path", "note")
        # A local profile revision rotates the same binding fingerprint used for
        # credential changes, with no external service or secret in the fixture.
        revise("spare")
        renewed = f.wait_for_review(sid, "approve_remote_history", seconds=60)
        assert renewed["preview_id"] != proposed["preview_id"]
        assert renewed["kind"] == "approve_remote_history"
        assert renewed["destinations"][1]["observed_tip"] is None
        assert not renewed["destinations"][1]["creation_approval_required"]
        assert not f.tip(copy, branch) and f.tip(primary, branch) == remote
        assert cli("sync", "decide", sid, "--preview", renewed["preview_id"],
                   "--key", "allow-renewal")["accepted"]
        reopened = f.wait_for_review(sid, "conflict", seconds=60)
        assert reopened["preview_id"] != proposed["preview_id"]
        assert reopened["local"] == initial["local"] and reopened["incoming"] == remote
        assert not reopened.get("queued_tips"), "renewal alone did not advance either destination"
        assert not f.tip(copy, branch) and f.tip(primary, branch) == remote

    with f.serve("writer"):
        current = f.wait_for_review(sid, "conflict", seconds=60)
        assert current["preview_id"] == reopened["preview_id"]
        assert not current.get("queued_tips")
        details = cli("sync", "review", sid, "--preview", current["preview_id"], "--path", "note")
        assert bytes(details["contents"]["proposed"]) == b"combined"
        assert bytes(details["contents"]["local"]) == b"pending"
        assert bytes(details["contents"]["incoming"]) == b"remote"
        f.query("sync", "decide", sid, "--preview", current["preview_id"],
                "--key", "obsolete", "--proposal", proposed["proposal"], kind="error", exit_code=5)
        assert cli("sync", "decide", sid, "--preview", current["preview_id"],
                   "--key", "finish", "--proposal", details["proposal"])["accepted"]
        merged = until(lambda: f.tip(copy, branch), 60)
        f.wait_for_rescan(sid, merged)
        assert f.tip(primary, branch) == merged
        assert f.git(copy, "rev-parse", merged + "^1").decode() == initial["local"]
        assert f.git(copy, "rev-parse", merged + "^2").decode() == remote
        assert f.git(copy, "show", merged + ":note") == (folder / "note").read_bytes() == b"combined"
    print("ok renewed_empty_copy_preserves_conflict", flush=True)


def bidirectional(f):
    """The other writer uses only ordinary Git, including while Mesh is down."""
    notes = f.root / "shared"
    notes.mkdir()
    (notes / "note").write_text("first\n")
    (notes / ".gitignore").write_text("private\n")
    (notes / "private").write_bytes(b"untouched")
    primary, copy = (f.root / name for name in ("left.git", "right.git"))
    for dest in (primary, copy):
        f.git(f.root, "init", "--bare", "-b", "main", dest)
        dest.chmod(0o700)
    cli = f.command
    with f.serve("writer"):
        f.confirm("destination", cli("destination", "preview", "disk", "--local"), "profile")
        preview = cli("sync", "preview", notes, "--primary", f"disk={primary}",
                      "--copy", f"disk={copy}", "--reviewed-access")
        assert any("incoming" in s.lower() for s in preview["effects"])
        source = preview["sources"][0]["source_id"]
        branch = preview["bindings"][0]["device_ref"]
        assert not f.tip(primary, branch)
        f.confirm("sync", preview, "enable")
        def converged():
            left = f.tip(primary, branch)
            return left if left and left == f.tip(copy, branch) else None
        first = until(converged, 40)
    clone = f.root / "other"
    f.git(f.root, "clone", "-b", branch.removeprefix("refs/heads/"), copy, clone)
    f.git(clone, "config", "user.name", "Other")
    f.git(clone, "config", "user.email", "other@example.test")
    (clone / "incoming").write_text("hello\n")
    (clone / "shortcut").symlink_to("./note")
    f.git(clone, "add", "incoming", "shortcut")
    f.git(clone, "commit", "-m", "remote-only edit")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    incoming = f.git(clone, "rev-parse", "HEAD").decode()
    assert first != incoming
    with f.serve("writer"):
        until(lambda: converged() == incoming, 45)
        assert (notes / "incoming").read_text() == "hello\n"
        assert os.readlink(notes / "shortcut") == "./note"
        assert f.git(primary, "show", incoming + ":shortcut") == b"./note"
        assert not (notes / ".git").exists()
        assert (notes / "private").read_bytes() == b"untouched"
        assert f.git(primary, "ls-tree", "--name-only", incoming, "private") == b""
        f.wait_for_rescan(source, incoming)
    with f.serve("writer"):
        f.wait_for_rescan(source, incoming)
        assert converged() == incoming
    print("ok other_clone_bidirectional", flush=True)
    # Review both sides of a file/directory replacement before approval.
    children = {"incoming/draft": b"draft", "incoming/sub/nested": b"nested"}
    for key, replacements in [("expand", children), ("collapse", {"incoming": b"replacement"})]:
        f.git(clone, "rm", "-r", "incoming")
        for name, data in replacements.items():
            (clone / name).parent.mkdir(parents=True, exist_ok=True)
            (clone / name).write_bytes(data)
        f.git(clone, "add", "incoming")
        f.git(clone, "commit", "-m", key)
        f.git(clone, "push", "origin", f"HEAD:{branch}")
        incoming = f.git(clone, "rev-parse", "HEAD").decode()
        with f.serve("writer"):
            review = f.wait_for_review(source, "deletion", seconds=60)
            paths = {p["utf8"]["path"] for p in review["paths"]}
            assert paths == {"incoming", *children}, paths
            token = review["preview_id"]
            for name, data in replacements.items():
                detail = cli("sync", "review", source, "--preview", token, "--path", name)
                assert bytes(detail["contents"]["incoming"]) == data
            assert (notes / "incoming").is_file() == (key == "expand")
            assert cli("sync", "decide", source, "--preview", token, "--key", key)["accepted"]
            until(lambda: converged() == incoming, 60)
            f.wait_for_rescan(source, incoming)
            for name, data in replacements.items():
                assert (notes / name).read_bytes() == data
    print("ok replacement_review", flush=True)
    # A clean fast-forward deletion needs explicit approval, even after restart.
    f.git(clone, "rm", "incoming", "shortcut")
    f.git(clone, "commit", "-m", "remote deletion")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    deleted = f.git(clone, "rev-parse", "HEAD").decode()

    with f.serve("writer"):
        proposed = f.wait_for_review(source, "deletion")
        def status_pending():
            row, = cli("status", "show")["repositories"]
            return row["backup"].get("sync") == "deletion" and row["state"] == "blocked"
        until(status_pending)
        assert (notes / "incoming").exists() and f.tip(primary, branch) == incoming
        refusal = ["sync", "decide", source, "--preview", proposed["preview_id"],
                   "--key", "declined", "--decline"]
        assert not cli(*refusal)["accepted"]
    with f.serve("writer"):
        declined = f.wait_for_review(source, "deletion", declined=True)
        assert not cli(*refusal)["accepted"]
        assert declined["declined"] and (notes / "incoming").exists()
        assert os.readlink(notes / "shortcut") == "./note"
        decision = ["sync", "decide", source, "--preview", declined["preview_id"],
                    "--key", "delete-file"]
        assert cli(*decision)["accepted"]
        until(lambda: converged() == deleted, 45)
        f.wait_for_rescan(source, deleted)
        assert not (notes / "incoming").exists()
        assert not os.path.lexists(notes / "shortcut")
        assert (notes / "note").read_text() == "first\n"
        assert cli(*decision)["accepted"]
    # Both sides edit the same file while the daemon is stopped.
    (notes / "note").write_text("mine\n")
    (clone / "note").write_text("theirs\n")
    f.git(clone, "commit", "-am", "concurrent edit")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    remote = f.git(clone, "rev-parse", "HEAD").decode()
    with f.serve("writer"):
        conflict = f.wait_for_review(source, "conflict")
        sides = cli("sync", "review", source, "--path", "note")["contents"]
        assert bytes(sides["base"]) == b"first\n"
        assert bytes(sides["local"]) == b"mine\n"
        assert bytes(sides["incoming"]) == b"theirs\n"
        assert (notes / "note").read_text() == "mine\n"
        assert f.tip(primary, branch) == deleted
    with f.serve("writer"):
        resumed = f.wait_for_review(source, "conflict")
        assert resumed["preview_id"] == conflict["preview_id"]
        file = f.root / "resolutions.json"
        import hashlib
        proposal = f.root / "combined"
        proposal.write_bytes(b"combined\n" + b"\0" * 300000)
        file.write_text(json.dumps([{"path": resumed["paths"][0], "result": {
            "file": {"file": str(proposal), "sha256": hashlib.sha256(proposal.read_bytes()).hexdigest(),
                     "executable": False}}}]))
        propose = ["sync", "propose", source, "--preview", resumed["preview_id"],
                   "--key", "propose-result", "--resolutions", file]
        assert cli(*propose)["proposed"]
        proposed = cli("sync", "review", source, "--path", "note")
        assert bytes(proposed["contents"]["proposed"]) == proposal.read_bytes()[:65536]
        assert proposed["preview_id"] != resumed["preview_id"]
        # Replacing a proposal invalidates continuation reads of the old version.
        proposal.write_bytes(b"edited\n" + b"\x01" * 300000)
        edit = json.loads(file.read_text())
        edit[0]["result"]["file"]["sha256"] = hashlib.sha256(proposal.read_bytes()).hexdigest()
        file.write_text(json.dumps(edit))
        propose[4], propose[6] = proposed["preview_id"], "replace-proposal"
        updated = cli(*propose)
        assert cli(*propose) == updated
        assert updated["preview_id"] != proposed["preview_id"]
        f.query("sync", "review", source, "--path", "note", "--preview", proposed["preview_id"],
                "--byte-offset", "65536", kind="error", exit_code=5)
        fresh = cli("sync", "review", source, "--path", "note", "--preview", updated["preview_id"],
                    "--byte-offset", "65536")
        assert bytes(fresh["contents"]["proposed"]) == proposal.read_bytes()[65536:131072]
        assert (notes / "note").read_text() == "mine\n"
        # Replacing a file with identical bytes still invalidates consent.
    replacement = f.root / "replacement"
    replacement.write_text("mine\n")
    replacement.replace(notes / "note")
    record_path = f.state / ("sync-" + source + ".json")
    prior = record_path.read_bytes()
    with f.serve("writer"):
        until(lambda: record_path.read_bytes() != prior, 45)
        previous = resumed
        resumed = f.wait_for_review(source, "conflict")
        assert resumed["preview_id"] != previous["preview_id"]
        stale = cli("sync", "review", source, "--path", "note")
        assert bytes(stale["stale_proposal"]["contents"]) == proposal.read_bytes()[:65536]
        assert "proposal" not in stale
        saved = cli("sync", "review", source, "--archived")["archives"][0]
        read = cli("sync", "review", source, "--archived", "--preview", saved["version"],
                   "--path", "note", "--byte-offset", "65536")
        assert bytes(read["contents"]) == proposal.read_bytes()[65536:131072]
        assert read["incoming"] == remote
        propose[4] = resumed["preview_id"]
        propose[6] = "new-proposal"
        assert cli(*propose)["proposed"]
        proposed = cli("sync", "review", source, "--path", "note")
        answer = ["sync", "decide", source, "--preview", proposed["preview_id"],
                  "--key", "manual-result", "--proposal", proposed["proposal"]]
        assert cli(*answer)["accepted"]
        merged = until(converged, 45)
        f.wait_for_rescan(source, merged)
        assert f.git(primary, "rev-parse", merged + "^2").decode() == remote
        assert f.git(primary, "rev-parse", merged + "^1").decode() == resumed["local"]
        assert f.git(primary, "show", merged + ":note") == proposal.read_bytes()
        assert (notes / "note").read_bytes() == proposal.read_bytes()
        assert cli(*answer)["accepted"] and converged() == merged
    print("ok deletion_and_conflict_recovery", flush=True)

    # A descendant that happens to agree with the local bytes cannot erase
    # the original conflict or silently accept the proposed resolution.
    f.git(clone, "pull", "--ff-only", "origin", branch)
    (notes / "note").write_bytes(b"same")
    (clone / "note").write_bytes(b"different")
    f.git(clone, "commit", "-am", "second conflict")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    disputed = f.git(clone, "rev-parse", "HEAD").decode()
    with f.serve("writer"):
        original = f.wait_for_review(source, "conflict")
        assert original["incoming"] == disputed
        extra = f.root / "replacement.git"
        f.git(f.root, "init", "--bare", "-b", "main", extra)
        extra.chmod(0o700)
        for previous in ([], ["--copy", f"disk={copy}"]):
            error = f.query("sync", "rebind", source, "--primary", f"disk={primary}", *previous,
                            "--copy", f"disk={extra}", "--reviewed-access", kind="error", exit_code=5)
            assert error["code"] == "conflict", error
        file.write_text(json.dumps([{"path": original["paths"][0], "result": {
            "write": {"contents": list(b"same"), "executable": False}}}]))
        assert cli("sync", "propose", source, "--preview", original["preview_id"],
                   "--key", "keep-local-proposal", "--resolutions", file)["proposed"]
        assert f.tip(primary, branch) == merged and f.tip(copy, branch) == disputed
    (clone / "note").write_bytes(b"same")
    f.git(clone, "commit", "-am", "later change agrees with local edit")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    descendant = f.git(clone, "rev-parse", "HEAD").decode()
    prior = record_path.read_bytes()
    with f.serve("writer"):
        def refreshed_conflict():
            # The socket is available before the startup fetch releases its lease.
            assert f.tip(primary, branch) == merged, "unresolved conflict was published"
            assert f.tip(copy, branch) == descendant
            if (f.state / "runner.lock").exists() or record_path.read_bytes() == prior:
                return None
            data = cli("sync", "review", source)
            if (data.get("kind") == "conflict" and descendant in data.get("queued_tips", [])
                    and data["preview_id"] != original["preview_id"]):
                return data

        queued = until(refreshed_conflict, 45)
        assert queued["incoming"] == disputed and queued["local"] == original["local"]
        refreshed = cli("sync", "review", source, "--preview", queued["preview_id"],
                        "--path", "note")
        assert bytes(refreshed["contents"]["incoming"]) == b"different"
        assert bytes(refreshed["contents"]["local"]) == b"same"
        assert bytes(refreshed["contents"]["proposed"]) == b"same"
        assert cli("sync", "decide", source, "--preview", queued["preview_id"],
                   "--key", "confirm-queued", "--proposal", refreshed["proposal"])["accepted"]
        resolved = until(converged, 60)
        f.wait_for_rescan(source, resolved)
        for dest in (primary, copy):
            assert f.git(dest, "rev-parse", resolved + "^1^1").decode() == original["local"]
            assert f.git(dest, "rev-parse", resolved + "^1^2").decode() == disputed
            assert f.git(dest, "rev-parse", resolved + "^2").decode() == descendant
            assert f.git(dest, "show", resolved + ":note") == b"same"
        assert (notes / "note").read_bytes() == b"same"
    print("ok conflict_retained_across_descendant", flush=True)

    # Simulate a merged PR on the secondary while the local folder also changes.
    f.git(clone, "pull", "--ff-only", "origin", branch)
    f.git(clone, "checkout", "-b", "topic")
    (clone / "from-topic").write_bytes(b"merged remotely")
    f.git(clone, "add", "from-topic")
    f.git(clone, "commit", "-m", "topic edit")
    topic = f.git(clone, "rev-parse", "HEAD").decode()
    f.git(clone, "checkout", "main")
    f.git(clone, "merge", "--no-ff", "-m", "merge topic into main", "topic")
    pr = f.git(clone, "rev-parse", "HEAD").decode()
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    (notes / "offline-edit").write_bytes(b"edited locally")
    assert f.tip(primary, branch) == resolved and f.tip(copy, branch) == pr
    with f.serve("writer"):
        combined = until(converged, 60)
        f.wait_for_rescan(source, combined)
        for dest in (primary, copy):
            assert f.git(dest, "rev-parse", combined + "^1^1").decode() == resolved
            assert f.git(dest, "rev-parse", combined + "^2").decode() == pr
            assert f.git(dest, "rev-parse", pr + "^1").decode() == resolved
            assert f.git(dest, "rev-parse", pr + "^2").decode() == topic
            assert f.git(dest, "show", combined + "^1:offline-edit") == b"edited locally"
            assert f.git(dest, "show", combined + ":offline-edit") == b"edited locally"
            assert f.git(dest, "show", combined + ":from-topic") == b"merged remotely"
        assert (notes / "offline-edit").read_bytes() == b"edited locally"
        assert (notes / "from-topic").read_bytes() == b"merged remotely"
        assert (notes / "private").read_bytes() == b"untouched"
    print("ok secondary_merged_pr_and_offline_edit", flush=True)

    # A populated branch is inspected before initial materialization.
    large = b"right\x00" * 25000
    f.git(clone, "pull", "--ff-only", "origin", branch)
    (clone / "large").write_bytes(large)
    for i in range(260):
        (clone / f"part-{i:03d}").write_text("data")
    f.git(clone, "add", ".")
    f.git(clone, "commit", "-m", "shared files")
    # The enrollment preview pages through the current tree. The later
    # history review must also disclose paths removed before enrollment.
    f.git(clone, "rm", "--", "part-000")
    f.git(clone, "commit", "-m", "remove old files")
    f.git(clone, "push", "origin", f"HEAD:{branch}")
    # Separate registry for another device. Do not reuse the writer's ownership.
    newroot = f.root / "subscriber"
    newroot.mkdir(mode=0o700)
    reader = BackupFixture(newroot, f.cli, f.daemon[0], f.legacy[0])
    other = newroot / "plain"
    other.mkdir()
    with reader.serve("writer"):
        cmd = reader.command
        reader.confirm("destination", cmd("destination", "preview", "disk", "--local"), "disk")
        empty = f.root / "empty.git"
        f.git(f.root, "init", "--bare", "-b", "main", empty)
        empty.chmod(0o700)
        start = cmd("sync", "preview", other, "--primary", f"disk={empty}",
                    "--copy", f"disk={copy}", "--reviewed-access")
        # The connected preview discloses every incoming file before the
        # source is registered. Applying history has a separate review below.
        expected = f.tip(copy, branch)
        assert any(expected in line and branch in line for line in start["effects"])
        paths = []
        cursor = []
        while True:
            details = cmd("sync", "details", "--preview", start["preview_id"], *cursor)
            for entry in details["entries"]:
                if "add" in entry["reason"] and branch in entry["reason"]:
                    paths.append(entry["path"]["utf8"]["path"])
            page_cursor = details.get("next")
            if not page_cursor:
                break
            cursor = ["--revision", str(page_cursor["revision"]), "--offset", str(page_cursor["offset"])]
        assert "large" in paths and "part-000" not in paths
        assert {f"part-{i:03d}" for i in range(1, 260)} <= set(paths)
        assert not list(other.iterdir()) and not f.tip(empty, branch)
        # Move the branch after preview. Re-open enrollment on the new tip.
        # The files gone from that tip still need history approval.
        f.git(clone, "rm", "--", "part-*")
        f.git(clone, "commit", "-m", "retire remaining parts")
        f.git(clone, "push", "origin", f"HEAD:{branch}")
        refreshed = cmd("sync", "preview", other, "--primary", f"disk={empty}",
                        "--copy", f"disk={copy}", "--reviewed-access")
        assert expected != f.tip(copy, branch)
        assert any(f.tip(copy, branch) in line for line in refreshed["effects"])
        start = refreshed
        reader.confirm("sync", start, "enroll")
        sid = start["sources"][0]["source_id"]
        page = reader.wait_for_review(sid, "approve_remote_history", seconds=60)
        assert not list(other.iterdir()) and page["history"][0]["paths"] > len(paths)
        token = page["preview_id"]
        first_binding, second_binding = page["destinations"]
        assert first_binding["branch"] == second_binding["branch"] == branch
        assert first_binding["observed_tip"] is None
        assert second_binding["observed_tip"] == f.tip(copy, branch)
        assert page["next_offset"] == 256
        reader.query("sync", "decide", sid, "--key", "early", "--preview", token,
                     kind="error", exit_code=5)
        last = cmd("sync", "review", sid, "--preview", token, "--offset", "256")
        assert "next_offset" not in last and last["total"] == page["total"]
        part = cmd("sync", "review", sid, "--preview", token, "--path", "large")
        assert bytes(part["contents"]["incoming"]) == large[:65536]
        end = cmd("sync", "review", sid, "--preview", token, "--path", "large",
                  "--byte-offset", str(part["next_byte_offset"]))
        assert bytes(end["contents"]["incoming"]) == large[65536:131072]
        assert cmd("sync", "decide", sid, "--key", "adopt", "--preview", token)["accepted"]
        until(lambda: (other / "large").exists(), 90)
        reader.wait_for_rescan(sid, f.tip(copy, branch))
        assert f.tip(empty, branch) == f.tip(copy, branch)
        assert (other / "large").read_bytes() == large
    print("ok populated_branch_review", flush=True)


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
    for case in [creation, interruptions, exercise, unborn, bidirectional, overlapping_import, renewed_destination]:
        with tempfile.TemporaryDirectory(dir=Path("/tmp").resolve()) as tmp:
            case(BackupFixture(Path(tmp), *paths))
