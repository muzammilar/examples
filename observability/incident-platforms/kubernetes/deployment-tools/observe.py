"""Sample only this namespace's native cgroups in its label-verified kind node."""

import json
import re
import threading
import time

from lab import CONFIG, CLUSTER, DOCKER, kubectl, node, run, save

CYCLE_SCRIPT = """
for id do
  printf 'CONTAINER %s\n' "$id"
  path=$(find /sys/fs/cgroup -type d -name "*${id}*" -print -quit)
  if [ -z "$path" ]; then printf 'UNAVAILABLE cgroup\n'; continue; fi
  for file in cpu.stat memory.current memory.peak io.stat; do
    printf 'FILE %s\n' "$file"
    if [ -r "$path/$file" ]; then cat "$path/$file"; else printf 'UNAVAILABLE file\n'; fi
  done
done
"""


def decode_cgroups(text):
    groups = {}
    values = None
    file = None
    for line in text.splitlines():
        if line.startswith("CONTAINER "):
            values = groups.setdefault(line.split()[1], {})
        elif line.startswith("FILE "):
            file = line.split()[1]
            values[file] = []
        elif line.startswith("UNAVAILABLE "):
            values.setdefault("unavailable", []).append(line)
        elif values is not None and file:
            values[file].append(line)
    return groups


class Observer:
    def __init__(self, case):
        self.case = case
        self.stop = threading.Event()
        self.errors = []
        self.backend_samples = 0
        self.owned = node()
        self.thread = threading.Thread(target=self.sample, daemon=True)

    def start(self):
        self.thread.start()
        return self

    def sample(self):
        try:
            with (self.case / "resources.jsonl").open("x") as output:
                output.write(
                    json.dumps(
                        {
                            "type": "environment",
                            "cluster": CLUSTER,
                            "system": CONFIG["system"],
                            "node_id": self.owned["Id"],
                            "node_image": self.owned["Config"]["Image"],
                            "cotenancy": "Single-host local disk; controller/sampler share the host but are outside namespace counter totals; actual running containers recorded below",
                            "running_docker_containers": [
                                json.loads(line)
                                for line in run(
                                    [*DOCKER, "ps", "--format", "{{json .}}"]
                                ).stdout.splitlines()
                            ],
                            "scope": "Native cgroup CPU/memory/device-I/O counters; not proof of physical media I/O or nanosecond timing accuracy",
                        }
                    )
                    + "\n"
                )
                while True:
                    pods = json.loads(kubectl("get", "pods", "--output=json").stdout)[
                        "items"
                    ]
                    records = []
                    identifiers = []
                    for pod in pods:
                        if pod["spec"].get("nodeName") != CLUSTER + "-control-plane":
                            continue
                        for container in pod.get("status", {}).get(
                            "containerStatuses", []
                        ):
                            cid = container.get("containerID", "").removeprefix(
                                "containerd://"
                            )
                            if not container.get("state", {}).get(
                                "running"
                            ) or not re.fullmatch("[0-9a-f]{64}", cid):
                                continue
                            identifiers.append(cid)
                            records.append(
                                {
                                    "pod": pod["metadata"]["name"],
                                    "pod_uid": pod["metadata"]["uid"],
                                    "container": container["name"],
                                    "container_id": cid,
                                    "image": container["image"],
                                    "image_id": container["imageID"],
                                    "resources": next(
                                        c.get("resources", {})
                                        for c in pod["spec"]["containers"]
                                        if c["name"] == container["name"]
                                    ),
                                }
                            )
                    counters = (
                        decode_cgroups(
                            run(
                                [
                                    *DOCKER,
                                    "exec",
                                    self.owned["Name"].lstrip("/"),
                                    "sh",
                                    "-c",
                                    CYCLE_SCRIPT,
                                    "cgroup-reader",
                                    *identifiers,
                                ]
                            ).stdout
                        )
                        if identifiers
                        else {}
                    )
                    for record in records:
                        values = counters.get(record["container_id"], {})
                        if (
                            record["container"] == CONFIG["fault_container"]
                            and values.get("cpu.stat")
                            and values.get("memory.current")
                        ):
                            self.backend_samples += 1
                    output.write(
                        json.dumps(
                            {
                                "type": "sample",
                                "unix_ns": time.time_ns(),
                                "monotonic_ns": time.monotonic_ns(),
                                "actors": [
                                    dict(
                                        r,
                                        counters=counters.get(
                                            r["container_id"],
                                            {
                                                "unavailable": [
                                                    "container exited during sample"
                                                ]
                                            },
                                        ),
                                    )
                                    for r in records
                                ],
                            }
                        )
                        + "\n"
                    )
                    output.flush()
                    if self.stop.wait(2):
                        break
        except Exception as error:
            self.errors.append(str(error))

    def finish(self):
        self.stop.set()
        self.thread.join(timeout=45)
        if self.thread.is_alive():
            self.errors.append("Resource sampler did not stop")
        if not self.backend_samples:
            self.errors.append("No native backend CPU/memory samples captured")
        save(
            self.case / "measurement-status.json",
            {
                "errors": self.errors,
                "unavailable": [
                    "physical-device latency/queue depth",
                    "combined native-codec ratio without a common denominator",
                ],
                "scope": "Source gzip bytes in ACK journals; native volume allocation sampled separately",
            },
        )
