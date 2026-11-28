"""Finish native telemetry migrations before starting the native app SQL migration."""

import argparse
import json
import time

from lab import CONFIG, HELM, ROOT, RESULTS, chart, kubectl, run


def main():
    directory = RESULTS / "bootstrap-attempts" / str(time.time_ns())
    directory.mkdir(parents=True)
    result = kubectl(
        "wait",
        "--for=condition=complete",
        "job/signoz-telemetrystore-migrator",
        "--timeout=300s",
        check=False,
    )
    (directory / "telemetry-migration.log").write_text(result.stdout + result.stderr)
    if result.returncode:
        raise RuntimeError(
            "Native telemetry migration did not complete; app remains fenced on fresh setup"
        )
    current = json.loads(kubectl("get", "statefulset/signoz", "--output=json").stdout)
    if current["spec"]["replicas"] == 0:
        release = CONFIG["releases"][0]
        result = run(
            [
                *HELM,
                "upgrade",
                release["name"],
                str(chart(release)),
                "--values",
                str(ROOT / release["values"]),
                "--wait",
                "--timeout",
                "5m",
            ],
            check=False,
        )
        (directory / "app-start.log").write_text(result.stdout + result.stderr)
        if result.returncode:
            raise RuntimeError("Native app startup failed; preserved bootstrap log")
    kubectl("rollout", "status", "statefulset/signoz", "--timeout=300s")
    kubectl("rollout", "status", "deployment/signoz-collector", "--timeout=300s")
    # Native health can precede Service/OTLP listener reachability. Check the
    # actual application network path with empty requests before source input.
    until = time.monotonic() + 60
    attempts = []
    while time.monotonic() < until:
        probes = []
        for signal in ["metrics", "logs", "traces"]:
            result = kubectl(
                "exec",
                "signoz-0",
                "--container",
                "signoz",
                "--",
                "wget",
                "-T",
                "5",
                "-q",
                "-O",
                "-",
                "--header=Content-Type: application/json",
                "--post-data={}",
                "http://signoz-collector:4318/v1/" + signal,
                check=False,
            )
            probes.append(
                {
                    "signal": signal,
                    "exit": result.returncode,
                    "stdout": result.stdout,
                    "stderr": result.stderr,
                }
            )
        attempts.append(probes)
        (directory / "empty-otlp-probes.json").write_text(
            json.dumps(attempts, indent=2) + "\n"
        )
        if all(probe["exit"] == 0 for probe in probes):
            return
        time.sleep(1)
    raise TimeoutError(
        "Native ingress was not reachable through its Service before source input"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--admission-control",
        action="store_true",
        help="New small diagnostic input after auditing retained ACKs; never clears original failures",
    )
    arguments = parser.parse_args()
    main()
    if arguments.admission_control:
        from evidence import cases, audit
        from workload import publish_case

        for case in cases():
            audit(case)
        publish_case("control", 100)
