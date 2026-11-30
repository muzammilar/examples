"""Synthetic API shapes for the pinned operator chart and values.yaml."""

import copy


def fixture():
    resources = {
        "meta": {
            "requests": {"cpu": "100m", "memory": "256Mi"},
            "limits": {"cpu": "1", "memory": "512Mi"},
        },
        "datanode": {
            "requests": {"cpu": "200m", "memory": "512Mi"},
            "limits": {"cpu": "1", "memory": "1Gi"},
        },
        "frontend": {
            "requests": {"cpu": "100m", "memory": "256Mi"},
            "limits": {"cpu": "1", "memory": "768Mi"},
        },
    }
    cr = {"spec": {"version": "v1.3.1"}, "status": {}}
    pods, controllers = [], []
    for role, count in (("meta", 3), ("datanode", 3), ("frontend", 2)):
        cr["spec"][role] = {
            "replicas": count,
            "template": {
                "main": {"resources": resources[role]},
                "annotations": {"lab.greptime/restart": "fixture"},
            },
        }
        cr["status"][role] = {"readyReplicas": count}
        controller = {
            "metadata": {"name": "telemetry-" + role, "generation": 4},
            "kind": "StatefulSet" if role == "datanode" else "Deployment",
            "spec": {"replicas": count},
            "status": {
                "replicas": count,
                "observedGeneration": 4,
                "updatedReplicas": count,
                "readyReplicas": count,
            },
        }
        if role == "datanode":
            controller["status"].update(
                currentRevision="telemetry-datanode-6c56d4b85f",
                updateRevision="telemetry-datanode-6c56d4b85f",
            )
        controllers.append(controller)
        for i in range(count):
            name = (
                f"telemetry-{role}-{i}"
                if role == "datanode"
                else f"telemetry-{role}-777c9cf76d-a{i:04d}"
            )
            pods.append(
                {
                    "metadata": {
                        "name": name,
                        "annotations": {"lab.greptime/restart": "fixture"},
                    },
                    "spec": {
                        "containers": [
                            {
                                "name": role,
                                "image": "greptime/greptimedb:v1.3.1",
                                "resources": copy.deepcopy(resources[role]),
                            }
                        ]
                    },
                    "status": {"conditions": [{"type": "Ready", "status": "True"}]},
                }
            )
    return {"cr": cr, "pods": pods, "controllers": controllers}
