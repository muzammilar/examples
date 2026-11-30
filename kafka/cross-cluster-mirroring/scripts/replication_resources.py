"""Sample native CRI cumulative CPU and memory for every owned kind node."""

import gzip
import json
import os
import threading
import time

import replication_lab as lab
from order_history import summarize_cri as summarize


class Recorder:
    def __init__(self, root):
        self.path = root / "resources.jsonl.gz"
        self.nodes = lab.owner()["nodes"]
        self.stop_event = threading.Event()
        self.error = None
        self.thread = threading.Thread(target=self.run, name="cri-resource-recorder")

    def start(self):
        self.thread.start()

    def run(self):
        try:
            with self.path.open("xb") as descriptor:
                with gzip.GzipFile(
                    fileobj=descriptor, mode="wb", compresslevel=1
                ) as stream:
                    while True:
                        started = time.monotonic()
                        for name, identity in self.nodes.items():
                            stats = json.loads(
                                lab.call(
                                    [
                                        "docker",
                                        "exec",
                                        identity,
                                        "crictl",
                                        "stats",
                                        "-o",
                                        "json",
                                    ],
                                    timeout=20,
                                )
                            )
                            stream.write(
                                (
                                    json.dumps(
                                        {
                                            "time": time.time(),
                                            "node": name,
                                            "stats": stats,
                                        }
                                    )
                                    + "\n"
                                ).encode()
                            )
                        stream.flush()
                        descriptor.flush()
                        os.fsync(descriptor.fileno())
                        if self.stop_event.wait(
                            max(0, 5 - (time.monotonic() - started))
                        ):
                            break
                descriptor.flush()
                os.fsync(descriptor.fileno())
        except Exception as error:
            self.error = error

    def check(self):
        if self.error:
            raise RuntimeError("CRI resource recorder failed") from self.error

    def stop(self):
        self.stop_event.set()
        self.thread.join(timeout=100)
        if self.thread.is_alive():
            raise RuntimeError("resource recorder did not stop")
        self.check()
