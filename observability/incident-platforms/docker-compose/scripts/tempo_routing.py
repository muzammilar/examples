"""Read-only v1/v2 lookup equivalence probe against a preserved native trace."""

import base64
import fcntl
import hashlib
import json
import os
import re
import time
import uuid

from control import ROOT, assert_exclusive_project, command, owned, save


def spans(body):
    value = json.loads(body)
    trace = value.get("trace", value)
    batches = trace.get("batches", trace.get("resourceSpans", []))
    result = []
    for batch in batches:
        for scope in batch.get("scopeSpans", []):
            for span in scope.get("spans", []):
                result.append(
                    {
                        **{key: span[key] for key in ["traceId", "spanId", "name"]},
                        "parentSpanId": span.get("parentSpanId", ""),
                        "startTimeUnixNano": int(span["startTimeUnixNano"]),
                        "endTimeUnixNano": int(span["endTimeUnixNano"]),
                    }
                )
    return sorted(result, key=lambda span: span["spanId"])


def main():
    if (
        os.environ.get("PLATFORM") != "grafana"
        or os.environ.get("INGRESS_MODE", "native") != "native"
    ):
        raise RuntimeError("Only the owned native Grafana project is eligible")
    identifier = os.environ.get("CASE", "")
    if not re.fullmatch(r"[0-9a-f]{32}", identifier):
        raise ValueError("CASE must name a preserved source case")
    request = int(os.environ.get("REQUEST", "9000"))
    fixture_path = ROOT / "results/cases" / identifier / "fixture.json"
    fixture = json.loads(fixture_path.read_text())
    if not 0 <= request < fixture["requests"]:
        raise ValueError("Request is outside the preserved corpus")
    assert_exclusive_project()
    for role in ["tempo", "grafana"]:
        if not owned(role)["State"]["Running"]:
            raise RuntimeError("Start the retained native Grafana deployment first")
    trace_id = hashlib.sha256(f"{fixture['run']}/trace/{request}".encode()).digest()[
        :16
    ]
    start = fixture["start_ms"] // 1000 - 60
    end = (fixture["start_ms"] + fixture["requests"] * 10 + 999) // 1000 + 60
    path = ROOT / "results/platforms/grafana/tempo-routing" / uuid.uuid4().hex
    path.mkdir(parents=True)
    (ROOT / "results/phase").write_text("tempo-routing-read-only")
    rows = []
    for api in ["/api/traces/", "/api/v2/traces/"]:
        for bounded in [False, True]:
            endpoint = api + trace_id.hex()
            if bounded:
                endpoint += f"?start={start}&end={end}"
            began = time.monotonic()
            response = command(
                "exec",
                "-T",
                "grafana",
                "wget",
                "-T",
                "30",
                "-S",
                "-O",
                "-",
                "http://tempo:3200" + endpoint,
                check=False,
            )
            tag = (
                f"v{2 if '/v2/' in api else 1}-{'bounded' if bounded else 'unbounded'}"
            )
            (path / (tag + ".body")).write_text(response.stdout)
            (path / (tag + ".headers")).write_text(response.stderr)
            status = re.search(r"HTTP/\S+\s+(\d{3})", response.stderr)
            actual = spans(response.stdout) if response.returncode == 0 else []
            rows.append(
                {
                    "path": endpoint,
                    "exit": response.returncode,
                    "http_status": int(status[1]) if status else None,
                    "elapsed_s": time.monotonic() - began,
                    "span_count": len(actual),
                    "spans": actual,
                    "body_bytes": len(response.stdout.encode()),
                    "body_sha256": hashlib.sha256(response.stdout.encode()).hexdigest(),
                    "raw_body": str((path / (tag + ".body")).relative_to(ROOT)),
                }
            )
    baseline = rows[0]["spans"]
    expected = len(baseline) == 3 and all(
        s["traceId"] == base64.b64encode(trace_id).decode()
        and start * 10**9
        <= int(s["startTimeUnixNano"])
        <= int(s["endTimeUnixNano"])
        <= end * 10**9
        for s in baseline
    )
    passed = expected and all(
        row["http_status"] == 200 and row["spans"] == baseline for row in rows
    )
    for row in rows:
        row["matches_unfiltered_v1"] = row.pop("spans") == baseline
    report = {
        "case": identifier,
        "request": request,
        "trace_id": trace_id.hex(),
        "source_fixture_sha256": hashlib.sha256(fixture_path.read_bytes()).hexdigest(),
        "bounds_epoch_s": [start, end],
        "baseline_contains_three_expected_id_spans_inside_bounds": expected,
        "queries": rows,
        "equivalent_lookup_passed": passed,
        "latency_scope": "Controller elapsed_s includes Docker exec and native wget; not engine-only query latency",
        "scope": "Read-only diagnostic against preserved data; no ingestion/replay/reset. Span identity/name/parent/time projection is compared, not every OTLP field. Does not isolate block-index/query-routing cause or prove permanent loss.",
    }
    save(path / "report.json", report)
    print(path)
    if not passed:
        raise RuntimeError(
            "Native filtered/unfiltered lookup equivalence failed; raw responses retained"
        )


if __name__ == "__main__":
    with (ROOT / "results/controller.lock").open("a") as lock:
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        main()
