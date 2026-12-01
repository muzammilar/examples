"""Exact body/witness reconciliation and native Kafka fences."""

import json
import stat
from lab import ROOT, app, fixture, pg, sql, kafka, wait, save
from correctness_evidence import CorrectnessEvidence


def current_cases(fixture_id):
    current = {}
    cases = ROOT / "results/cases"
    for case in sorted(path for path in cases.glob("*") if path.is_dir()):
        metadata_path = case / "case.json"
        if metadata_path.resolve() != metadata_path or not metadata_path.is_file():
            raise RuntimeError("Expected unlinked case metadata")
        metadata = json.loads(metadata_path.read_text())
        if metadata["fixture"] != fixture_id:
            continue
        if metadata["run"] != case.name:
            raise RuntimeError("Witness run differs from its case directory")
        journal = case / "witness.jsonl"
        if journal.resolve() != journal or not journal.is_file():
            raise RuntimeError(f"Missing or linked source witness for {case.name}")
        current[journal] = metadata
    return current


def witness_identity(journal):
    info = journal.lstat()
    if journal.resolve() != journal or not stat.S_ISREG(info.st_mode):
        raise RuntimeError(f"Expected unlinked regular witness {journal}")
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def reconcile(path):
    fixture_id = fixture()["id"]
    cases = current_cases(fixture_id)
    if not cases:
        raise RuntimeError("No external source witness")
    evidence = CorrectnessEvidence()
    summaries = app("verify", path)
    source_receipts = json.loads(
        pg(
            "SELECT coalesce(json_agg(json_build_array(o.id,o.customer_id,o.amount_cents,o.event_second,r.id)), '[]') "
            "FROM receipts r LEFT JOIN orders o ON o.id=r.first_id "
            "AND o.revision=1 AND NOT o.cancelled WHERE r.operation='live'"
        )
    )
    save(path / "source-receipts.json", source_receipts)
    identities = {journal: witness_identity(journal) for journal in cases}
    histories = [
        {"run": metadata["run"], "body": journal.read_text()}
        for journal, metadata in cases.items()
    ]
    result = evidence.check(
        "witness", replicas=summaries, receipts=source_receipts, histories=histories
    )
    if (
        fixture()["id"] != fixture_id
        or current_cases(fixture_id) != cases
        or any(
            witness_identity(journal) != before
            for journal, before in identities.items()
        )
    ):
        raise RuntimeError(
            "Source case inventory or witness changed during reconciliation"
        )
    save(path / "reconciled.json", result)
    return result["histories"]


def offset_fence(path):
    evidence = CorrectnessEvidence()
    ends = {}
    for topic in ["cdc.public.customers", "cdc.public.orders"]:
        raw = kafka(
            "/opt/kafka/bin/kafka-get-offsets.sh",
            "--bootstrap-server",
            "broker1:9092",
            "--topic",
            topic,
            "--time",
            "-1",
        )
        (path / (topic + "-ends.txt")).write_text(raw)
        ends[topic] = raw
    evidence.check("ends", ends=ends)

    def caught_up():
        rows = sql(
            "SELECT topic,partition,uniqExact(offset) AS positions,max(offset)+1 AS end FROM pipeline.cdc_history GROUP BY topic,partition"
        )
        if evidence.check("history", ends=ends, history=rows) is True:
            save(path / "clickhouse-positions.json", rows)
            return True
        return False

    wait(caught_up, 300)
    groups = {}
    for group in ["postgres-handoff-orders", "postgres-handoff-customers"]:
        raw = kafka(
            "/opt/kafka/bin/kafka-consumer-groups.sh",
            "--bootstrap-server",
            "broker1:9092",
            "--describe",
            "--group",
            group,
        )
        (path / (group + ".txt")).write_text(raw)
        groups[group] = raw
    save(path / "input-fence.json", evidence.check("groups", ends=ends, groups=groups))
