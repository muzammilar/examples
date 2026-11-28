"""Materialize repository-owned links as regular files; never modify targets."""

from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
REPO = ROOT.parents[1]
for name, source in [
    ("incident-workload", ROOT / "incident-workload"),
    ("deploy", ROOT / "deploy"),
]:
    destination = ROOT / ".build" / name
    if destination.is_symlink():
        raise RuntimeError("Generated build directory must not be a link")
    destination.mkdir(parents=True, exist_ok=True)
    for old in destination.iterdir():
        if not old.is_file():
            raise RuntimeError("Unexpected generated build artifact")
        old.unlink()
    for original in source.iterdir():
        target = original.resolve(strict=True)
        target.relative_to(REPO)
        if original.is_symlink():
            subprocess.run(
                ["git", "ls-files", "--error-unmatch", str(target.relative_to(REPO))],
                cwd=REPO,
                check=True,
                stdout=subprocess.DEVNULL,
            )
        if target.is_file():
            shutil.copy2(target, destination / original.name)
