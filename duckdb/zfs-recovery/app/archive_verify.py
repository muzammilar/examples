"""Read back retained native generations before the lab's volumes are deleted."""

import csv
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import shlex
import re
import subprocess
import signal
import traceback
import time
import uuid

import history
import lab


PROCESS_PROBE = r"""import json
import os
import re
import signal
import time
from pathlib import Path


def is_archive_helper(argv):
    legacy = len(argv) > 1 and argv[1].startswith('/tmp/ducklab-archive-')
    native = argv and re.fullmatch(r'/tmp/ducklab-archive-[0-9a-f]{32}/ducklab-archive', argv[0])
    return legacy or bool(native)


def observe(pid):
    process = Path('/proc') / str(pid)
    try:
        # The executable name can itself contain a closing parenthesis and spaces.
        fields = process.joinpath('stat').read_bytes().rsplit(b') ', 1)[1].split()
        cmdline = process.joinpath('cmdline').read_bytes()
    except (FileNotFoundError, ProcessLookupError):
        return None
    argv = cmdline.removesuffix(b'\0').split(b'\0') if cmdline else []
    return {'pid': pid, 'start_ticks': fields[19].decode(), 'state': fields[0].decode(),
            'argv': [os.fsdecode(arg) for arg in argv]}


def stop_helper(before):
    pid = before['pid']
    try:
        descriptor = os.pidfd_open(pid)
    except ProcessLookupError:
        return None
    try:
        current = observe(pid)
        if current is None:
            return None
        if current['start_ticks'] != before['start_ticks'] or current['argv'] != before['argv']:
            raise RuntimeError('native helper identity changed')
        try:
            signal.pidfd_send_signal(descriptor, signal.SIGTERM)
        except ProcessLookupError:
            return None
    finally:
        os.close(descriptor)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        after = observe(pid)
        if after is None or after['start_ticks'] != before['start_ticks'] or after['state'] == 'Z':
            return {'before': before, 'after': after, 'signal': 'SIGTERM via pidfd'}
        time.sleep(.1)
    raise RuntimeError('native helper failed to stop')


records = [value for process in Path('/proc').glob('[0-9]*') if (value := observe(int(process.name)))]
if not records:
    raise RuntimeError('native process listing unavailable')
helpers = [value for value in records if is_archive_helper(value['argv'])]
servers = [value for value in records if value['argv'][1:2] == ['/opt/ducklab/server.py']]
selected = [value for value in helpers if value['argv'] == expected]
if len(selected) > 1:
    raise RuntimeError('ambiguous native helper identity')
actions = []
if terminate:
    for value in selected:
        if action := stop_helper(value):
            actions.append(action)
print(json.dumps({'helpers': helpers, 'servers': servers, 'termination': actions,
                  'healthy_proc_listing': True, 'expected': expected, 'fenced': terminate}))
"""


def native_processes(node, expected=None, terminate=False):
    code = (
        "expected="
        + repr(expected)
        + ";terminate="
        + repr(terminate)
        + "\n"
        + PROCESS_PROBE
    )
    return json.loads(
        lab.ssh(node, shlex.join(["/opt/venv/bin/python", "-c", code]), timeout=20)
    )


def fences():
    observations = {}
    for node in lab.NODES:
        processes = native_processes(node)
        pid = lab.ssh(node, "systemctl show ducklab.service -p MainPID --value")
        active = lab.ssh(node, "systemctl is-active ducklab.service || true")
        if (
            pid != "0"
            or active != "inactive"
            or processes["helpers"]
            or processes["servers"]
        ):
            raise RuntimeError("native owner or archive helper remains active: " + node)
        observations[node] = {
            "main_pid": pid,
            "service": active,
            "processes": processes,
            "boot_id": lab.ssh(node, "cat /proc/sys/kernel/random/boot_id"),
        }
    return {"passed": True, "nodes": observations}


def captured_ssh(root, label, node, command, timeout=120, *, native_argv=None):
    """Preserve the actual owned-guest reply before parsing metadata or JSON."""
    if not re.fullmatch(r"[a-z0-9-]+", label):
        raise ValueError("invalid native capture label")

    def record(stdout, stderr, returncode, *, timed_out=False):
        evidence = {
            "returncode": returncode,
            "utc_ns": time.time_ns(),
            "node": node,
            "ssh_command": command,
            "native_argv": native_argv,
            "timed_out": timed_out,
        }
        for channel, body in (("stdout", stdout), ("stderr", stderr)):
            if body is None:
                evidence[channel + "_available"] = False
                continue
            path = root / ("native-ssh-" + label + "." + channel)
            with path.open("xb") as stream:
                stream.write(body)
                stream.flush()
                os.fsync(stream.fileno())
            evidence[channel + "_file"] = path.name
            evidence[channel + "_sha256"] = hashlib.sha256(body).hexdigest()
        directory = os.open(root, os.O_RDONLY)
        try:
            os.fsync(directory)
        finally:
            os.close(directory)
        history.save(root / ("native-ssh-" + label + ".json"), evidence)

    try:
        result = subprocess.run(
            lab.ssh_args(node, command), capture_output=True, timeout=timeout
        )
    except subprocess.TimeoutExpired as original:
        try:
            record(original.stdout, original.stderr, None, timed_out=True)
        except BaseException as preservation:
            original.add_note(
                "Preserving native SSH timeout also failed: " + repr(preservation)
            )
        raise
    record(result.stdout, result.stderr, result.returncode)
    if result.returncode:
        raise RuntimeError(
            f"{node} exit={result.returncode}: {command}\n{result.stdout.decode()[-500:]}\n{result.stderr.decode()[-3000:]}"
        )
    return result.stdout


def native_job(
    root,
    token,
    mode,
    arguments,
    timeout=600,
    *,
    as_lab=False,
    guest_boot_id=None,
    readonly_clone=None,
):
    if mode not in ("recover", "export"):
        raise ValueError("unexpected native archive job mode")
    if as_lab:
        if guest_boot_id is None or str(uuid.UUID(guest_boot_id)) != guest_boot_id:
            raise ValueError("native job needs its pinned guest boot ID")
        if readonly_clone is not None and not re.fullmatch(
            r"ducklab/verify-[0-9a-f]{32}", readonly_clone
        ):
            raise ValueError("unexpected native readonly clone")
    history.save(
        root / ("native-job-" + token + "-" + mode + ".json"),
        {
            "argv": arguments,
            "utc_ns": time.time_ns(),
            **(
                {
                    "run_as": "lab",
                    "guest_boot_id": guest_boot_id,
                    "readonly_clone": readonly_clone,
                }
                if as_lab
                else {}
            ),
        },
    )
    try:
        if as_lab:
            # No sudo wrapper: /proc argv must equal the recorded helper argv.
            gate = (
                "set -eu\n"
                'test "$(cat /proc/sys/kernel/random/boot_id)" = '
                + shlex.quote(guest_boot_id)
                + "\n"
                'test "$(systemctl show ducklab.service -p MainPID --value)" = 0\n'
                'test "$(systemctl is-active ducklab.service || true)" = inactive\n'
            )
            if readonly_clone is not None:
                mount = "/srv/ducklab/" + readonly_clone.split("/", 1)[1]
                gate += (
                    f"mount_info=$(findmnt -n -o SOURCE,FSTYPE,VFS-OPTIONS -T {shlex.quote(mount)})\n"
                    "set -- $mount_info\n"
                    'test "$#" -eq 3\n'
                    f'test "$1" = {shlex.quote(readonly_clone)}\n'
                    'test "$2" = zfs\n'
                    'case ",$3," in *,ro,*) ;; *) exit 1 ;; esac\n'
                )
            result = subprocess.run(
                lab.SSH + ["lab@primary", gate + "exec " + shlex.join(arguments)],
                capture_output=True,
                text=True,
                timeout=timeout,
            )
            history.save(
                root / ("native-ssh-" + token + "-" + mode + ".json"),
                {
                    "returncode": result.returncode,
                    "stdout": result.stdout,
                    "stderr": result.stderr,
                },
            )
            if result.returncode:
                raise RuntimeError(
                    "unprivileged native helper failed: " + result.stderr
                )
            return json.loads(result.stdout)
        return json.loads(
            captured_ssh(
                root,
                token + "-" + mode,
                "primary",
                shlex.join(arguments),
                timeout=timeout,
                native_argv=arguments,
            ).decode()
        )
    except BaseException as error:
        failure = {"error": traceback.format_exc(), "argv": arguments}
        if as_lab:
            for name in ("stdout", "stderr"):
                value = getattr(error, name, None)
                if isinstance(value, bytes):
                    value = value.decode("utf-8", errors="replace")
                if value is not None:
                    failure[name] = value
        try:
            failure["fencing"] = native_processes("primary", arguments, terminate=True)
        except BaseException:
            failure["fencing_error"] = traceback.format_exc()
        history.save(root / ("native-failure-" + token + "-" + mode + ".json"), failure)
        raise


def transfer(source, destination):
    command = [
        "scp",
        "-q",
        "-i",
        "/keys/id_ed25519",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "LogLevel=ERROR",
        "-P",
        "2222",
        source,
        destination,
    ]
    subprocess.run(command, check=True, timeout=300)


def native_clone_exports(root, dataset, tables, *, native_runtime=None):
    if native_runtime is not None:
        import archive_native

        processes = native_processes("primary")
        if processes["helpers"] or processes["servers"]:
            raise RuntimeError(
                "native archive requires the old primary and helpers fenced"
            )
        result = archive_native.clone_exports(
            root, dataset, tables, native_runtime, job=native_job, transfer=transfer
        )
        processes = native_processes("primary")
        if processes["helpers"] or processes["servers"]:
            raise RuntimeError("native helper or old primary server remains active")
        return result
    token = uuid.uuid4().hex
    snapshot = dataset + "@verify-" + token
    clone = "ducklab/verify-" + token
    path = "/srv/ducklab/verify-" + token + "/events.duckdb"
    output = "/tmp/ducklab-export-" + token
    local_output = root / token
    local_output.mkdir()
    helper_directory = "/tmp/ducklab-archive-" + token
    lab.ssh("primary", "install -d -o lab -g lab " + helper_directory)
    for module in ("archive_guest.py", "export_csv.py"):
        transfer(
            "/opt/lab/app/" + module, "lab@primary:" + helper_directory + "/" + module
        )
    helper = helper_directory + "/archive_guest.py"
    lab.ssh(
        "primary",
        f"zfs snapshot {snapshot}; zfs clone -o readonly=off {snapshot} {clone}",
    )
    recovered = native_job(
        root,
        token,
        "recover",
        ["/opt/venv/bin/python", helper, "recover", path, output],
    )
    if set(recovered["tables"]) != set(tables):
        raise RuntimeError(
            "unwitnessed native tables in " + dataset + ": " + repr(recovered["tables"])
        )
    lab.ssh("primary", "zfs set readonly=on " + clone)
    captured_ssh(
        root,
        token + "-properties",
        "primary",
        shlex.join(
            [
                "zfs",
                "get",
                "-Hp",
                "-o",
                "name,property,value",
                "guid,origin,readonly,mountpoint,mounted",
                dataset,
                snapshot,
                clone,
            ]
        ),
    )
    exported = native_job(
        root,
        token,
        "export",
        ["/opt/venv/bin/python", helper, "export", path, output, *tables],
    )
    expected_sources = {
        name: hashlib.sha256((Path(__file__).parent / name).read_bytes()).hexdigest()
        for name in ("archive_guest.py", "export_csv.py")
    }
    for observation in (recovered, exported):
        if (
            observation["source_sha256"] != expected_sources
            or observation["duckdb_version"] != lab.duckdb.__version__
        ):
            raise RuntimeError(
                "actual guest helper/engine differs from controller artifacts"
            )
    files = {}
    for table in tables:
        target = local_output / (table + ".csv")
        transfer("lab@primary:" + output + "/" + table + ".csv", str(target))
        with target.open("rb") as stream:
            os.fsync(stream.fileno())
        files[table] = target
    return files, {
        "dataset": dataset,
        "snapshot": snapshot,
        "read_only_clone": clone,
        "native_recovery": recovered,
        "native_export": exported,
        "scope": "Original retained dataset is never opened writable. Only a fresh clone is recovered/checkpointed, then exported read-only. Clone/snapshot retained through teardown; this is not an independent backup.",
    }


def standby_export(root):
    path = root / "promoted-standby.csv"
    with lab.connect("standby") as connection, path.open("x", newline="") as stream:
        result = connection.execute(
            "CALL quack_query('quack:standby:9494','SELECT * FROM events ORDER BY event_id',token := 'local-lab-token',disable_ssl := true)"
        )
        writer = csv.writer(stream)
        writer.writerow([column[0] for column in result.description])
        while rows := result.fetchmany(2048):
            writer.writerows(rows)
        stream.flush()
        os.fsync(stream.fileno())
    return path


def main():
    archive_mode = os.environ.get("ARCHIVE_RUNTIME", "python")
    if archive_mode not in ("python", "cpp"):
        raise ValueError("ARCHIVE_RUNTIME must be python or cpp")
    root = lab.RESULTS / ("archive-verification-" + uuid.uuid4().hex)
    root.mkdir()
    sources = (
        "archive_verify.py",
        "archive_guest.py",
        "export_csv.py",
        "history.py",
        "lab.py",
    )
    started = {"utc_ns": time.time_ns()}
    if history.native_enabled():
        sources += ("history_native.py",)
        started["history_runtime"] = "cpp"
    if archive_mode == "cpp":
        sources += ("archive_native.py", "archive_runtime.py")
        started["archive_runtime"] = archive_mode
    started["source_sha256"] = {
        name: hashlib.sha256((Path(__file__).parent / name).read_bytes()).hexdigest()
        for name in sources
    }
    producer = os.environ.get("DUCKLAB_ARCHIVE_PRODUCER_IMAGE")
    if producer:
        started["producer_image"] = {
            "id": producer,
            "source_sha256": {name: hashlib.sha256((Path(__file__).parent / name).read_bytes()).hexdigest() for name in (
                "archive_verify.py", "archive_guest.py", "export_csv.py", "history.py", "lab.py", "history_native.py"
            )},
        }
    history.save(root / "started.json", started)
    try:
        runtime = history.runtime_proof()
        if runtime is not None:
            history.save(root / "history-runtime.json", runtime)
        for node in lab.NODES:
            observed = native_processes(node)
            history.save(root / (node + "-native-processes-before.json"), observed)
            if observed["helpers"] or (node == "primary" and observed["servers"]):
                raise RuntimeError(
                    "an earlier helper or old-primary server must be fenced before export: "
                    + node
                )
        witnesses = history.witness_hashes(lab.RESULTS)
        rows = lab.integer("ROWS", 2000000)
        history.verify_replica_witnesses(lab.RESULTS, rows)
        if (
            lab.ssh("primary", "systemctl show ducklab.service -p MainPID --value")
            != "0"
            or lab.ssh("primary", "systemctl is-active ducklab.service || true")
            != "inactive"
        ):
            raise RuntimeError("the old primary's writable server must remain fenced")
        lab.ssh("standby", "test -f /var/lib/ducklab-promoted")
        clone_exports = native_clone_exports
        import_pool = "if ! zpool list ducklab >/dev/null 2>&1; then zpool import -d /dev/disk/by-id ducklab; fi"
        if archive_mode == "cpp":
            import archive_native
            import archive_runtime

            runtime = archive_runtime.prepare(root)
            archive_native.root_command(runtime, import_pool)
            clone_exports = partial(native_clone_exports, native_runtime=runtime)
        else:
            lab.ssh("primary", import_pool)
        lab.healthy_pool("primary")
        raw = (
            captured_ssh(
                root,
                "dataset-guids",
                "primary",
                "zfs get -Hpr -o name,value guid ducklab",
            )
            .decode()
            .strip()
        )
        datasets = {
            name: guid
            for line in raw.splitlines()
            for name, guid in [line.split()]
            if "@" not in name
            and (name == "ducklab/data" or name.startswith("ducklab/retained-data-"))
        }
        groups = {}
        for path in sorted((lab.RESULTS / "live").glob("*/generation.json")):
            guid = json.loads(path.read_text())["dataset_guid"]
            selected = [
                name for name, candidate in datasets.items() if candidate == guid
            ]
            if len(selected) != 1:
                raise RuntimeError(
                    "historical dataset missing or ambiguous: " + path.parent.name
                )
            groups.setdefault(selected[0], []).append(path.parent)
        case_reports, native, csv_files = [], [], {}
        # Inventory every retained generation, not only those with UUID manifests.
        # An unknown nonempty generation cannot be silently discarded at cleanup.
        inventory = {
            node: captured_ssh(
                root,
                "generation-inventory-" + node,
                node,
                "zfs list -Hp -o name,guid,used,mountpoint,mounted -r ducklab; find /srv/ducklab -name events.duckdb -o -name events.duckdb.wal",
            )
            .decode()
            .strip()
            for node in lab.NODES
        }
        disk_guid = json.loads((lab.RESULTS / "disk-test.json").read_text())[
            "dataset_guid"
        ]
        disk_datasets = [name for name, guid in datasets.items() if guid == disk_guid]
        if len(disk_datasets) != 1:
            raise RuntimeError("retained disk-test dataset missing")
        groups.setdefault(disk_datasets[0], [])
        for dataset, cases in groups.items():
            tables = [
                json.loads((case / "config.json").read_text())["table"]
                for case in cases
            ]
            # The legacy disk workload shares the generation containing the
            # latest continuous crash case; its original ACKs must survive too.
            disk_generation = datasets[dataset] == disk_guid
            if disk_generation:
                tables.append("events")
            files, observation = clone_exports(root, dataset, tables)
            native.append(observation)
            for case in cases:
                config = json.loads((case / "config.json").read_text())
                proof = history.reconcile(files[config["table"]], case, config)
                expected = json.loads((case / "result.json").read_text())["proof"]
                if proof != {
                    key: value for key, value in expected.items() if key != "gzip1"
                }:
                    raise RuntimeError("historical body differs: " + case.name)
                case_reports.append(
                    {
                        "case": case.name,
                        "proof": proof,
                        "configuration_failed": (
                            case / "configuration-drift.json"
                        ).exists(),
                    }
                )
                csv_files[case.name] = str(files[config["table"]].relative_to(root))
            if disk_generation:
                disk = history.reconcile_legacy(
                    files["events"],
                    lab.RESULTS,
                    ["disk"],
                    lab.integer("CUSTOMERS", 10000),
                )
                if disk["rows_verified"] != rows:
                    raise RuntimeError(
                        "disk workload lost rows during later operations"
                    )
                case_reports.append({"case": "legacy-disk", "proof": disk})
                csv_files["legacy-disk"] = str(files["events"].relative_to(root))
        for dataset in sorted(set(datasets) - set(groups) - {"ducklab/data"}):
            mount = "/srv/ducklab/" + dataset.split("/", 1)[1]
            has_database = lab.ssh(
                "primary",
                "if test -f "
                + mount
                + "/events.duckdb; then echo present; else echo empty; fi",
            )
            if has_database == "present":
                files, observation = clone_exports(root, dataset, [])
                native.append(observation)
            else:
                native.append(
                    {
                        "dataset": dataset,
                        "database": "absent",
                        "scope": "Empty retained generation inventoried; no DuckDB body to reconcile.",
                    }
                )
        standby_retained = lab.ssh(
            "standby",
            "find /srv/ducklab -path '*/retained-data-*/events.duckdb' -print",
        )
        if standby_retained:
            raise RuntimeError(
                "unwitnessed retained standby database: " + standby_retained
            )
        source_files, observation = clone_exports(root, "ducklab/data", ["events"])
        native.append(observation)
        source = history.reconcile_legacy(
            source_files["events"],
            lab.RESULTS,
            ["seed", "live", "fault"],
            lab.integer("CUSTOMERS", 10000),
            error_labels=["fault"],
        )
        csv_files["fenced-primary-source"] = str(
            source_files["events"].relative_to(root)
        )
        labels = ["seed", "live", "fault", "promoted"]
        if list(lab.RESULTS.glob("benchmark-*.jsonl")):
            labels.append("benchmark")
        destination = history.reconcile_legacy(
            standby_export(root),
            lab.RESULTS,
            labels,
            lab.integer("CUSTOMERS", 10000),
            missing_labels=["fault"],
        )
        if history.witness_hashes(lab.RESULTS) != witnesses:
            raise RuntimeError("workload histories changed during final verification")
        csv_files["promoted-standby"] = "promoted-standby.csv"
        history.save(
            root / "result.json",
            {
                "passed": True,
                "parameters": {
                    "customers": lab.integer("CUSTOMERS", 10000),
                    "rows": rows,
                },
                "history_sha256": witnesses,
                "csv_files": csv_files,
                "historical_cases": case_reports,
                "fenced_primary_source": source,
                "promoted_standby": destination,
                "native": native,
                "dataset_guid_by_name": datasets,
                "all_native_generation_inventory": inventory,
                "scope": "Every earlier UUID body and legacy disk ACK survives the whole sequence. Source-tail ACKs absent on the asynchronous destination are retained in the exported fenced source, not silently destroyed at cleanup. Read-only clones are verification copies on the same pool, not independent backups.",
            },
        )
        print(str(root), flush=True)
    except BaseException as error:
        history.save(root / "failure.json", {"passed": False, "error": repr(error)})
        raise


if __name__ == "__main__":

    def stopped(*_):
        raise KeyboardInterrupt("stop requested")

    signal.signal(signal.SIGTERM, stopped)
    main()
