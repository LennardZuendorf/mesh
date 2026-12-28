"""Write a standalone backup LaunchAgent plist to stdout. Never load a job."""
import argparse
import os
from pathlib import Path
import plistlib
import re
import sys


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--label", required=True)
    parser.add_argument("--daemon", required=True, type=Path)
    parser.add_argument("--runtime", required=True, type=Path)
    parser.add_argument("--registry", required=True, type=Path)
    parser.add_argument("--writer-state", required=True, type=Path)
    parser.add_argument("--writer-logs", required=True, type=Path)
    parser.add_argument("--interval-seconds", required=True, type=int)
    policy = parser.add_mutually_exclusive_group(required=True)
    policy.add_argument("--v1-config", type=Path)
    policy.add_argument("--no-v1", action="store_true")
    args = parser.parse_args()
    if not re.fullmatch(r"mesh\.backup\.[a-zA-Z0-9_-]+", args.label):
        parser.error("use a distinct mesh.backup.NAME label")
    if not 1 <= args.interval_seconds <= 86400:
        parser.error("interval must be between 1 and 86400 seconds")
    if (args.daemon != args.daemon.resolve() or not args.daemon.is_file()
            or not os.access(args.daemon, os.X_OK)):
        parser.error("expected a canonical absolute executable path")

    directories = [args.runtime, args.writer_state, args.writer_logs]
    files = [args.registry] + ([args.v1_config] if args.v1_config else [])
    paths = directories + files
    for i, path in enumerate(paths):
        if path != path.resolve() or not (path.is_dir() if i < len(directories) else path.is_file()):
            parser.error(f"expected a canonical absolute path of the correct type: {path}")
        meta = path.stat()
        if meta.st_uid != os.geteuid() or meta.st_mode & 0o077:
            parser.error(f"expected an owner-only path: {path}")
        if any(path == p or path in p.parents or p in path.parents for p in paths[:i]):
            parser.error("daemon paths must be disjoint")

    command = [
        str(args.daemon), "--runtime", str(args.runtime), "--registry", str(args.registry),
        "--writer-state", str(args.writer_state), "--writer-logs", str(args.writer_logs),
        "--interval-seconds", str(args.interval_seconds),
    ]
    command.extend(["--no-v1"] if args.no_v1 else ["--v1-config", str(args.v1_config)])
    plistlib.dump({
        "Label": args.label,
        "ProgramArguments": command,
        "Umask": 0o077,
        "RunAtLoad": True,
        "KeepAlive": {"SuccessfulExit": False},
        "ProcessType": "Background",
    }, sys.stdout.buffer)


if __name__ == "__main__":
    main()
