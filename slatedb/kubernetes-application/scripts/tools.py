"""Install a version-compatible kubectl only in this example's ignored build dir."""

import hashlib
import platform
from pathlib import Path
import subprocess

VERSION = "v1.37.0"


def prepare():
    target = Path.cwd() / ".build/bin/kubectl"
    receipt = target.with_suffix(".sha256")
    if (
        target.exists()
        and receipt.exists()
        and receipt.read_text().split()
        == [VERSION, hashlib.sha256(target.read_bytes()).hexdigest()]
    ):
        return
    system = {"Darwin": "darwin", "Linux": "linux"}[platform.system()]
    arch = {"arm64": "arm64", "aarch64": "arm64", "x86_64": "amd64"}[platform.machine()]
    url = f"https://dl.k8s.io/release/{VERSION}/bin/{system}/{arch}/kubectl"
    target.parent.mkdir(parents=True, exist_ok=True)
    pending = target.with_suffix(".pending")
    subprocess.run(
        [
            "curl",
            "--fail",
            "--location",
            "--silent",
            "--show-error",
            url,
            "--output",
            str(pending),
        ],
        check=True,
    )
    expected = subprocess.check_output(
        ["curl", "--fail", "--location", "--silent", "--show-error", url + ".sha256"],
        text=True,
    ).strip()
    if hashlib.sha256(pending.read_bytes()).hexdigest() != expected:
        raise RuntimeError("kubectl checksum mismatch")
    pending.chmod(0o755)
    pending.replace(target)
    receipt.write_text(VERSION + " " + expected + "\n")


if __name__ == "__main__":
    prepare()
