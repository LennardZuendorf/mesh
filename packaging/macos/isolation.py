"""Assemble the explicitly pinned native dependencies for the isolation package."""

import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[2]
PACKAGING = Path(__file__).resolve().parent
TOOLS = {"curl", "git", "git-remote-https", "ssh", "ssh-keygen", "gh"}
SIBLINGS = {"mesh", "meshed", "meshed-daemon", "mesh-identity"}
WORKER_PEERS = {"meshed-daemon": "daemon-cdhash", "mesh-identity": "identity-cdhash"}
TRANSFER_ID = "com.meshed.transfer"


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def locked_file(base, spec):
    if set(spec) != {"path", "sha256"} or not re.fullmatch(r"[a-f0-9]{64}", spec["sha256"]):
        raise SystemExit("Invalid isolation dependency file pin")
    path = (base / spec["path"]).resolve(strict=True)
    if not path.is_file() or digest(path) != spec["sha256"]:
        raise SystemExit(f"Isolation dependency checksum mismatch for {path.name}")
    return path


def load_lock(path):
    lock = json.loads(path.read_text())
    if set(lock) != {"version", "files"} or lock["version"] != 1:
        raise SystemExit("Unsupported isolation dependency lock")
    files = lock["files"]
    if not TOOLS <= set(files):
        raise SystemExit("Isolation dependency lock is missing a required tool")
    result = {}
    for name, metadata in files.items():
        if name not in TOOLS and not re.fullmatch(r"lib[A-Za-z0-9_.-]+\.dylib", name):
            raise SystemExit("Invalid isolation dependency name")
        if set(metadata) != {"binary", "license", "origin", "version", "updateOwner"}:
            raise SystemExit("Incomplete isolation dependency metadata")
        if not metadata["origin"].startswith("https://") or not all(
            isinstance(metadata[key], str) and metadata[key].strip()
            for key in ("origin", "version", "updateOwner")
        ):
            raise SystemExit("Invalid isolation dependency metadata")
        result[name] = (
            metadata, locked_file(path.parent, metadata["binary"]),
            locked_file(path.parent, metadata["license"]),
        )
    return result


def mach_dependencies(path, run):
    output = run("otool", "-L", path, check=True, text=True, capture_output=True).stdout
    names = [line.strip().split(" (", 1)[0] for line in output.splitlines()[1:] if line.strip()]
    return names[1:] if path.suffix == ".dylib" else names


def sign(path, identity, run, identifier=None, entitlements=None):
    command = ["/usr/bin/codesign", "--force", "--sign", identity]
    command.extend(("--timestamp=none",) if identity == "-" else ("--options", "runtime", "--timestamp"))
    if identifier:
        command.extend(("--identifier", identifier))
    if entitlements:
        command.extend(("--entitlements", entitlements))
    run(*command, path, check=True)


def seal_tools(directory, lock, role, identity, run):
    directory.mkdir(parents=True)
    for name, (_, source, _) in lock.items():
        dest = directory / name
        shutil.copyfile(source, dest)
        dest.chmod(0o755)
        run("lipo", dest, "-verify_arch", "arm64", check=True)
    for name in sorted(lock):
        dest = directory / name
        for dependency in mach_dependencies(dest, run):
            if dependency.startswith(("/usr/lib/", "/System/Library/")):
                continue
            lib = Path(dependency).name
            if lib not in lock or not lib.endswith(".dylib"):
                raise SystemExit(f"Unpinned dynamic dependency {lib} of {name}")
            run("install_name_tool", "-change", dependency, f"@loader_path/{lib}", dest, check=True)
        if dest.suffix == ".dylib":
            run("install_name_tool", "-id", f"@loader_path/{name}", dest, check=True)
        sign(dest, identity, run, f"com.meshed.{role}.{name}",
             PACKAGING / "inherit.entitlements" if role == "transfer" and name in TOOLS else None)


def code_directory_hash(path, run):
    output = run("/usr/bin/codesign", "-d", "--verbose=4", "--arch", "arm64", path,
                 check=True, text=True, capture_output=True).stderr
    match = re.search(r"^CDHash=([a-f0-9]{40})$", output, re.MULTILINE)
    if not match:
        raise SystemExit("Cannot pin the signed worker peer code directory")
    return match[1]


def skill_manifest(skill, version):
    return {"schema": 1, "version": version, "sha256": digest(skill)}


def assemble_skill(contents, version):
    output = contents / "Resources/skills/mesh"
    output.mkdir(parents=True)
    skill = output / "SKILL.md"
    shutil.copyfile(ROOT / "skills/mesh/SKILL.md", skill)
    shutil.copyfile(ROOT / "docs/operators/agents.md", output / "agents.md")
    (output / "manifest.json").write_text(json.dumps(skill_manifest(skill, version)) + "\n")


def check_skill(contents, version):
    root = contents / "Resources/skills/mesh"
    skill = root / "SKILL.md"
    manifest = root / "manifest.json"
    guide = root / "agents.md"
    if (skill.is_symlink() or manifest.is_symlink() or guide.is_symlink()
            or digest(guide) != digest(ROOT / "docs/operators/agents.md")
            or json.loads(manifest.read_text()) != skill_manifest(skill, version)
            or digest(skill) != digest(ROOT / "skills/mesh/SKILL.md")):
        raise SystemExit("Incorrect packaged Mesh skill")


def assemble_grant(app, version, identity, run, daemon_pin=None, bundle_id="com.meshed.grant"):
    contents = app / "Contents"
    executable = contents / "MacOS/mesh-grant"
    executable.parent.mkdir(parents=True)
    (contents / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": bundle_id,
        "CFBundleName": "MeshGrant",
        "CFBundleExecutable": executable.name,
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": version,
        "CFBundleShortVersionString": version,
        "LSUIElement": True,
    }))
    if daemon_pin is not None:
        resources = contents / "Resources"
        resources.mkdir()
        (resources / "daemon-cdhash").write_text(daemon_pin + "\n")
    obj = app.parent / "mesh-grant.o"
    run("clang", "-Wall", "-Wextra", "-Werror", "-c", PACKAGING / "grant.c",
        "-o", obj, check=True)
    try:
        run("swiftc", "-parse-as-library", "-warnings-as-errors", "-import-objc-header",
            PACKAGING / "grant.h", PACKAGING / "grant.swift", obj, "-o", executable, check=True)
    finally:
        obj.unlink()
    sign(app, identity, run, entitlements=PACKAGING / "grant.entitlements")
    return executable


def assemble(contents, version, binaries, lock_path, identity, run):
    assemble_skill(contents, version)
    if set(binaries) != SIBLINGS | {"mesh-transfer", "mesh-pre-push"}:
        raise SystemExit("Incorrect isolation package binary inventory")
    lock = load_lock(lock_path)
    for name in sorted(SIBLINGS):
        dest = contents / "MacOS" / name
        shutil.copy(binaries[name], dest)
        sign(dest, identity, run, f"com.meshed.{name}")
    outer = contents / "Helpers/MeshTools"
    inner_app = contents / "Helpers/MeshTransfer.app"
    inner = inner_app / "Contents"
    inner_tools = inner / "Helpers/MeshTools"
    seal_tools(outer, lock, "local", identity, run)
    seal_tools(inner_tools, lock, "transfer", identity, run)
    guard = inner_tools / "pre-push"
    shutil.copy(binaries["mesh-pre-push"], guard)
    sign(guard, identity, run, "com.meshed.transfer.pre-push", PACKAGING / "inherit.entitlements")
    worker = inner / "MacOS/mesh-transfer"
    worker.parent.mkdir()
    shutil.copy(binaries["mesh-transfer"], worker)
    (inner / "Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": TRANSFER_ID,
        "CFBundleName": "MeshTransfer",
        "CFBundleExecutable": worker.name,
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": version,
        "CFBundleShortVersionString": version,
        "LSBackgroundOnly": True,
    }))
    resources = inner / "Resources"
    resources.mkdir()
    for executable, pin in WORKER_PEERS.items():
        (resources / pin).write_text(
            code_directory_hash(contents / "MacOS" / executable, run) + "\n")
    sign(inner_app, identity, run, entitlements=PACKAGING / "transfer.entitlements")
    grant = assemble_grant(
        contents / "Helpers/MeshGrant.app", version, identity, run,
        daemon_pin=code_directory_hash(contents / "MacOS/meshed-daemon", run),
    )
    notices = contents / "Resources/ToolLicenses"
    notices.mkdir()
    records = {}
    for name, (entry, _, license_source) in sorted(lock.items()):
        shutil.copyfile(license_source, notices / f"{name}.txt")
        records[name] = {
            "origin": entry["origin"],
            "version": entry["version"],
            "updateOwner": entry["updateOwner"],
            "sourceSha256": entry["binary"]["sha256"],
            "licenseSha256": entry["license"]["sha256"],
            "localSha256": digest(outer / name),
            "transferSha256": digest(inner_tools / name),
        }
    plist = contents / "Resources/mesh-tools.plist"
    plist.write_bytes(plistlib.dumps({
        "manifestVersion": 1,
        "appVersion": version,
        "daemonVersion": version,
        "workerVersion": version,
        "product": {name: digest(contents / "MacOS" / name) for name in sorted(SIBLINGS)},
        "worker": digest(worker),
        "grant": digest(grant),
        "pushGuard": digest(guard),
        "thirdParty": records,
    }))


def check_signed_executable(path, sha, run):
    if (path.is_symlink() or not path.is_file() or not os.access(path, os.X_OK)
            or digest(path) != sha):
        raise SystemExit(f"Invalid signed package executable {path.name}")
    run("/usr/bin/codesign", "--verify", "--strict", path, check=True)


def check(app, version, run):
    contents = app / "Contents"
    check_skill(contents, version)
    manifest = plistlib.loads((contents / "Resources/mesh-tools.plist").read_bytes())
    if (manifest["manifestVersion"] != 1
            or any(manifest[k] != version for k in ("appVersion", "daemonVersion", "workerVersion"))
            or set(manifest["product"]) != SIBLINGS or not TOOLS <= set(manifest["thirdParty"])):
        raise SystemExit("Invalid isolation package inventory")
    tools = contents / "Helpers/MeshTools"
    worker = contents / "Helpers/MeshTransfer.app/Contents/MacOS/mesh-transfer"
    transfer = worker.parent.parent / "Helpers/MeshTools"
    grant = contents / "Helpers/MeshGrant.app/Contents/MacOS/mesh-grant"
    paths = {
        worker: manifest["worker"],
        grant: manifest["grant"],
        transfer / "pre-push": manifest["pushGuard"],
    }
    paths.update({contents / "MacOS" / name: sha for name, sha in manifest["product"].items()})
    for name, entry in manifest["thirdParty"].items():
        paths[tools / name] = entry["localSha256"]
        paths[transfer / name] = entry["transferSha256"]
        if digest(contents / "Resources/ToolLicenses" / f"{name}.txt") != entry["licenseSha256"]:
            raise SystemExit("Incorrect packaged license digest")
    for path, sha in paths.items():
        check_signed_executable(path, sha, run)
    for executable, pin in WORKER_PEERS.items():
        parent_pin = worker.parent.parent / "Resources" / pin
        expected = code_directory_hash(contents / "MacOS" / executable, run) + "\n"
        if parent_pin.read_text() != expected:
            raise SystemExit(f"Incorrect worker peer pin for {executable}")
    daemon_pin = code_directory_hash(contents / "MacOS/meshed-daemon", run)
    if (grant.parent.parent / "Resources/daemon-cdhash").read_text().strip() != daemon_pin:
        raise SystemExit("Incorrect grant peer pin")
    for path, expected in (
        (worker, "transfer.entitlements"),
        (grant, "grant.entitlements"),
        *( (transfer / name, "inherit.entitlements") for name in sorted(TOOLS | {"pre-push"}) ),
    ):
        result = run("/usr/bin/codesign", "-d", "--xml", "--entitlements", "-", path,
                     check=True, capture_output=True)
        if plistlib.loads(result.stdout) != plistlib.loads((PACKAGING / expected).read_bytes()):
            raise SystemExit(f"Unexpected isolation entitlements for {path.name}")
    for name in sorted(SIBLINGS):
        process = run(contents / "MacOS" / name, "--version", cwd=app.parent, env={},
                      check=True, text=True, capture_output=True, timeout=15)
        if process.stdout.strip() != f"{name} {version}":
            raise SystemExit(f"Incorrect packaged version for {name}")
    for name, arguments in (("curl", ["--version"]), ("git", ["--version"]),
                            ("ssh", ["-V"]), ("gh", ["--version"])):
        process = run(tools / name, *arguments, cwd=app.parent, env={},
                      check=True, text=True, capture_output=True, timeout=15)
        if manifest["thirdParty"][name]["version"] not in (process.stdout + process.stderr):
            raise SystemExit(f"Incorrect bundled version for {name}")
