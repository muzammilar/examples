"""Materialize tracked S3 source as regular files inside this example."""

import hashlib
import os
import shutil
from pathlib import Path

script = Path(__file__).absolute()
if any(path.is_symlink() for path in [script, *script.parents]):
    raise RuntimeError("Refuse linked materializer source ancestry")
root = script.parents[1]
target = root / ".build/tools"
if (root / ".build").is_symlink() or target.is_symlink():
    raise RuntimeError("Refuse linked tools build ancestry")
if target.resolve() != target or target.is_file():
    raise RuntimeError("Tools context escaped owned build space")
source = root / "physical-audit"
if not source.is_dir() or source.is_symlink():
    raise RuntimeError("Missing local physical audit source")
if any(path.is_symlink() for path in source.rglob("*")):
    raise RuntimeError("Linked physical audit source")
if target == source or target in source.parents or source in target.parents:
    raise RuntimeError("Physical audit source overlaps build context")
client = root / "s3-workload"
if (
    not client.is_symlink()
    or client.readlink() != Path("../../object-storage/client")
    or client.resolve() != root.parents[1] / "object-storage/client"
):
    raise RuntimeError("Expected the tracked S3 client source link")
if target.exists():
    shutil.rmtree(target)
target.mkdir(parents=True)
for path in client.iterdir():
    if path.suffix != ".py" and path.name != "requirements.txt":
        continue
    if path.is_symlink() or not path.is_file():
        raise RuntimeError("Linked or non-regular S3 source")
    try:
        os.link(path, target / path.name)
    except OSError:
        shutil.copy2(path, target / path.name)
for name in [
    "traffic.py",
    "witness.py",
    "test_traffic.py",
    "test_reader.py",
    "native_api.py",
    "init_storage.py",
    "physical.py",
    "native_health.py",
    "test_native.py",
    "test_physical.py",
]:
    (target / name).unlink(missing_ok=True)
    shutil.copy2(
        root / ("tests" if name.startswith("test_") else "scripts") / name,
        target / name,
    )
shutil.copy2(root / "docker/Dockerfile.tools", target / "Dockerfile")

# Include only the local locked Rust package, not build outputs or raw results.
inputs = [
    "Cargo.toml",
    "Cargo.lock",
    "build.rs",
    "src/health.rs",
    "src/lib.rs",
    "src/main.rs",
]
for name in [
    *inputs,
    *[str(p.relative_to(source)) for p in sorted((source / "tests").glob("*.rs"))],
]:
    path = source / name
    if not path.is_file():
        raise RuntimeError("Missing physical audit package input: " + name)
    destination = target / "physical-audit" / name
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(path, destination)
identity = hashlib.sha256(
    "".join(
        hashlib.sha256((target / "physical-audit" / name).read_bytes()).hexdigest()
        for name in inputs
    ).encode()
).hexdigest()
(target / "physical-audit-source.sha256").write_text(identity + "\n")
