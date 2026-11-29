"""Materialize the tracked workload symlink into this example's own Docker context."""

from pathlib import Path
import hashlib
import os
import shutil

root = Path(__file__).resolve().parents[1]
source = root / "delivery-workload"
target = root / ".build/delivery-workload"
if target.exists():
    shutil.rmtree(target)
target.mkdir(parents=True)
for path in sorted(source.rglob("*")):
    relative = path.relative_to(source)
    if any(part in ("target", ".git", ".build") for part in relative.parts):
        continue
    if path.is_file():
        destination = target / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        try:
            os.link(path, destination)
        except OSError:
            shutil.copy2(path, destination)
manifest = "".join(
    f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.relative_to(target)}\n"
    for p in sorted(target.rglob("*"))
    if p.is_file()
)
(root / ".build/source.sha256").write_text(manifest)
