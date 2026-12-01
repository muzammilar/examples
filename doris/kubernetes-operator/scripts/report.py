"""Curate executed operator findings without inventing benchmark qualification."""

import datetime
import json
import os
from pathlib import Path
import stat
import tempfile

import kube
from resource_evidence import ResourceEvidence


def collect_report():
    return ResourceEvidence().curate(
        datetime.datetime.now(datetime.timezone.utc).isoformat(), kube.ROOT
    )


def publish(report):
    """Replace only this example's generated report after a durable staging write."""
    root = kube.ROOT.absolute()
    directory = root / ".build"
    if any(path.is_symlink() for path in (directory, *directory.parents)):
        raise RuntimeError("Refuse linked report output ancestry")
    directory.mkdir(exist_ok=True)
    output = directory / "operator-report.json"
    if output.is_symlink() or (
        output.exists() and not stat.S_ISREG(output.lstat().st_mode)
    ):
        raise RuntimeError("Expected unlinked regular report output")
    text = json.dumps(report, indent=2) + "\n"
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            prefix=".operator-report-",
            dir=directory,
            delete=False,
        ) as stream:
            temporary = stream.name
            stream.write(text)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, output)
        descriptor = os.open(directory, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)
    finally:
        if temporary is not None:
            Path(temporary).unlink(missing_ok=True)
    return output


def main():
    return publish(collect_report())


if __name__ == "__main__":
    main()
