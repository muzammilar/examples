"""Example-owned native container counters, recorded outside the object store."""

import json
import os
from pathlib import Path
from decimal import Decimal
import subprocess
import threading
import time


PROBE = r"""
set -eu
printf '!started_uptime\n'; cat /proc/uptime
printf '!pid_stat\n'; cat /proc/1/stat
for metric in cpu.stat memory.current memory.peak memory.events memory.stat io.stat; do
  printf '!%s\n' "$metric"
  cat "/sys/fs/cgroup/$metric"
done
printf '!network\n'; cat /proc/net/dev
printf '!allocated_kib\n'
if test -d "$1"; then timeout -s KILL 1 du -sk "$1" 2>/dev/null || printf 'unavailable\n'; else printf 'unavailable\n'; fi
printf '!ended_uptime\n'; cat /proc/uptime
"""


def numeric_fields(text):
    values = {
        key: int(value) for key, value in (line.split() for line in text.splitlines())
    }
    if any(value < 0 for value in values.values()):
        raise ValueError("negative native resource counter")
    return values


def io_fields(text):
    result = {}
    for line in text.splitlines():
        device, *values = line.split()
        counters = dict(item.split("=", 1) for item in values)
        required = {"rbytes", "wbytes", "rios", "wios"}
        if values and not required <= counters.keys():
            raise ValueError("incomplete native I/O device row")
        result[device] = {key: int(counters.get(key, 0)) for key in required}
        if any(value < 0 for value in result[device].values()):
            raise ValueError("negative native I/O counter")
    return result


def allocated_bytes(text):
    lines = text.splitlines()
    if len(lines) != 1:
        return None
    parts = lines[0].split(maxsplit=1)
    return int(parts[0]) * 1024 if len(parts) == 2 and parts[0].isdigit() else None


def parse_probe(output):
    sections, current = {}, None
    for line in output.splitlines():
        if line.startswith("!"):
            current = line[1:]
            if current in sections:
                raise ValueError("duplicate resource section")
            sections[current] = []
        elif current is None:
            raise ValueError("unframed resource output")
        else:
            sections[current].append(line)
    required = {
        "started_uptime",
        "ended_uptime",
        "pid_stat",
        "cpu.stat",
        "memory.current",
        "memory.peak",
        "memory.events",
        "io.stat",
        "network",
        "allocated_kib",
    }
    if not required <= set(sections) <= required | {"memory.stat"}:
        raise ValueError("incomplete resource probe")
    values = {key: "\n".join(lines) for key, lines in sections.items()}
    start, end = [
        int(Decimal(values[key].split()[0]) * 1000000000)
        for key in ("started_uptime", "ended_uptime")
    ]
    if end < start:
        raise ValueError("resource probe clock moved backward")
    network = {}
    for line in values["network"].splitlines():
        if ":" in line:
            interface, counters = line.split(":", 1)
            if interface.strip() != "lo":
                counters = list(map(int, counters.split()))
                network[interface.strip()] = {
                    "rx_bytes": counters[0],
                    "tx_bytes": counters[8],
                }
    result = {
        "native_uptime_start_ns": start,
        "native_uptime_end_ns": end,
        "pid1_start_ticks": int(values["pid_stat"].rsplit(")", 1)[1].split()[19]),
        "cpu": numeric_fields(values["cpu.stat"]),
        "charged_memory_bytes": int(values["memory.current"]),
        "lifetime_peak_memory_bytes": int(values["memory.peak"]),
        "memory_events": numeric_fields(values["memory.events"]),
        "io": io_fields(values["io.stat"]),
        "network": network,
        "allocated_disk_bytes": allocated_bytes(values["allocated_kib"]),
    }
    if "memory.stat" in values:
        result["memory_stat"] = numeric_fields(values["memory.stat"])
    return result


def summarize(records):
    if not records:
        return {}
    # Imported here because the recovery controller also owns the sampler entry point.
    import recovery_control as control

    identity = control.require_operation_report()
    output = subprocess.run(
        [str(control.ROOT / control.REPORT_BINARY), "--summarize-resources"],
        input=json.dumps(records, allow_nan=False, separators=(",", ":")),
        text=True,
        capture_output=True,
        env={},
        timeout=60,
    )
    if output.returncode:
        raise RuntimeError(output.stderr.strip() or "native resource report failed")
    if control.require_operation_report() != identity:
        raise RuntimeError("native resource reporter changed during reduction")
    return json.loads(output.stdout)


def require_coverage(records, roles, since_ns):
    selected = [record for record in records if record["host_started_ns"] >= since_ns]
    summary = summarize(selected)
    for role in roles:
        if (
            role not in summary
            or summary[role]["observed_seconds"] <= 0
            or summary[role]["charged_memory_bytes_min_mean_max"] is None
        ):
            raise RuntimeError("missing healthy-phase resource coverage: " + role)


class ResourceSampler:
    def __init__(self, directory, *, env=None):
        self.directory = Path(directory)
        self.env = env
        self.targets, self.errors = {}, []
        self.lock, self.stop = threading.Lock(), threading.Event()
        self.thread = threading.Thread(target=self.sample, daemon=True)

    def bind(self, role, container_id, disk_root):
        with self.lock:
            self.targets[role] = (container_id, disk_root)

    def start(self):
        self.thread.start()

    def unbind(self, role):
        with self.lock:
            self.targets.pop(role, None)

    def records(self):
        body = (self.directory / "resources.jsonl").read_bytes()
        if body and not body.endswith(b"\n"):
            body = body.rpartition(b"\n")[0]
        return [json.loads(line) for line in body.splitlines()]

    def require_coverage(self, roles, since_ns):
        require_coverage(self.records(), roles, since_ns)

    def sample(self):
        try:
            with (self.directory / "resources.jsonl").open("x") as output:
                while not self.stop.is_set():
                    with self.lock:
                        targets = dict(self.targets)
                    for role, (identifier, disk_root) in targets.items():
                        if self.stop.is_set():
                            break
                        record = {
                            "role": role,
                            "container_id": identifier,
                            "host_started_ns": time.time_ns(),
                        }
                        probe = None
                        try:
                            probe = subprocess.run(
                                [
                                    "docker",
                                    "exec",
                                    identifier,
                                    "timeout",
                                    "-s",
                                    "KILL",
                                    "4",
                                    "sh",
                                    "-c",
                                    PROBE,
                                    "sh",
                                    disk_root,
                                ],
                                check=True,
                                capture_output=True,
                                text=True,
                                timeout=6,
                                env=self.env,
                            )
                            record.update(
                                available=True, counters=parse_probe(probe.stdout)
                            )
                        except (
                            subprocess.SubprocessError,
                            ValueError,
                            KeyError,
                            IndexError,
                            ArithmeticError,
                        ) as error:
                            record.update(
                                available=False,
                                error=str(error),
                                stderr=str(getattr(error, "stderr", ""))[-2048:],
                                stdout=str(
                                    getattr(error, "stdout", None)
                                    or (probe.stdout if probe else "")
                                )[-4096:],
                            )
                        record["host_ended_ns"] = time.time_ns()
                        output.write(json.dumps(record) + "\n")
                    output.flush()
                    os.fsync(output.fileno())
                    self.stop.wait(1)
        except BaseException as error:
            self.errors.append(repr(error))

    def close(self):
        self.stop.set()
        self.thread.join(10)
        if self.thread.is_alive() or self.errors:
            raise RuntimeError(
                "resource sampler failed to finish: " + repr(self.errors)
            )
        records = self.records()
        return records, summarize(records)
