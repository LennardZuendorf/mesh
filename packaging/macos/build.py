"""Build and smoke-test a native, ad hoc signed Mesh preview on macOS."""

import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "crates/meshed-menu-bar"
BINARY = "meshed-menu-bar"


def run(*args, cwd=ROOT, **kwargs):
    return subprocess.run(args, cwd=cwd, check=True, **kwargs)


def assemble(app, binary, version):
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
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    shutil.copy(binary, contents / "MacOS" / BINARY)
    shutil.copy(icon, contents / "Resources" / icon.name)
    run("codesign", "--force", "--sign", "-", "--timestamp=none", app)


def check(app, version):
    run("codesign", "--verify", "--deep", "--strict", app)
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    if (info["LSUIElement"] is not True or info["CFBundleIdentifier"] != "com.meshed.status"
            or info["CFBundleVersion"] != version or info["CFBundleShortVersionString"] != version
            or info["CFBundleExecutable"] != BINARY):
        raise SystemExit("Incorrect accessory metadata")
    icon = contents / "Resources" / info["CFBundleIconFile"]
    if icon.read_bytes() != (CRATE / "icons/Mesh.icns").read_bytes():
        raise SystemExit("Unexpected app icon")
    run("iconutil", "-c", "iconset", icon, "-o", app.parent / "Mesh.iconset")
    # No AppKit startup, GUI automation, user runtime, or daemon connection.
    executable = contents / "MacOS" / BINARY
    run("lipo", executable, "-verify_arch", platform.machine())
    result = run(executable, "--check-assets", timeout=15, cwd=app.parent,
                 env={"HOME": str(app.parent)}, text=True, stdout=subprocess.PIPE)
    if result.stdout.strip() != f"Mesh {version}":
        raise SystemExit("Bundle version does not match the embedded app")


def main():
    if sys.platform != "darwin":
        raise SystemExit("Mesh.app requires a macOS build host")
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--no-deps", stdout=subprocess.PIPE).stdout)
    version = next(p["version"] for p in metadata["packages"] if p["name"] == BINARY)
    target = Path(metadata["target_directory"])
    # Use Cargo's reported artifact even when the checkout has a configured build target.
    build = run("cargo", "build", "--release", "--locked", "-p", BINARY, "--bin", BINARY,
                "--features", "tauri/custom-protocol", "--message-format=json-render-diagnostics",
                stdout=subprocess.PIPE)
    messages = (json.loads(line) for line in build.stdout.splitlines())
    binary, = (m["executable"] for m in messages
               if m["reason"] == "compiler-artifact" and m["executable"])
    output = target / f"Mesh-{version}-{platform.machine()}.zip"
    with tempfile.TemporaryDirectory(dir=target) as folder:
        stage = Path(folder)
        app = stage / "Mesh.app"
        assemble(app, binary, version)
        archive = stage / output.name
        run("ditto", "-c", "-k", "--norsrc", "--noextattr", "--keepParent", app, archive)
        run("ditto", "-x", "-k", archive, stage / "check")
        check(stage / "check/Mesh.app", version)
        os.replace(archive, output)
    print(output)


if __name__ == "__main__":
    main()
