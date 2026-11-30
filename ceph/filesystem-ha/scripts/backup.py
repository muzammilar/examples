"""Freeze an ACK cut, export bodies, and restore only into a different fresh FSID."""

import json
import os
from pathlib import Path
import resource
import stat
import sys
import time
import uuid
import backup_report
import lab
import test as checks


def check_archive_identity(path, expected):
    file = path.stat(follow_symlinks=False)
    if (
        path.resolve(strict=True) != path
        or not stat.S_ISREG(file.st_mode)
        or expected
        != {
            "device": file.st_dev,
            "inode": file.st_ino,
            "size": file.st_size,
            "mtime": list(divmod(file.st_mtime_ns, 10**9)),
            "ctime": list(divmod(file.st_ctime_ns, 10**9)),
        }
    ):
        raise RuntimeError("Archive changed after native validation")


def verify_manifest(path, identity):
    result = backup_report.native("--validate-manifest", (path,))
    backup_report.check_reporter(identity)
    return result


def main():
    mode = sys.argv[1]
    if mode not in ("create", "restore"):
        raise ValueError(mode)
    started = time.monotonic()
    usage_before = resource.getrusage(resource.RUSAGE_SELF)
    identity = backup_report.require_reporter()
    fixture_path = lab.ROOT / "results/fixture.json"
    if mode == "restore":
        if fixture_path.exists():
            raise RuntimeError("Restore requires a fresh lab without a data fixture")
        verified = verify_manifest(
            Path(os.environ["BACKUP_MANIFEST"]).absolute(), identity
        )
        manifest = verified["manifest"]
    directory = lab.ROOT / "results" / ("backup-" + mode + "-" + str(time.time_ns()))
    directory.mkdir()
    checks.save(
        directory / "resources-before.json",
        json.loads(lab.native("resources.py").stdout),
    )
    if mode == "create":
        fixture = checks.fixture()
        audit = checks.audit(directory)
        backup = uuid.uuid4().hex
        folder = lab.ROOT / "results/backups" / backup
        folder.mkdir(parents=True)
        entries = []
        for case_file in sorted((lab.ROOT / "results/cases").glob("*/case.json")):
            case = json.loads(case_file.read_text())
            if case["fixture"] != fixture["id"] or case.get(
                "blocked_before_publication"
            ):
                continue
            witness = checks.export(case["node"], case["run"])
            result = lab.native(
                "backup.py",
                "create",
                case["run"],
                backup,
                str(witness.relative_to(lab.ROOT / "results")),
                timeout=900,
            )
            (directory / (case["run"] + ".log")).write_text(
                result.stdout + result.stderr
            )
            row = next(
                r
                for r in checks.events(result.stdout)
                if r.get("event") == "backup_archive"
            )
            expected_path = f"backups/{backup}/{case['run']}.tar"
            if row["path"] != expected_path:
                raise RuntimeError("Guest archive path differs from backup case")
            path = lab.ROOT / "results" / row["path"]
            bodies = backup_report.native(
                "--validate-archive", (path, case["run"], witness)
            )
            backup_report.check_reporter(identity)
            if any(bodies[name] != row[name] for name in ("sha256", "archive_bytes")):
                raise RuntimeError("Archive differs from guest transfer receipt")
            again = checks.export(case["node"], case["run"])
            if backup_report.digest(again) != bodies["journal_sha256"]:
                raise RuntimeError("ACK cut changed while backing up")
            entries.append(row | bodies | {"run": case["run"]})
        if (
            sum(row["acks"] for row in entries) != audit["total_acks"]
            or sum(row["bytes"] for row in entries) != audit["acknowledged_bytes"]
        ):
            raise RuntimeError("Backup is missing an acknowledged case")
        manifest = {
            "backup": backup,
            "source_fixture": fixture,
            "entries": entries,
            "total_acks": audit["total_acks"],
            "total_bytes": audit["acknowledged_bytes"],
            "quiescent_cut": True,
            "file_level_only": True,
        }
        target = folder / "manifest.json"
        with target.open("x") as stream:
            stream.write(json.dumps(manifest, indent=2) + "\n")
            stream.flush()
            os.fsync(stream.fileno())
        status = {"passed": True, "manifest": str(target.relative_to(lab.ROOT))}
    else:
        fsid = checks.ssh(0, "ceph fsid").stdout.strip()
        source = manifest["source_fixture"]
        if fsid == source["fsid"]:
            raise RuntimeError("Independent restore needs a different cluster FSID")
        fixture = source | {
            "id": uuid.uuid4().hex,
            "fsid": fsid,
            "stage": "restoring",
            "restored_from": manifest["backup"],
        }
        for path, archive_identity in verified["archives"].items():
            check_archive_identity(lab.ROOT / "results" / path, archive_identity)
        with fixture_path.open("x") as stream:
            json.dump(fixture, stream, indent=2)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        for row in manifest["entries"]:
            archive = lab.ROOT / "results" / row["path"]
            archive_identity = verified["archives"][row["path"]]
            check_archive_identity(archive, archive_identity)
            case = lab.ROOT / "results/cases" / (fixture["id"] + "-" + row["run"])
            case.mkdir()
            checks.save(
                case / "case.json",
                {
                    "fixture": fixture["id"],
                    "run": row["run"],
                    "node": 1,
                    "mode": "independent-restore",
                },
            )
            result = lab.native(
                "backup.py",
                "restore",
                row["run"],
                manifest["backup"],
                row["path"],
                timeout=900,
            )
            check_archive_identity(archive, archive_identity)
            (directory / (row["run"] + ".log")).write_text(
                result.stdout + result.stderr
            )
        result = checks.audit(directory)
        if (
            result["total_acks"] != manifest["total_acks"]
            or result["acknowledged_bytes"] != manifest["total_bytes"]
        ):
            raise RuntimeError("Restored ACK cut is incomplete")
        fixture["stage"] = "ready"
        checks.save(fixture_path, fixture)
        status = {
            "passed": True,
            "source_fsid": source["fsid"],
            "destination_fsid": fsid,
            "acknowledged_loss": 0,
            "regenerated": False,
            **result,
        }
    checks.save(
        directory / "resources-after.json",
        json.loads(lab.native("resources.py").stdout),
    )
    usage = resource.getrusage(resource.RUSAGE_SELF)
    checks.save(
        directory / "duration.json",
        {
            "elapsed_s": time.monotonic() - started,
            "host_user_cpu_s": usage.ru_utime - usage_before.ru_utime,
            "host_system_cpu_s": usage.ru_stime - usage_before.ru_stime,
            "host_process_peak_rss_bytes": usage.ru_maxrss
            * (1 if sys.platform == "darwin" else 1024),
            "host_io_bytes": None,
            "scope": "Controller self only; excludes Docker daemons and guest applications",
        },
    )
    checks.save(directory / "status.json", status)
    if mode == "create":
        print(target)


if __name__ == "__main__":
    main()
