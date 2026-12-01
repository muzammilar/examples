"""Native tablet agreement and direct body hashes of all published HDFS replicas."""

import json
import re
import time

import lab
import phase_evidence


def check_doris(log):
    return phase_evidence.check("doris-topology", request={"events": lab.records(log)})


def hdfs_replicas(path):
    text = lab.hdfs("fsck", "/lab/published", "-files", "-blocks", "-locations")
    (path / "published-fsck.log").write_text(text)
    if not phase_evidence.check("hdfs-recovered", request={"fsck": text}):
        raise ValueError("Published HDFS block roster is incomplete or degraded")
    script = r"""import hashlib,json,re
from pathlib import Path
items=[]
for p in Path('/data/data').rglob('blk_*'):
 if p.is_file() and re.fullmatch(r'blk_-?\d+',p.name) and '/finalized/' in str(p):
  digest=hashlib.sha256()
  with p.open('rb') as f:
   for chunk in iter(lambda:f.read(1048576),b''):digest.update(chunk)
  items.append(dict(block=p.name,bytes=p.stat().st_size,sha256=digest.hexdigest()))
print(json.dumps(items))
"""
    copies = {}
    for role in ("dn1", "dn2", "dn3"):
        identifier = lab.compose("ps", "--quiet", role).strip()
        container = lab.owned(identifier, role)
        full_id = container["Id"]
        if (
            not re.fullmatch("[0-9a-f]{64}", full_id)
            or not full_id.startswith(identifier)
            or container["Config"]["Labels"].get(
                "com.docker.compose.project.working_dir"
            )
            != str(lab.ROOT)
        ):
            raise ValueError("Wrong DataNode container identity")
        records = json.loads(
            lab.output("docker", "exec", full_id, "python3", "-c", script, timeout=120)
        )
        lab.save(path / (role + "-blocks.json"), records)
        copies[role] = records
    return phase_evidence.check(
        "hdfs-replicas", request={"fsck": text, "copies": copies}
    )


def published_replication_restored(path=None):
    text = lab.hdfs("fsck", "/lab/published", "-files", "-blocks")
    if path is not None:
        with (path / "replication-probes.jsonl").open("a") as log:
            log.write(
                json.dumps({"observed_ns": time.time_ns(), "native_fsck": text}) + "\n"
            )
    return phase_evidence.check("hdfs-recovered", request={"fsck": text})
