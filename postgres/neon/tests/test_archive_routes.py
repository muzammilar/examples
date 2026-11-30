"""Make admission only: disposable layouts and fake native tools, no lab calls."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

NEON = Path(__file__).resolve().parents[1]
TARGETS = {
    "single-node": "up test benchmark down docker-down cli clean-build".split(),
    "branching-recovery": "up test benchmark branch failover disk-failure chaos-compute compute-replacement test-production down docker-down cli clean-build".split(),
    "kubernetes-statefulset": "up test benchmark branch failover disk-failure chaos-compute compute-replacement chaos-node test-production down kind-down pageserver-outage pageserver-cache chaos-s3 chaos-wal-quorum test-dependencies backup-restore cli clean-build".split(),
}


class ArchiveRoutes(unittest.TestCase):
    def test_pending_archive_precedes_every_mutating_route(self):
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory)
            parent = base / "neon"
            parent.mkdir()
            shutil.copyfile(
                NEON / "prepare-workload.mk", parent / "prepare-workload.mk"
            )
            tools = base / "tools"
            tools.mkdir()
            calls = base / "unexpected.calls"
            for name in ("docker", "kind", "kubectl", "cargo", "python3"):
                tool = tools / name
                tool.write_text(
                    '#!/bin/sh\nprintf "%s\\n" "$0 $*" >> "'
                    + str(calls)
                    + '"\nexit 91\n'
                )
                tool.chmod(0o755)
            environment = dict(os.environ, PATH=str(tools) + ":/usr/bin:/bin")
            for name, targets in TARGETS.items():
                root = parent / name
                root.mkdir()
                shutil.copyfile(NEON / name / "Makefile", root / "Makefile")
                pending = root / "results/.archive-pending"
                pending.mkdir(parents=True)
                for target in targets:
                    with self.subTest(example=name, target=target):
                        result = subprocess.run(
                            ["make", "--no-print-directory", target],
                            cwd=root,
                            env=environment,
                            text=True,
                            capture_output=True,
                            timeout=15,
                        )
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn("Pending archive", result.stdout + result.stderr)
                        self.assertFalse(calls.exists())
                pending.rmdir()
                for linked in (False, True):
                    if linked:
                        pending.symlink_to("missing")
                    else:
                        pending.write_text("reserved")
                    result = subprocess.run(
                        ["make", "--no-print-directory", "guard-archive-state"],
                        cwd=root,
                        env=environment,
                        capture_output=True,
                        timeout=15,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    pending.unlink()

    def test_kind_route_keeps_the_existing_cluster_and_private_config(self):
        with tempfile.TemporaryDirectory() as directory:
            parent = Path(directory).resolve()
            root = parent / "kind"
            root.mkdir()
            shutil.copyfile(
                NEON / "prepare-workload.mk", parent / "prepare-workload.mk"
            )
            shutil.copyfile(NEON / "kubernetes-statefulset/Makefile", root / "Makefile")
            dump = root / "dump.mk"
            dump.write_text(
                'dump:\n\t@echo "$(CLUSTER_NAME)|$(KUBECONFIG)|$(KUBECTL)|$(ARCHIVE_KIND)|$(ARCHIVE_PROJECT)|$(SUPPORT)|$(RUN)|$(PYTHONPATH)|$(PROJECT_DIR)"\n'
            )
            result = subprocess.run(
                [
                    "make",
                    "--no-print-directory",
                    "-f",
                    "Makefile",
                    "-f",
                    "dump.mk",
                    "dump",
                    "CLUSTER_NAME=foreign",
                    "KUBECONFIG=/foreign",
                    "KUBECTL=false",
                    "ARCHIVE_KIND=--kind foreign",
                    "ARCHIVE_PROJECT=foreign",
                    "SUPPORT=false",
                    "CURDIR=/foreign",
                    "PROJECT_DIR=/foreign",
                    "RUN=false",
                ],
                cwd=root,
                text=True,
                capture_output=True,
                check=True,
                timeout=15,
            )
            normal = subprocess.run(
                [
                    "make",
                    "--no-print-directory",
                    "-f",
                    "Makefile",
                    "-f",
                    "dump.mk",
                    "dump",
                ],
                cwd=root,
                text=True,
                capture_output=True,
                check=True,
                timeout=15,
            )
            self.assertEqual(result.stdout, normal.stdout)
            fields = result.stdout.strip().split("|")
            self.assertEqual(
                fields[:5],
                [
                    "neon-storage",
                    str(root / "results/kubeconfig"),
                    "kubectl --context kind-neon-storage -n neon-lab",
                    "--kind neon-storage",
                    "neon-kind-support",
                ],
            )
            self.assertIn("COMPOSE_PROJECT_NAME=neon-kind-support", fields[5])
            self.assertIn("RESULTS_DIR=" + str(root / "results/support"), fields[5])
            self.assertEqual(
                fields[6],
                "kubectl --context kind-neon-storage -n neon-lab exec client -- sh /app/entrypoint.sh",
            )
            self.assertEqual(
                fields[7], str(root / "scripts") + ":" + str(root / "tests")
            )
            self.assertEqual(fields[8], str(root))


if __name__ == "__main__":
    unittest.main()
