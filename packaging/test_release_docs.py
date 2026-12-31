"""Exercise the documentation shipped with each CLI archive."""

from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("release-docs.py").resolve()


class ReleaseDocsTest(unittest.TestCase):
    def test_indexed_configuration_stays_in_the_checkout(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            subprocess.run(
                [sys.executable, str(SCRIPT), tmp, "abcdef"],
                cwd=SCRIPT.parents[1], check=True,
            )
            self.assertFalse((output / "indexed.toml").exists())

    def test_links_resolve_inside_the_archive_or_at_the_source_commit(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = runpy.run_path(str(SCRIPT))["FILES"]
            for name in files:
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
            guide = root / "docs/operators/cli.md"
            guide.write_text(
                "[local](../../README.md#install) [source](../../BUILD.md#tools) "
                "[web](https://example.org/help#start) [section](#setup)"
            )
            command = [sys.executable, str(SCRIPT), "out", "abcdef"]
            missing = subprocess.run(command, cwd=root, capture_output=True)
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn(b"BUILD.md", missing.stderr)
            (root / "BUILD.md").touch()
            subprocess.run(command, cwd=root, check=True)
            for name in files:
                if not name.endswith(".md"):
                    self.assertEqual((root / "out" / name).read_bytes(), name.encode())
            self.assertEqual(
                (root / "out/docs/operators/cli.md").read_text(),
                "[local](../../README.md#install) "
                "[source](https://github.com/LennardZuendorf/mesh/blob/abcdef/BUILD.md#tools) "
                "[web](https://example.org/help#start) [section](#setup)",
            )


if __name__ == "__main__":
    unittest.main()
