"""Exercise package metadata and casks without launching or installing software."""

import hashlib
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

    def test_local_cask_pins_single_dmg_and_escapes_paths(self):
        image, line = self.image("0.2.2-beta.5", "aarch64-apple-darwin")
        image.with_suffix(".dmg.sha256").write_text(line)
        cask = self.render("0.2.2-beta.5", "--local", "aarch64-apple-darwin")
        self.assertIn(image.as_uri(), cask)
        self.assertIn(line.split()[0], cask)
        self.assertIn('depends_on formula: "LennardZuendorf/tap/mesh"', cask)
        self.assertIn('app "Mesh.app"', cask)
        self.assertNotIn("binary ", cask)
        self.assertNotIn("postflight", cask)

    def test_stable_cask_requires_both_native_images(self):
        _, arm = self.image("1.2.3", "aarch64-apple-darwin")
        image, intel = self.image("1.2.3", "x86_64-apple-darwin")
        (self.work / "SHA256SUMS").write_text(arm + intel)
        image.write_bytes(b"tampered")
        self.render("1.2.3", fail=True)
        self.image("1.2.3", "x86_64-apple-darwin")
        cask = self.render("1.2.3")
        self.assertIn(arm.split()[0], cask)
        self.assertIn(intel.split()[0], cask)
        self.assertNotIn("file:", cask)

    def test_beta_cannot_render_a_public_cask(self):
        _, arm = self.image("0.2.2-beta.5", "aarch64-apple-darwin")
        _, intel = self.image("0.2.2-beta.5", "x86_64-apple-darwin")
        (self.work / "SHA256SUMS").write_text(arm + intel)
        self.render("0.2.2-beta.5", fail=True)


if __name__ == "__main__":
    unittest.main()
