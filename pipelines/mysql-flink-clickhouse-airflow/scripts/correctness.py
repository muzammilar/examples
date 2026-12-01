"""Source GTID/input fences, committed output barriers and exact ACK/body oracles."""

import json
import re
import uuid

from lab import ROOT, app, api, fixture, flink, kafka, mysql, save, sql, wait
from correctness_evidence import CorrectnessEvidence


def allow_writes():
    for table in ["orders", "customers"]:
        mysql(f"GRANT INSERT,UPDATE,DELETE ON orders.{table} TO 'app'@'%'")


def fence_writes():
    for table in ["orders", "customers"]:
        count = int(
            mysql(
                "SELECT COUNT(*) FROM information_schema.table_privileges WHERE "
                "GRANTEE=CONCAT(QUOTE('app'),'@',QUOTE('%')) AND TABLE_SCHEMA='orders' "
                f"AND TABLE_NAME='{table}' AND PRIVILEGE_TYPE IN ('INSERT','UPDATE','DELETE')"
            )
        )
        if count == 3:
            mysql(f"REVOKE INSERT,UPDATE,DELETE ON orders.{table} FROM 'app'@'%'")
        elif count != 0:
            raise RuntimeError(
                "Unexpected partial source write grants; inspect permission drift"
            )


def group_raw(group):
    return kafka(
        "/opt/kafka/bin/kafka-consumer-groups.sh",
        "--bootstrap-server",
        "broker1:9092",
        "--describe",
        "--group",
        group,
    )


def settle(path):
    # No actor may still be mutating when this cut is taken. Native permissions
    # fence accidental new requests; source errors are never inferred as rollbacks.
    evidence = CorrectnessEvidence(ROOT)
    save(
        path / "correctness-source.json",
        dict(source_sha256=evidence.pin[0], binary_sha256=evidence.pin[1]),
    )
    fence_writes()
    gtid = mysql("SELECT @@GLOBAL.gtid_executed")
    if not gtid or not re.fullmatch(r"[0-9a-fA-F:,-]+", gtid):
        raise RuntimeError("Missing or malformed source GTID set")
    # A persisted row coordinate may carry the GTID set preceding its current
    # transaction. A later native log signal makes the entire prior cut observable.
    signal = uuid.uuid4().hex
    mysql(
        f"INSERT INTO debezium_signal VALUES ('{signal}','log',JSON_OBJECT('message','source-fence {signal} at {{}}'))"
    )

    def source_flushed():
        rows = api("/connectors/margins/offsets")["offsets"]
        if len(rows) != 1:
            return False
        observed = rows[0]["offset"].get("gtids", "")
        if not re.fullmatch(r"[0-9a-fA-F:,-]+", observed):
            return False
        return mysql(f"SELECT GTID_SUBSET('{gtid}','{observed}')") == "1"

    wait(source_flushed, 120)
    save(
        path / "source-fence.json",
        {
            "gtid_before_log_signal": gtid,
            "causal_log_signal": signal,
            "offsets": api("/connectors/margins/offsets"),
        },
    )
    for group in ["margins-source-orders", "margins-source-customers"]:

        def caught_up():
            raw = group_raw(group)
            (path / (group + ".txt")).write_text(raw)
            return evidence.check("source-group", raw=raw, group=group)

        wait(caught_up, 180)

    job = json.loads((ROOT / "results/job.json").read_text())["id"]
    checkpoint = flink("/jobs/" + job + "/checkpoints")["latest"]["completed"]["id"]
    wait(
        lambda: flink("/jobs/" + job + "/checkpoints")["latest"]["completed"]["id"]
        > checkpoint,
        120,
    )
    run = uuid.uuid4().hex
    records = [r for r in app("fence", run, path) if r.get("event") == "fence"]
    ends = evidence.check("fence-records", records=records, id=run)

    def output_committed():
        raw = group_raw("mysql-margins-capture")
        (path / "output-group.txt").write_text(raw)
        return evidence.check("output-group", raw=raw, ends=ends)

    wait(output_committed, 180)
    for host in ["ch1", "ch2", "ch3"]:
        command = "SYSTEM SYNC REPLICA pipeline.margins_state"
        sql(command, host)
        rows = sql(
            f"SELECT partition,max(offset) AS last_offset,uniqExact(offset) AS copies FROM pipeline.history WHERE topic='margins.enriched' AND JSONExtractString(payload,'op')='barrier' AND JSONExtractString(payload,'id')='{run}' GROUP BY partition",
            host,
        )
        if not evidence.check("barriers", rows=rows, ends=ends):
            raise RuntimeError("Output barriers missing on " + host)
    partition_changes = sql(
        "SELECT count() AS n FROM (SELECT JSONExtractUInt(if(JSONExtractString(payload,'op')='d',JSONExtractRaw(payload,'before'),JSONExtractRaw(payload,'after')),'order_id') AS order_id,uniqExact(partition) AS n FROM pipeline.history WHERE topic='margins.enriched' AND JSONExtractString(payload,'op') IN ('c','u','d') GROUP BY order_id HAVING n!=1)"
    )[0]["n"]
    if int(partition_changes):
        raise RuntimeError(
            "An order changed Kafka partitions; offset versioning is invalid"
        )
    save(
        path / "output-fence.json",
        {
            "id": run,
            "records": records,
            "checkpoint_before_fence": checkpoint,
            "partition_changes": 0,
        },
    )


def reconcile(path):
    evidence = CorrectnessEvidence(ROOT)
    save(
        path / "correctness-source.json",
        dict(source_sha256=evidence.pin[0], binary_sha256=evidence.pin[1]),
    )
    bodies = [
        r for r in app("verify", uuid.uuid4().hex, path) if r.get("event") == "verified"
    ]
    receipts = json.loads(
        mysql(
            "SELECT COALESCE(JSON_ARRAYAGG(JSON_ARRAY(id,operation,first_id,last_id,affected)),JSON_ARRAY()) FROM receipts"
        )
    )
    inserted = json.loads(
        mysql(
            "SELECT COALESCE(JSON_ARRAYAGG(JSON_ARRAY(r.id,o.id,o.customer_id,o.amount_cents,o.cost_cents,o.event_second)),JSON_ARRAY()) FROM receipts r JOIN orders o ON r.first_id=o.id WHERE r.operation='live'"
        )
    )
    report = evidence.check(
        "reconcile",
        fixture=fixture()["id"],
        replicas=bodies,
        receipts=receipts,
        inserted=inserted,
    )
    save(path / "reconciled.json", report)
    return report["replicas"]
