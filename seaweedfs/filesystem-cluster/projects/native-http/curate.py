"""Curate retained paired/fault evidence; preserve historical reports."""

import argparse
from pathlib import Path

import http_project as http
import native_report
import report


def curate(comparison, fault, observer, before, after):
    request = {}
    for name, value in zip(
        ("comparison", "fault", "observer", "before", "after"),
        (comparison, fault, observer, before, after),
    ):
        path = Path(value).absolute()
        if path.resolve() != path:
            raise RuntimeError("Refuse linked or aliased HTTP evidence")
        request[name] = str(path.relative_to(http.ROOT))
    return native_report.invoke("--native-http", request)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("comparison", "fault", "observer", "before", "after"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = curate(args.comparison, args.fault, args.observer, args.before, args.after)
    source = result["provenance"]["native_curator"]["source_sha256"]
    target = args.output or (
        http.ROOT / "results/native-http"
        / ("curated-" + args.comparison.name + "-" + source[:12] + ".json")
    )
    target = target.absolute()
    if target.resolve() != target or not target.is_relative_to(http.ROOT / "results"):
        raise RuntimeError("Select a fresh unlinked example-owned results output")
    target.parent.mkdir(parents=True, exist_ok=True)
    report.publish(target, result)
    print(target)


if __name__ == "__main__":
    main()
