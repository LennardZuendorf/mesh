"""Render an Apple Silicon cask for a local beta or a stable release."""

import argparse
import hashlib
from pathlib import Path
import re
import tempfile

ARM = "aarch64-apple-darwin"


def verified_digest(image, sums):
    digest = hashlib.sha256(image.read_bytes()).hexdigest()
    entries = [line.split() for line in sums.splitlines() if line.split()[-1:] == [image.name]]
    if entries != [[digest, image.name]]:
        raise SystemExit(f"Expected one matching checksum for {image.name}")
    return digest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=Path)
    parser.add_argument("out", type=Path)
    parser.add_argument("version")
    parser.add_argument("--local", choices=[ARM])
    args = parser.parse_args()
    version = args.version
    pattern = r"[0-9]+\.[0-9]+\.[0-9]+" + (r"-beta\.[0-9]+" if args.local else "")
    if not re.fullmatch(pattern, version):
        parser.error("Use a stable version for publication or a beta version with --local")

    dmg = args.dist / f"Mesh-{version}-{ARM}.dmg"
    if args.local:
        sums = dmg.with_suffix(".dmg.sha256").read_text()
        url = dmg.absolute().as_uri()
    else:
        sums = (args.dist / "SHA256SUMS").read_text()
        url = ("https://github.com/LennardZuendorf/mesh/releases/download/"
               f"v#{{version}}/Mesh-#{{version}}-{ARM}.dmg")
    digest = verified_digest(dmg, sums)

    cask = f'''cask "mesh-app" do
  version "{version}"
  sha256 "{digest}"
  url "{url}"
  name "Mesh"
  desc "Read-only menu bar status for scheduled Mesh backups"
  homepage "https://github.com/LennardZuendorf/mesh"

  depends_on arch: :arm64
  depends_on formula: "LennardZuendorf/tap/mesh"
  app "Mesh.app"

  caveats <<~EOS
    This app has an ad hoc signature and no Apple notarization.
    If macOS blocks first launch, verify the download before using Open Anyway.
    Installation leaves your existing Mesh sync schedule unchanged.
  EOS
end
'''
    directory = args.out / "Casks"
    directory.mkdir(exist_ok=True, parents=True)
    with tempfile.NamedTemporaryFile(mode="w", dir=directory, delete=False) as file:
        file.write(cask)
    Path(file.name).replace(directory / "mesh-app.rb")


if __name__ == "__main__":
    main()
