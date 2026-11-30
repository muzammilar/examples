"""Controlled append between native rewrite staging and COMMIT."""

import re

import duckdb_maintenance as maintenance
from duckdb_rejections import connection_sql


SEED_ROWS = 100000
APPEND_ROWS = 10000
ROWS = SEED_ROWS + APPEND_ROWS
CUSTOMERS = 10000


def artifacts(table):
    if not re.fullmatch(r"duck_compact_[0-9a-f]{32}", table):
        raise ValueError("fresh owned table identifier required")
    qualified = "lake.lab." + table
    connect = connection_sql()

    def copy(query, name):
        return f"COPY ({query}) TO '/results/{name}.json' (FORMAT JSON, ARRAY true);\n"

    def state(name, rows):
        return copy(
            maintenance.oracle_query(qualified, rows, CUSTOMERS), name + "-rows"
        ) + copy(
            f"SELECT metadata_location,metadata::JSON AS metadata FROM iceberg_load_table_response('{qualified}')",
            name + "-catalog",
        )

    seed = (
        connect
        + f"CREATE SCHEMA IF NOT EXISTS lake.lab; CREATE TABLE {qualified} (event_id BIGINT,customer_id INTEGER,amount_cents BIGINT,payload_sha256 VARCHAR) WITH ('format-version'='2');\n"
    )
    for lo in range(0, SEED_ROWS, APPEND_ROWS):
        seed += f"INSERT INTO {qualified} SELECT i,CAST(i%{CUSTOMERS} AS INTEGER),i%10000+1,sha256(CAST(i AS VARCHAR)) FROM range({lo},{lo + APPEND_ROWS}) t(i);\n"
        seed += copy(
            f"SELECT {lo} AS first_id,{lo + APPEND_ROWS} AS end_id", f"ack-{lo}"
        )
    seed += state("before", SEED_ROWS)
    seed += copy(
        "SELECT name,value FROM duckdb_settings() WHERE name IN ('threads','memory_limit','max_temp_directory_size','http_timeout','http_retries','http_retry_wait_ms','http_retry_backoff','http_keep_alive') ORDER BY name",
        "client-settings",
    )
    rewrite = f"CALL iceberg_rewrite_data_files('{qualified}',target_file_size_bytes=>134217728,min_input_files=>2);\n"
    staged = connect + "BEGIN;\n" + rewrite + state("staged", SEED_ROWS)
    staged += copy("SELECT true AS staged", "stage-ready")
    append = (
        connect
        + f"INSERT INTO {qualified} SELECT i,CAST(i%{CUSTOMERS} AS INTEGER),i%10000+1,sha256(CAST(i AS VARCHAR)) FROM range({SEED_ROWS},{ROWS}) t(i);\n"
    )
    append += copy(f"SELECT {SEED_ROWS} AS first_id,{ROWS} AS end_id", "ack-append")
    append += state("appended", ROWS)
    # A separate process checks the published state while the staged rewrite's
    # transaction remains open; no writer is stopped to force the stale commit.
    observer = connect + state("observer", ROWS)
    after = connect + state("after-conflict", ROWS)
    retry = connect + rewrite + state("replanned", ROWS)
    retry += f"SET VARIABLE conflict_files=(SELECT list(file_path) FROM iceberg_metadata('{qualified}') WHERE status <> 'DELETED' AND content='DATA');\n"
    retry += copy(
        "SELECT file_name,file_size_bytes,num_rows,footer_size FROM parquet_file_metadata(getvariable('conflict_files'))",
        "data-files",
    )
    retry += copy(
        "SELECT count(*) AS column_chunks,sum(total_compressed_size) AS compressed_bytes,sum(total_uncompressed_size) AS uncompressed_bytes FROM parquet_metadata(getvariable('conflict_files'))",
        "compression",
    )
    shell = """#!/bin/sh
set -u
run_cli() {
  duckdb -batch -bail -json :memory: < "/results/$1.sql" > "/results/$1-stdout.log" 2> "/results/$1-stderr.log"
  native_code=$?
  printf '%s\\n' "$native_code" > "/results/$1-exit.txt"
  return "$native_code"
}
run_cli seed || exit 1
(
  {
    cat /results/stage.sql
    # The host controller also bounds the complete sequence to 120 seconds.
    count=0
    while ! test -f /results/commit-release; do
      count=$((count+1)); test "$count" -lt 600 || exit 1
      sleep .1
    done
    printf 'COMMIT;\\n'
  } | duckdb -batch -bail -json :memory: > /results/rewrite-stdout.log 2> /results/rewrite-stderr.log
  native_code=$?
  printf '%s\\n' "$native_code" > /results/rewrite-exit.txt
) &
rewrite_pid=$!
count=0
while ! test -f /results/stage-ready.json; do
  test ! -f /results/rewrite-exit.txt || exit 1
  count=$((count+1)); test "$count" -lt 600 || exit 1
  sleep .1
done
run_cli append || exit 1
run_cli observer || exit 1
printf 'commit\\n' > /results/commit-release
wait "$rewrite_pid" || exit 1
# A definite conflict must reach the native client, rather than silently losing
# the append or pretending the stale rewrite committed.
test "$(cat /results/rewrite-exit.txt)" -eq 1 || exit 1
run_cli after || exit 1
run_cli replan || exit 1
printf 'complete\\n' > /results/native-complete
while ! test -f /results/native-finish; do sleep .1; done
"""
    return {
        "seed.sql": seed,
        "stage.sql": staged,
        "append.sql": append,
        "observer.sql": observer,
        "after.sql": after,
        "replan.sql": retry,
        "run.sh": shell,
    }


def verify(root, rows):
    return maintenance.verify_native(
        root, "verify-conflicts", rows=rows, seed_rows=SEED_ROWS, append_rows=APPEND_ROWS
    )
