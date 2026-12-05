"""Recover an isolated ZFS clone, then export it with DuckDB's read-only API."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import resource
import time

import duckdb
import export_csv


def catalogue_metadata(connection):
    """Names-only persisted catalogue for the pinned 1.5.5 events workload."""
    if duckdb.__version__ != "1.5.5":
        raise RuntimeError("unsupported verification catalogue metadata version")
    queries = {
        "schemas": "SELECT schema_name FROM duckdb_schemas() WHERE database_name=current_database() AND NOT internal ORDER BY schema_name",
        "tables": "SELECT schema_name,table_name FROM duckdb_tables() WHERE database_name=current_database() AND NOT internal AND NOT temporary ORDER BY schema_name,table_name",
        "views": "SELECT schema_name,view_name FROM duckdb_views() WHERE database_name=current_database() AND NOT internal AND NOT temporary ORDER BY schema_name,view_name",
        "sequences": "SELECT schema_name,sequence_name FROM duckdb_sequences() WHERE database_name=current_database() AND NOT temporary ORDER BY schema_name,sequence_name",
        "functions": "SELECT schema_name,function_name,function_type FROM duckdb_functions() WHERE database_name=current_database() AND NOT internal ORDER BY schema_name,function_name,function_type",
        "types": "SELECT schema_name,type_name FROM duckdb_types() WHERE database_name=current_database() AND NOT internal ORDER BY schema_name,type_name",
    }
    catalogue = {
        "format": 1,
        "database": connection.execute("SELECT current_database()").fetchone()[0],
    }
    for kind, query in queries.items():
        rows = connection.execute(query).fetchall()
        if any(
            any(not isinstance(value, str) or not value for value in row)
            for row in rows
        ) or len(set(rows)) != len(rows):
            raise RuntimeError("ambiguous or unsupported persisted catalogue metadata")
        catalogue[kind] = [list(row) for row in rows]
    catalogue["empty"] = not any(catalogue[kind] for kind in queries)
    return catalogue


def require_known_catalogue(catalogue):
    if any(
        catalogue[kind]
        for kind in ("schemas", "views", "sequences", "functions", "types")
    ) or any(row[0] != "main" for row in catalogue["tables"]):
        raise RuntimeError(
            "unsupported persisted catalogue objects; retain native generation"
        )


parser = argparse.ArgumentParser()
parser.add_argument("mode", choices=("recover", "export"))
parser.add_argument("database", type=Path)
parser.add_argument("output", type=Path)
parser.add_argument("tables", nargs="*")
args = parser.parse_args()
if not re.fullmatch(
    r"/srv/ducklab/verify-[0-9a-f]{32}/events[.]duckdb", str(args.database)
):
    raise ValueError("only an independently named verification clone may be opened")
started = time.monotonic_ns()
with duckdb.connect(str(args.database), read_only=args.mode == "export") as connection:
    connection.execute("SET enable_progress_bar=false")
    connection.execute("SET threads=2")
    connection.execute("SET memory_limit='512MB'")
    catalogue = catalogue_metadata(connection)
    require_known_catalogue(catalogue)
    tables = [row[1] for row in catalogue["tables"]]
    if args.mode == "recover":
        connection.execute("CHECKPOINT")
    else:
        args.output.mkdir()
        for table in args.tables:
            if not re.fullmatch(r"live_[0-9a-f]{32}|events", table):
                raise ValueError("unexpected example-owned table")
            export_csv.copy_csv(connection, table, args.output / (table + ".csv"))

value = resource.getrusage(resource.RUSAGE_SELF)
print(
    json.dumps(
        {
            "mode": args.mode,
            "duckdb_version": duckdb.__version__,
            "source_sha256": {
                name: hashlib.sha256(path.read_bytes()).hexdigest()
                for name, path in {
                    "archive_guest.py": Path(__file__),
                    "export_csv.py": Path(export_csv.__file__),
                }.items()
            },
            "tables": tables,
            "catalogue": catalogue,
            "wall_ns": time.monotonic_ns() - started,
            "user_cpu_seconds": value.ru_utime,
            "system_cpu_seconds": value.ru_stime,
            "peak_rss_bytes": value.ru_maxrss * 1024,
            "native_process_io": Path("/proc/self/io").read_text(),
            "scope": "Guest-local native DuckDB process; kernel IO accounting is inside QEMU, not host physical IO. Writable recovery only touches a fresh clone; export uses a read-only connection.",
        }
    )
)
