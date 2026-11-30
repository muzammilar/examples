"""Source-bound native folds; collection and lab lifecycle stay in Python."""

import json
import subprocess

import http_project as http
import report


def invoke(mode, request, identity=None):
    identity = identity or report.reporter_identity()
    if report.reporter_identity() != identity:
        raise RuntimeError("Native HTTP reporter changed before execution")
    argv = [str(report.BINARY), mode]
    if mode == "--native-http":
        argv.append(str(http.ROOT))
    completed = subprocess.run(
        argv,
        input=json.dumps(request),
        text=True,
        capture_output=True,
        cwd=http.ROOT,
        env={},
        timeout=300,
    )
    if completed.returncode:
        raise RuntimeError(completed.stderr.strip() or "Native HTTP fold failed")
    if report.reporter_identity() != identity:
        raise RuntimeError("Native HTTP reporter changed during execution")
    return json.loads(completed.stdout)


def summarize(rows, event, count, identity=None):
    return invoke(
        "--http-metrics",
        {"mode": "summarize", "rows": rows, "event": event, "count": count},
        identity,
    )


def aggregate(trials, identity=None):
    return invoke("--http-metrics", {"mode": "aggregate", "trials": trials}, identity)
