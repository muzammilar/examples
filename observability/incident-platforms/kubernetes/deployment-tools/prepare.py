"""Materialize tracked workload source locally; never use sibling generated state."""

import hashlib
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(os.environ["INCIDENT_LAB_DIR"]).resolve(strict=True)
source = ROOT / "incident-workload"
repository = Path(
    subprocess.check_output(
        ["git", "rev-parse", "--show-toplevel"], cwd=ROOT, text=True
    ).strip()
)
context = ROOT / ".build/incident-workload"
context.mkdir(parents=True, exist_ok=True)
for path in context.iterdir():
    if not path.is_file():
        raise RuntimeError("Unexpected generated context directory")
    path.unlink()
files = [source / name for name in ["Dockerfile", "go.mod", "go.sum", ".dockerignore"]]
files.extend(source.glob("*.go"))
manifest = []
for original in sorted(files):
    target = original.resolve(strict=True)
    subprocess.run(
        ["git", "ls-files", "--error-unmatch", str(target.relative_to(repository))],
        cwd=repository,
        check=True,
        stdout=subprocess.DEVNULL,
    )
    destination = context / original.name
    try:
        os.link(target, destination)
    except OSError:
        shutil.copy2(target, destination)
    manifest.append(
        hashlib.sha256(target.read_bytes()).hexdigest() + "  " + original.name
    )
(context / "source.sha256").write_text("\n".join(manifest) + "\n")
