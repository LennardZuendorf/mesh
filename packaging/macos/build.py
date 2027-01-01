"""Build and smoke-test an ad hoc signed Mesh preview on Apple Silicon."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile

import isolation

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "crates/meshed-menu-bar"
BINARY = "meshed-menu-bar"
SCHEDULED_VERSION = "0.2.2-beta.5"


def run(*args, cwd=ROOT, **kwargs):
    kwargs.setdefault("check", True)
    return subprocess.run(args, cwd=cwd, **kwargs)


def assemble(app, binary, version, cli=None, isolated=None):
    config = json.loads((CRATE / "tauri.conf.json").read_text())
    info = plistlib.loads((CRATE / "Info.plist").read_bytes())
    icon = CRATE / next(i for i in config["bundle"]["icon"] if i.endswith(".icns"))
    info.update(
        CFBundleExecutable=BINARY,
        CFBundleName=config["productName"],
        CFBundleIdentifier=config["identifier"],
        CFBundlePackageType="APPL",
        CFBundleShortVersionString=version,
        CFBundleVersion=version,
        CFBundleIconFile=icon.name,
        NSHighResolutionCapable=True,
    )
    contents = app / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    if cli is not None:
        numeric = SCHEDULED_VERSION.split("-")[0]
        info.update(CFBundleShortVersionString=numeric, CFBundleVersion=numeric,
                    MeshPackageVersion=SCHEDULED_VERSION, MeshSourceVersion=version)
        private_cli = contents / "MacOS/meshed"
        shutil.copy(cli, private_cli)
        run("codesign", "--force", "--sign", "-", "--timestamp=none", private_cli)
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    shutil.copy(binary, contents / "MacOS" / BINARY)
    shutil.copy(icon, contents / "Resources" / icon.name)
    if isolated:
        binaries, lock, identity = isolated
        isolation.assemble(contents, version, binaries, lock, identity, run)
        isolation.sign(app, identity, run)
    else:
        run("codesign", "--force", "--sign", "-", "--timestamp=none", app)


def check(app, version, scratch, scheduled=False):
    run("codesign", "--verify", "--deep", "--strict", app)
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    numeric = SCHEDULED_VERSION.split("-")[0] if scheduled else version
    if (info["LSUIElement"] is not True or info["CFBundleIdentifier"] != "com.meshed.status"
            or info["CFBundleVersion"] != numeric or info["CFBundleShortVersionString"] != numeric
            or info["CFBundleExecutable"] != BINARY):
        raise SystemExit("Incorrect accessory metadata")
    icon = contents / "Resources" / info["CFBundleIconFile"]
    if icon.read_bytes() != (CRATE / "icons/Mesh.icns").read_bytes():
        raise SystemExit("Unexpected app icon")
    run("iconutil", "-c", "iconset", icon, "-o", scratch / "Mesh.iconset")
    # No AppKit startup, GUI automation, user runtime, or daemon connection.
    executable = contents / "MacOS" / BINARY
    run("lipo", executable, "-verify_arch", platform.machine())
    result = run(executable, "--check-assets", timeout=15, cwd=scratch,
                 env={"HOME": str(scratch)}, text=True, stdout=subprocess.PIPE)
    if result.stdout.strip() != f"Mesh {version}":
        raise SystemExit("Source version does not match the embedded app")
    if scheduled:
        if info["MeshPackageVersion"] != SCHEDULED_VERSION or info["MeshSourceVersion"] != version:
            raise SystemExit("Incorrect beta package metadata")
        check_scheduled(executable, scratch)
        cli = contents / "MacOS/meshed"
        run("codesign", "--verify", "--strict", cli)
        run("lipo", cli, "-verify_arch", platform.machine())
        result = run(cli, "--version", timeout=15, cwd=scratch, env={"HOME": str(scratch)},
                     text=True, stdout=subprocess.PIPE)
        if result.stdout.strip() != f"meshed {version}":
            raise SystemExit("Embedded CLI version does not match the app")


def check_scheduled(executable, scratch):
    # The preview and scheduled builds share assets. Check the actual reader.
    home = scratch.resolve() / "fixture"
    config = home / ".config/repo-sync/repos.json"
    logs = home / "Library/Logs/repo-sync"
    config.parent.mkdir(parents=True)
    logs.mkdir(parents=True)
    ids = ("first", "second")
    config.write_text(json.dumps({"version": 1, "repos": [
        {"id": key, "path": str(home / key), "branch": "main", "commitMessage": "chore: sync",
         "remotes": [{"name": name, "url": str(home / name)} for name in ("origin", "mirror")]}
        for key in ids]}))
    os.utime(config, (1, 1))
    writer = home / ".local/share/repo-sync/meshed"
    writer.parent.mkdir(parents=True)
    shutil.copy(executable.with_name("meshed"), writer)
    job = home / "Library/LaunchAgents/com.lennarddib.repo-sync.plist"
    job.parent.mkdir(parents=True)
    rendered = run(writer, "--config", config, "--state-dir", home / ".local/state/repo-sync",
                   "--log-dir", logs, "--render-launch-agent", env={"HOME": str(home)},
                   timeout=15, stdout=subprocess.PIPE)
    job.write_bytes(rendered.stdout)
    os.utime(job, (1, 1))
    stamp = datetime.now(timezone.utc).isoformat()
    for suffix, expected in (("", "Unverified"), (" verified", "Synchronized")):
        with (logs / "scheduler.log").open("a") as out:
            for key in ids:
                lines = [f"{stamp} {key}: {remote}{action} OK {'a' * 40}{ending}\n"
                         for action, ending in ((" fetch", ""), ("", suffix))
                         for remote in ("origin", "mirror")]
                out.writelines(lines)
                out.writelines(lines)
        result = run(executable, "--scheduled-status", cwd=home,
                     env={"HOME": str(home), "MESH_MENU_BAR_PREVIEW_RUNTIME": "invalid-relative"},
                     timeout=15, text=True, stdout=subprocess.PIPE)
        status = json.loads(result.stdout)
        if (not status["scheduled"] or status["aggregate"] != expected
                or [r["name"] for r in status["repositories"]] != ["First", "Second"]):
            raise SystemExit(f"Expected both scheduled reports to be {expected}")
    rejected = subprocess.run([executable, "--runtime", str(home)], cwd=home, env={"HOME": str(home)},
                              timeout=15, text=True, capture_output=True)
    if rejected.returncode == 0 or "--scheduled-status" not in rejected.stderr:
        raise SystemExit("Scheduled app accepted daemon preview arguments")


def build_binary(package, name, *options):
    # Use Cargo's reported artifact even with a configured build target.
    build = run("cargo", "build", "--release", "--locked", "-p", package, "--bin", name,
                *options, "--message-format=json-render-diagnostics", stdout=subprocess.PIPE)
    messages = (json.loads(line) for line in build.stdout.splitlines())
    binary, = (m["executable"] for m in messages
               if m["reason"] == "compiler-artifact" and m["executable"])
    return binary


def scheduled_dmg(stage, target, binary, version):
    triple = "aarch64-apple-darwin"
    volume = stage / "volume"
    app = volume / "Mesh.app"
    assemble(app, binary, version, cli=build_binary("meshed-cli", "meshed"))
    check(app, version, stage, scheduled=True)
    (volume / "Applications").symlink_to("/Applications")
    image = stage / f"Mesh-{SCHEDULED_VERSION}-{triple}.dmg"
    run("hdiutil", "create", "-volname", "Mesh", "-srcfolder", volume,
        "-format", "UDZO", "-fs", "HFS+", image)
    run("hdiutil", "verify", image)
    digest = hashlib.sha256(image.read_bytes()).hexdigest()
    checksum = image.with_suffix(".dmg.sha256")
    checksum.write_text(f"{digest}  {image.name}\n")
    output = image.replace(target / image.name)
    checksum.replace(target / checksum.name)
    run(sys.executable, ROOT / "packaging/homebrew/render_cask.py",
        target, target, SCHEDULED_VERSION, "--local", triple)
    print(output)
    print(target / checksum.name)
    print(target / "Casks/mesh-app.rb")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scheduled", action="store_true",
                        help="Package the scheduled-log reader as a local beta DMG and cask")
    parser.add_argument("--isolation-tools", type=Path, metavar="LOCK",
                        help="Package native isolation tools from an explicitly pinned dependency lock")
    parser.add_argument("--sign-identity", metavar="IDENTITY",
                        help="Developer ID Application identity, or '-' for a disposable ad hoc build")
    parser.add_argument("--notary-profile", metavar="PROFILE",
                        help="Notarize and staple the signed isolation package using this Keychain profile")
    args = parser.parse_args()
    if args.isolation_tools and (args.scheduled or not args.sign_identity):
        parser.error("--isolation-tools requires --sign-identity and a daemon build")
    if (args.sign_identity or args.notary_profile) and not args.isolation_tools:
        parser.error("isolation signing options require --isolation-tools")
    if args.notary_profile and args.sign_identity == "-":
        parser.error("notarization requires a Developer ID signing identity")
    if sys.platform != "darwin" or platform.machine() != "arm64":
        raise SystemExit("Mesh.app requires a native Apple Silicon macOS build host")
    run("npm", "ci", "--ignore-scripts", cwd=CRATE / "ui")
    run("npm", "run", "build", cwd=CRATE / "ui")
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--no-deps", stdout=subprocess.PIPE).stdout)
    version = next(p["version"] for p in metadata["packages"] if p["name"] == BINARY)
    target = Path(metadata["target_directory"])
    features = "tauri/custom-protocol" + (",scheduled-logs" if args.scheduled else "")
    binary = build_binary(BINARY, BINARY, "--features", features)
    isolated = None
    label = "Mesh"
    if args.isolation_tools:
        label = "Mesh-isolation"
        binaries = {
            name: build_binary(package, name)
            for package, names in (
                ("meshed-cli", ("mesh", "meshed")),
                ("meshed-daemon", ("meshed-daemon", "mesh-identity", "mesh-transfer", "mesh-pre-push")),
            )
            for name in names
        }
        isolated = (binaries, args.isolation_tools, args.sign_identity)
    output = target / f"{label}-{version}-{platform.machine()}.zip"
    with tempfile.TemporaryDirectory(dir=target) as folder:
        stage = Path(folder)
        if args.scheduled:
            return scheduled_dmg(stage, target, binary, version)
        app = stage / "Mesh.app"
        assemble(app, binary, version, isolated=isolated)
        archive = stage / output.name
        run("ditto", "-c", "-k", "--keepParent", app, archive)
        if args.notary_profile:
            run("xcrun", "notarytool", "submit", archive, "--keychain-profile",
                args.notary_profile, "--wait")
            run("xcrun", "stapler", "staple", app)
            archive.unlink()
            run("ditto", "-c", "-k", "--keepParent", app, archive)
        run("ditto", "-x", "-k", archive, stage / "check")
        extracted = stage / "check/Mesh.app"
        check(extracted, version, stage)
        if isolated:
            isolation.check(extracted, version, run)
        if args.notary_profile:
            run("xcrun", "stapler", "validate", extracted)
        os.replace(archive, output)
    print(output)


if __name__ == "__main__":
    main()
