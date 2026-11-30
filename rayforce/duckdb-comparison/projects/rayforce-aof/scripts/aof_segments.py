"""Native rotation/reopen and controlled sealed-file loss, with an external oracle."""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import resource
import time
import uuid

import aof
import aof_evidence
import experiment as bench
import ingestion
from journal_restore import archive_compressibility
from journal_tail import native_job, require_empty_project


def require_complete(proof):
    segment_evidence("witness", rows=proof["acknowledged"], proof=proof)


def require_tail_loss(proof, first_lsn, rows):
    segment_evidence("witness", rows=rows, proof=proof, first_lost=first_lsn)


def segment_evidence(kind, **request):
    data = json.dumps({"kind": kind, **request}, allow_nan=False).encode()
    return aof_evidence.run("segment-evidence", data=data)


def segment_files(directory):
    return aof_evidence.run("segment-files", directory)


def segment_inventory(directory, rows):
    return aof_evidence.run("segment-inventory", directory, rows)


def segment_outcome(stage, mode, fault, *, rows, exit_code, original, before):
    return segment_evidence(
        "outcome",
        fault=fault,
        mode=mode,
        rows=rows,
        status=aof.native_status(stage, mode),
        exit_code=exit_code,
        original=original,
        before=before,
        after=segment_files(stage / "state"),
    )


def fault_edit(segments, fault, rows, size):
    if fault == "tail-trailer":
        return {"file": segments[-1].name, "appended_hex": "010203"}
    if fault == "missing-tail":
        tail = segments[-1]
        return {"file": tail.name, "deleted_acknowledged_records": rows - int(tail.stem)}
    if fault != "sealed-crc":
        raise ValueError("unknown segment fault: " + fault)
    middle = segments[len(segments) // 2]
    with middle.open("rb") as stream:
        length, _ = aof.HEADER.unpack(stream.read(aof.HEADER.size))
        payload = stream.read(size)
    if length != size or payload != aof.payload(int(middle.stem), size):
        raise RuntimeError("controlled sealed-record fixture differs")
    return {
        "file": middle.name,
        "offset": aof.HEADER.size + size - 1,
        "old_byte": payload[-1],
        "new_byte": payload[-1] ^ 1,
        "bits_changed": 1,
    }


def run():
    aof_evidence.preflight()
    rows = bench.integer("AOF_ROWS", 10000, 300, 1000000)
    size = bench.integer("AOF_BYTES", 1024, 64, 1024**2)
    limit = bench.integer("AOF_SEGMENT_LIMIT", 67108864, 4096, 256 * 1024**2)
    if rows * size > 512 * 1024**2 or limit * 3 > rows * size:
        raise ValueError(
            "require <=512 MiB payload and at least three segments; use make test-aof-segments"
        )
    require_empty_project()
    root = bench.RESULTS / "aof-segments" / uuid.uuid4().hex
    root.mkdir(parents=True)
    started, cpu = time.monotonic_ns(), time.process_time_ns()
    tracked = [
        Path(__file__),
        Path(aof_evidence.__file__),
        *aof_evidence.SOURCES,
        *[
            bench.ROOT / name
            for name in (
                'projects/rayforce-aof/scripts/aof.py',
                'projects/rayforce-journal/scripts/journal_tail.py',
                'projects/rayforce-journal/scripts/journal_volume.py',
                'projects/rayforce-journal/scripts/journal_restore.py',
                'scripts/experiment.py',
                "analytics-workload/cpp/aof.cpp",
                "analytics-workload/python/measure_aof.py",
                "docker/Dockerfile",
            )
        ],
        *sorted([*bench.ROOT.glob("docker-compose*.yml"), *(bench.ROOT / "deploy/compose").glob("docker-compose*.yml")]),
    ]
    ingestion.save(
        root / "environment.json",
        {
            "utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "source_sha256": {
                str(p.relative_to(bench.ROOT)): hashlib.sha256(
                    p.read_bytes()
                ).hexdigest()
                for p in tracked
            },
            "sources": json.loads((bench.ROOT / "config/sources.json").read_text()),
            "host": list(os.uname()),
            "cpu_model": bench.capture(
                ["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"], text=True
            ).strip()
            if os.uname().sysname == "Darwin"
            else "Unresolved; supply native CPU inventory",
            "docker_info": json.loads(
                bench.capture(["docker", "info", "--format", "{{json .}}"], text=True)
            ),
            "config": {
                "rows": rows,
                "payload_bytes": size,
                "segment_limit_bytes": limit,
                "explicit_commit_batch": 100,
            },
            "expected": {
                "healthy_and_backup": "every committed body/LSN survives reopen and scan",
                "known_tail_trailer": "open discards only the known uncommitted three-byte suffix",
                "sealed_crc_damage": "full scan rejects corrupt committed segment; open is not a full scan",
                "deleted_tail": "single-copy records are lost; witness must reject before further writes; intact backup restores all",
            },
            "scope": "Fenced offline logical file edits/deletion on independent copies, not process/power/device faults or live availability; this does not qualify the known failing single-tail integrity contract",
        },
    )
    jobs, observations = {}, {}

    def job(name, mode, source=None):
        stage = root / name
        state = stage / "state"
        if source is None:
            state.mkdir(parents=True)
        else:
            aof.clone(source, state)
        jobs[name] = native_job(stage, aof_mode=mode)
        return state

    def observe(state, fault, mode, original, before):
        return segment_outcome(
            state.parent,
            mode,
            fault,
            rows=rows,
            exit_code=jobs[state.parent.name]["exit_code"],
            original=original,
            before=before,
        )

    try:
        seed = job("seed", "seed")
        if jobs["seed"]["exit_code"] or aof.native_status(root / "seed", "open") != [
            0,
            rows,
        ]:
            raise RuntimeError("native rotating seed failed")
        receipts = [
            int(line.split("\t")[1])
            for line in (root / "seed/native.log").read_text().splitlines()
            if line.startswith("ACK\t")
        ]
        expected = list(range(100, rows + 1, 100)) + ([rows] if rows % 100 else [])
        if receipts != expected:
            raise RuntimeError("committed range receipts differ")
        witness = root / "witness.json"
        ingestion.save(
            witness,
            {
                "acknowledged_prefix": rows,
                "bytes_per_payload": size,
                "committed_range_ends": receipts,
                "payload_sha256_by_lsn": [
                    hashlib.sha256(aof.payload(i, size)).hexdigest()
                    for i in range(rows)
                ],
            },
        )
        inventory = observations["inventory"] = segment_inventory(seed, rows)
        original = inventory["files"]
        segments = [seed / name for name in original]
        for mode in ("open", "scan"):
            state = job("healthy-" + mode, mode, seed)
            observe(state, "healthy", mode, original, original)
            if mode == "scan":
                proof = aof.scan_proof(state / "aof-export.tsv", rows, size, witness)
                require_complete(proof)
                observations["healthy_scan"] = proof
        # Prepare isolated changes only after native seed has exited and its Linux
        # volume is exported. The untouched source is never edited.
        for fault in ("tail-trailer", "sealed-crc", "missing-tail"):
            damaged = root / (fault + "-input")
            aof.clone(seed, damaged)
            edit = fault_edit(segments, fault, rows, size)
            target = damaged / edit["file"]
            if fault == "tail-trailer":
                with target.open("ab") as stream:
                    stream.write(bytes.fromhex(edit["appended_hex"]))
                    stream.flush()
                    os.fsync(stream.fileno())
            elif fault == "sealed-crc":
                with target.open("r+b") as stream:
                    stream.seek(edit["offset"])
                    stream.write(bytes([edit["new_byte"]]))
                    stream.flush()
                    os.fsync(stream.fileno())
            else:
                target.unlink()
                descriptor = os.open(damaged, os.O_RDONLY)
                try:
                    os.fsync(descriptor)
                finally:
                    os.close(descriptor)
            before = segment_files(damaged)
            cell = observations[fault] = {"fault": edit, "input_files": before}
            for mode in ("scan", "open"):
                state = job(fault + "-" + mode, mode, damaged)
                observation = cell[mode] = observe(state, fault, mode, original, before)
                if mode == "open" or fault == "sealed-crc":
                    continue
                proof = aof.scan_proof(state / "aof-export.tsv", rows, size, witness)
                observation["proof"] = proof
                if fault == "missing-tail":
                    require_tail_loss(proof, inventory["tail_first_lsn"], rows)
                    observation["witness_rejected"] = True
                else:
                    require_complete(proof)
            if segment_files(damaged) != before:
                raise RuntimeError(
                    "fault source changed during independent observations"
                )
        restored = job("intact-backup", "scan", seed)
        observe(restored, "intact-backup", "scan", original, original)
        proof = aof.scan_proof(restored / "aof-export.tsv", rows, size, witness)
        require_complete(proof)
        if segment_files(seed) != original:
            raise RuntimeError("original native source changed")
        observations["backup"] = proof
        require_empty_project()
        usage = resource.getrusage(resource.RUSAGE_SELF)
        result = {
            "diagnostic_passed": True,
            "original_integrity_failures_still_open": True,
            "observations": observations,
            "native_jobs": jobs,
            "compression": archive_compressibility(segments),
            "witness_sha256": hashlib.sha256(witness.read_bytes()).hexdigest(),
            "controller": {
                "wall_ns": time.monotonic_ns() - started,
                "cpu_ns": time.process_time_ns() - cpu,
                "peak_rss_bytes": usage.ru_maxrss
                * (1 if os.uname().sysname == "Darwin" else 1024),
            },
            "scope": "Observed expected loss after deleting an acknowledged single-copy tail; external witness rejects and untouched backup restores. Native open checks only the tail, not every sealed segment. No silent-loss integrity qualification or live crash claim.",
        }
        ingestion.save(root / "result.json", result)
        print("Native AOF segment diagnostic passed:", root, flush=True)
        return root
    except Exception as error:
        ingestion.save(root / "failure.json", {"passed": False, "error": repr(error)})
        raise


if __name__ == "__main__":
    bench.RESULTS.mkdir(exist_ok=True)
    with (bench.RESULTS / "controller.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run()
