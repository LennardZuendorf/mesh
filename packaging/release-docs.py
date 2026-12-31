"""Stage the offline guides, linking source-only references to the release commit."""

import argparse
from pathlib import Path
import re
from shutil import copyfile
from urllib.parse import unquote

FILES = (
    "README.md", "LICENSE", "SPEC.md", "indexed.toml",
    "docs/assets/icon.svg", "docs/assets/icon-light.svg", "docs/assets/backup.svg",
    "docs/github-app.md", "docs/operators/cli.md", "docs/operators/folder-backup.md",
    "docs/operators/operations.md", "docs/spec/tech-release.md", "packaging/macos/README.md",
)


def stage(output, commit):
    root = Path.cwd()
    for name in FILES:
        source = root / name
        target = output / name
        target.parent.mkdir(parents=True, exist_ok=True)
        if source.suffix != ".md":
            copyfile(source, target)
            continue

        def link(match):
            path, anchor = match.groups()
            if "://" in path or path.startswith("mailto:"):
                return match.group()
            dest = (source.parent / unquote(path)).resolve(strict=True)
            relative = dest.relative_to(root).as_posix()
            if relative in FILES:
                return match.group()
            return f"](https://github.com/LennardZuendorf/mesh/blob/{commit}/{relative}{anchor})"

        text = re.sub(r"\]\(([^)#\s]+)(#[^)]*|)\)", link, source.read_text(encoding="utf-8"))
        target.write_text(text, encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("commit")
    args = parser.parse_args()
    stage(args.output, args.commit)
