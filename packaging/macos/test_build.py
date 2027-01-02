"""Exercise package metadata, icons and casks without launching or installing software."""

import hashlib
import json
import plistlib
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import build


class PackageTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory(prefix="Mesh build ")
        self.addCleanup(work.cleanup)
        self.work = Path(work.name).resolve()
        self.cask = self.work / "Casks/mesh-app.rb"

    def image(self, version, triple):
        path = self.work / f"Mesh-{version}-{triple}.dmg"
        path.write_bytes(triple.encode())
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        return path, f"{digest}  {path.name}\n"

    def render(self, *args, fail=False):
        result = subprocess.run(
            [sys.executable, build.ROOT / "packaging/homebrew/render_cask.py",
             self.work, self.work, *args], capture_output=True, text=True,
        )
        if fail:
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(self.cask.exists())
            return
        self.assertEqual(result.returncode, 0, result.stderr)
        if shutil.which("ruby"):
            subprocess.run(["ruby", "-c", self.cask], check=True)
        return self.cask.read_text()

    def test_bundle_distinguishes_package_and_source(self):
        app = self.work / "Mesh.app"
        with patch.object(build, "run"):
            build.assemble(app, Path(__file__), "0.2.1", cli=Path(__file__))
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        self.assertTrue(info["LSUIElement"])
        self.assertRegex(info["CFBundleVersion"], r"^\d+(\.\d+){0,2}$")
        self.assertEqual(info["CFBundleShortVersionString"], "0.2.2")
        self.assertEqual(info["MeshPackageVersion"], "0.2.2-beta.5")
        self.assertEqual(info["MeshSourceVersion"], "0.2.1")
        self.assertEqual((app / "Contents/MacOS/meshed").read_bytes(), Path(__file__).read_bytes())

    def test_default_preview_has_no_private_writer(self):
        app = self.work / "Mesh.app"
        with patch.object(build, "run"):
            build.assemble(app, Path(__file__), "1.2.3")
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        self.assertEqual(info["CFBundleVersion"], "1.2.3")
        self.assertNotIn("MeshPackageVersion", info)
        self.assertFalse((app / "Contents/MacOS/meshed").exists())

    @unittest.skipUnless(sys.platform == "darwin", "requires AppKit and iconutil")
    def test_icon_renderer_uses_small_art_at_16_and_32_pixels(self):
        icons = self.work / "icons"
        ui = self.work / "ui"
        icons.mkdir()
        ui.mkdir()
        for name in ("render.swift", "icon-512.png", "mesh.svg", "mesh-attention.svg"):
            shutil.copyfile(build.CRATE / "icons" / name, icons / name)

        # Solid fills identify which source the real renderer used at each pixel size.
        svg = ('<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">'
               '<rect width="64" height="64" fill="{}"/></svg>')
        (icons / "app-icon-small.svg").write_text(svg.format("#ff0000"))
        (ui / "icon.svg").write_text(svg.format("#0000ff"))
        build.run("swift", icons / "render.swift", cwd=self.work, timeout=120)
        decoded = self.work / "Decoded.iconset"
        build.run("iconutil", "-c", "iconset", icons / "Mesh.icns", "-o", decoded, timeout=15)

        small_art = b"\x00\x00\xff"
        full_art = b"\xff\x00\x00"
        for slot, expected in (("16x16", small_art), ("16x16@2x", small_art),
                               ("32x32", small_art), ("32x32@2x", full_art)):
            with self.subTest(slot=slot):
                bitmap = self.work / f"{slot}.bmp"
                build.run("sips", "-s", "format", "bmp", decoded / f"icon_{slot}.png",
                          "--out", bitmap, stdout=subprocess.DEVNULL, timeout=15)
                data = bitmap.read_bytes()
                # The BMP header records the start of the BGR pixel bytes.
                pixel_offset = int.from_bytes(data[10:14], "little")
                self.assertEqual(data[pixel_offset:pixel_offset + 3], expected)

    def test_isolation_lock_rejects_replaced_native_tool(self):
        path = self.work / "native"
        path.write_bytes(b"approved native binary")
        license_path = self.work / "license"
        license_path.write_text("fixture copyright")
        def pin(file):
            return {"path": file.name, "sha256": build.isolation.digest(file)}
        lock = self.work / "tools.json"
        files = {name: {
            "binary": pin(path),
            "license": pin(license_path),
            "origin": "https://example.invalid/tools",
            "version": "1.2.3",
            "updateOwner": "fixture",
        } for name in build.isolation.TOOLS}
        lock.write_text(json.dumps({"version": 1, "files": files}))
        self.assertEqual(set(build.isolation.load_lock(lock)), build.isolation.TOOLS)
        without_api_tool = {name: entry for name, entry in files.items() if name != "curl"}
        lock.write_text(json.dumps({"version": 1, "files": without_api_tool}))
        with self.assertRaisesRegex(SystemExit, "missing a required tool"):
            build.isolation.load_lock(lock)
        lock.write_text(json.dumps({"version": 1, "files": files}))
        path.write_bytes(b"replacement binary")
        with self.assertRaisesRegex(SystemExit, "checksum mismatch"):
            build.isolation.load_lock(lock)

    @unittest.skipUnless(sys.platform == "darwin", "requires codesign")
    def test_isolation_package_rejects_signed_nonexecutable_push_guard(self):
        guard = self.work / "pre-push"
        shutil.copy("/usr/bin/true", guard)
        build.isolation.sign(guard, "-", build.run)
        sha = build.isolation.digest(guard)
        build.isolation.check_signed_executable(guard, sha, build.run)
        guard.chmod(0o644)
        build.run("/usr/bin/codesign", "--verify", "--strict", guard, check=True)
        with self.assertRaisesRegex(SystemExit, "Invalid signed package executable"):
            build.isolation.check_signed_executable(guard, sha, build.run)

    @unittest.skipUnless(sys.platform == "darwin", "requires native AppKit tools")
    def test_grant_helper_refuses_headless_pick_and_forged_grants(self):
        binary = build.isolation.assemble_grant(
            self.work / "MeshGrant.app", "1.2.3", "-", build.run,
            bundle_id="com.meshed.grant.fixture",
        )
        for arguments, receipt, error in (
            (["pick"], b"", "human_action"),
            (["resolve"], b"{}", "invalid_grant"),
            (["resolve"], b'{"version":1,"path":"/","inode":0,"device":0,"bookmark":"AA=="}', "grant_changed"),
            (["handoff"], b"\x00\xff\xff\xff", "invalid_grant"),
        ):
            with self.subTest(arguments=arguments, error=error):
                response = subprocess.run([binary, *arguments], input=receipt,
                                          cwd=self.work, env={}, capture_output=True, timeout=15)
                self.assertEqual(response.returncode, 1)
                self.assertEqual(json.loads(response.stdout), {"error": error})

    def test_local_cask_pins_single_dmg_and_escapes_paths(self):
        image, line = self.image("0.2.2-beta.5", "aarch64-apple-darwin")
        image.with_suffix(".dmg.sha256").write_text(line)
        cask = self.render("0.2.2-beta.5", "--local", "aarch64-apple-darwin")
        self.assertIn(image.as_uri(), cask)
        self.assertIn("depends_on arch: :arm64", cask)
        self.assertIn(line.split()[0], cask)
        self.assertIn('depends_on formula: "LennardZuendorf/tap/mesh"', cask)
        self.assertIn('app "Mesh.app"', cask)
        self.assertNotIn("binary ", cask)
        self.assertNotIn("postflight", cask)

    def test_stable_cask_pins_only_the_apple_silicon_image(self):
        image, arm = self.image("1.2.3", "aarch64-apple-darwin")
        (self.work / "SHA256SUMS").write_text(arm)
        image.write_bytes(b"tampered")
        self.render("1.2.3", fail=True)
        self.image("1.2.3", "aarch64-apple-darwin")
        cask = self.render("1.2.3")
        self.assertIn(arm.split()[0], cask)
        self.assertIn("depends_on arch: :arm64", cask)
        self.assertIn("/v#{version}/Mesh-#{version}-aarch64-apple-darwin.dmg", cask)
        self.assertNotIn("x86_64", cask)
        self.assertNotIn("file:", cask)

    def test_local_cask_rejects_intel_even_with_a_valid_checksum(self):
        image, line = self.image("0.2.2-beta.5", "x86_64-apple-darwin")
        image.with_suffix(".dmg.sha256").write_text(line)
        self.render("0.2.2-beta.5", "--local", "x86_64-apple-darwin", fail=True)

    def test_non_native_host_stops_before_building(self):
        with patch.object(sys, "platform", "darwin"), patch.object(sys, "argv", ["build.py"]), \
                patch.object(build.platform, "machine", return_value="x86_64"), \
                patch.object(build, "run") as run:
            with self.assertRaisesRegex(SystemExit, "Apple Silicon"):
                build.main()
            run.assert_not_called()

    def test_beta_cannot_render_a_public_cask(self):
        _, arm = self.image("0.2.2-beta.5", "aarch64-apple-darwin")
        (self.work / "SHA256SUMS").write_text(arm)
        self.render("0.2.2-beta.5", fail=True)


if __name__ == "__main__":
    unittest.main()
