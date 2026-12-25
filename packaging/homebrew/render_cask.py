"""Render the local single-Mac cask or a stable two-architecture release cask."""

import argparse
import hashlib
from pathlib import Path
import re
import tempfile

ARM = "aarch64-apple-darwin"
INTEL = "x86_64-apple-darwin"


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
    parser.add_argument("--local", choices=[ARM, INTEL])
    args = parser.parse_args()
    version = args.version
    pattern = r"[0-9]+\.[0-9]+\.[0-9]+" + (r"-beta\.[0-9]+" if args.local else "")
    if not re.fullmatch(pattern, version):
        parser.error("Use a stable version for publication or a beta version with --local")

    def image(target):
        return args.dist / f"Mesh-{version}-{target}.dmg"

    if args.local:
        dmg = image(args.local)
        digest = verified_digest(dmg, dmg.with_suffix(".dmg.sha256").read_text())
        arch = "arm64" if args.local == ARM else "x86_64"
        pins = f'  sha256 "{digest}"\n  url "{dmg.absolute().as_uri()}"\n  depends_on arch: :{arch}'
    else:
        sums = (args.dist / "SHA256SUMS").read_text()
        arm = verified_digest(image(ARM), sums)
        intel = verified_digest(image(INTEL), sums)
        pins = f'''  arch arm: "{ARM}", intel: "{INTEL}"
  sha256 arm:   "{arm}",
         intel: "{intel}"
  url "https://github.com/LennardZuendorf/mesh/releases/download/v#{{version}}/Mesh-#{{version}}-#{{arch}}.dmg"'''

    cask = f'''cask "mesh-app" do
  version "{version}"
{pins}
  name "Mesh"
  desc "Read-only menu bar status for scheduled Mesh backups"
  homepage "https://github.com/LennardZuendorf/mesh"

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
