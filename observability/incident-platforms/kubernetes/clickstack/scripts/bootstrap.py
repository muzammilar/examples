"""Launch the source-bound native bootstrap after this lab's ownership check."""

import json
from pathlib import Path
import shutil
import subprocess
import uuid

from evidence_check import digest, identity, preflight


def bootstrap():
    root = Path(__file__).resolve().parents[1]
    before = preflight(root)
    # Importing lab resolves the owned local Docker endpoint. Do that only after
    # the native build gate, then retain the established node/context guard.
    from lab import KUBECTL, node, run

    config_sha = digest(root / "results/kubeconfig")
    # kind's private client-certificate identity needs no credential plugin,
    # auth-provider or ambient user/cloud configuration.
    configuration = json.loads(
        run([*KUBECTL, "config", "view", "--raw", "--output=json"]).stdout
    )
    users = configuration.get("users", [])
    if (
        len(users) != 1
        or set(users[0].get("user", {}))
        != {"client-certificate-data", "client-key-data"}
        or any(
            not isinstance(value, str) or not value
            for value in users[0]["user"].values()
        )
    ):
        raise RuntimeError("Expected the owned kind client-certificate identity")
    node()
    if digest(root / "results/kubeconfig") != config_sha:
        raise RuntimeError("Private kubeconfig changed during ownership validation")
    kubectl = shutil.which("kubectl")
    if kubectl is None:
        raise RuntimeError("kubectl is required for native bootstrap")
    result = subprocess.run(
        [str(before[0]), "--clickstack-bootstrap"],
        cwd=root,
        input=json.dumps(
            {
                "kubectl": kubectl,
                "attempt": uuid.uuid4().hex,
                "kubeconfig_sha256": config_sha,
            }
        ),
        text=True,
        capture_output=True,
        timeout=600,
        env={},
    )
    if identity(root) != before:
        raise RuntimeError("Native bootstrap tooling changed during execution")
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "Native bootstrap failed")
    return json.loads(result.stdout)


if __name__ == "__main__":
    bootstrap()
