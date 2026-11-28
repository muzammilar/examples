"""Native ClickStack sessions, shared settings and authenticated query checks."""

import json
import time
import uuid

from lab import ROOT, command, owned, save


def request(host, path, *, cookie="", body=None, connection_id="", method=None):
    # Native Node is already shipped by ClickStack; this is an API probe only.
    script = """
const [url,cookie,body,connection,method]=process.argv.slice(1);
const headers={'Content-Type':connection?'text/plain':'application/json',Cookie:cookie};
if(connection)headers['x-hyperdx-connection-id']=connection;
const r=await fetch(url,{method,headers,body:body==='null'?undefined:body,redirect:'manual',signal:AbortSignal.timeout(5000)});
const text=await r.text();if(text.length>1048576)throw Error('Response too large');
console.log(JSON.stringify({status:r.status,body:text,cookies:r.headers.getSetCookie(),replica:r.headers.get('x-lab-replica')}));
"""
    if host not in [
        "app1:8000",
        "app2:8000",
        "gateway:8000",
        "gateway:8080",
        "gateway:8404",
        "collector1:13133",
        "collector2:13133",
    ]:
        raise ValueError("Unexpected endpoint")
    # app1 may be the fault victim; use the surviving replica as the probe runner.
    runner = next(role for role in ["app2", "app1"] if owned(role)["State"]["Running"])
    result = command(
        "exec",
        "-T",
        runner,
        "node",
        "--input-type=module",
        "-e",
        script,
        "http://" + host + path,
        cookie,
        body if connection_id else json.dumps(body),
        connection_id,
        method or ("GET" if body is None else "POST"),
    )
    return json.loads(result.stdout)


def wait_ready(host, path="/ready", timeout=180):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            if request(host, path)["status"] == 200:
                return
        except (RuntimeError, json.JSONDecodeError):
            pass
        time.sleep(1)
    raise TimeoutError("Readiness deadline: " + host)


def login():
    credentials = {
        "email": "incident@example.test",
        "password": "Local-Incident-P4ssword!",
    }
    installation = request("app1:8000", "/installation")
    if installation["status"] != 200:
        raise RuntimeError("Installation API unavailable")
    exists = json.loads(installation["body"])["isTeamExisting"]
    if not exists:
        credentials["confirmPassword"] = credentials["password"]
    result = request(
        "app1:8000",
        "/login/password" if exists else "/register/password",
        body=credentials,
    )
    if result["status"] not in [200, 302, 303] or not result["cookies"]:
        raise RuntimeError("Native login failed: " + json.dumps(result))
    return "; ".join(value.split(";", 1)[0] for value in result["cookies"])


def configure_sources(cookie):
    connections = request("app1:8000", "/connections", cookie=cookie)
    if connections["status"] != 200:
        raise RuntimeError("Native connections API unavailable")
    values = json.loads(connections["body"])
    connection = next((v for v in values if v["name"] == "Incident ClickHouse"), None)
    if connection is None:
        created = request(
            "app1:8000",
            "/connections",
            cookie=cookie,
            body={
                "name": "Incident ClickHouse",
                "host": "http://clickstack-clickhouse:8123",
                "username": "lab",
                "password": "Local-clickstack-only",
            },
        )
        if created["status"] != 200:
            raise RuntimeError("Native connection create failed: " + created["body"])
        connection = json.loads(created["body"])
    connection_id = connection.get("id") or connection["_id"]
    sources = request("app1:8000", "/sources", cookie=cookie)
    if sources["status"] != 200:
        raise RuntimeError("Native source listing failed")
    names = {v["name"] for v in json.loads(sources["body"])}
    for value in json.loads((ROOT / "deploy/ui-sources.json").read_text()):
        if value["name"] not in names:
            value["connection"] = connection_id
            created = request("app1:8000", "/sources", cookie=cookie, body=value)
            if created["status"] != 200:
                raise RuntimeError("Native source create failed: " + created["body"])
    current = request("app1:8000", "/sources", cookie=cookie)
    if current["status"] != 200:
        raise RuntimeError("Native source readback failed")
    saved = {value["name"]: value for value in json.loads(current["body"])}
    ids = {name: value.get("id") or value["_id"] for name, value in saved.items()}
    links = {
        "Incident logs": {
            "traceSourceId": ids["Incident traces"],
            "metricSourceId": ids["Incident metrics"],
        },
        "Incident traces": {
            "logSourceId": ids["Incident logs"],
            "metricSourceId": ids["Incident metrics"],
        },
        "Incident metrics": {"logSourceId": ids["Incident logs"]},
    }
    for value in json.loads((ROOT / "deploy/ui-sources.json").read_text()):
        name = value["name"]
        if any(saved[name].get(key) != target for key, target in links[name].items()):
            updated = request(
                "app1:8000",
                "/sources/" + ids[name],
                cookie=cookie,
                body={
                    **value,
                    "id": ids[name],
                    "connection": connection_id,
                    **links[name],
                },
                method="PUT",
            )
            if updated["status"] != 200:
                raise RuntimeError(
                    "Native correlation source update failed: " + updated["body"]
                )
    # Configuration written through app1 must be visible through app2.
    other = request("app2:8000", "/sources", cookie=cookie)
    expected = {
        v["name"] for v in json.loads((ROOT / "deploy/ui-sources.json").read_text())
    }
    if other["status"] != 200 or not expected.issubset(
        {v["name"] for v in json.loads(other["body"])}
    ):
        raise RuntimeError("Saved native sources differ across application replicas")
    other_sources = {value["name"]: value for value in json.loads(other["body"])}
    if any(other_sources[name].get(key) != target for name, fields in links.items() for key, target in fields.items()):
        raise RuntimeError("Native correlation links differ across app replicas")


def analytical_query(host, cookie, fixture):
    connections = request(host, "/connections", cookie=cookie)
    if connections["status"] != 200:
        raise RuntimeError("Saved query connection unavailable")
    connection = next(
        v for v in json.loads(connections["body"]) if v["name"] == "Incident ClickHouse"
    )
    identifier = connection.get("id") or connection["_id"]
    run = fixture["run"]
    if len(run) != 32 or any(c not in "0123456789abcdef" for c in run):
        raise ValueError("Invalid preserved run")
    sql = (
        " UNION ALL ".join(
            "SELECT '"
            + signal
            + "' AS signal,count() AS records FROM "
            + table
            + " WHERE "
            + attribute
            + "['run']='"
            + run
            + "'"
            for signal, table, attribute in [
                ("metrics", "otel_metrics_gauge", "Attributes"),
                ("logs", "otel_logs", "LogAttributes"),
                ("traces", "otel_traces", "SpanAttributes"),
            ]
        )
        + " FORMAT JSONEachRow"
    )
    result = request(
        host, "/clickhouse-proxy/", cookie=cookie, body=sql, connection_id=identifier
    )
    if result["status"] != 200:
        raise RuntimeError("Native analytical query failed: " + str(result["status"]))
    rows = {
        row["signal"]: int(row["records"])
        for row in map(json.loads, result["body"].splitlines())
    }
    if rows != {
        "metrics": fixture["requests"] * fixture["metric_points"],
        "logs": fixture["requests"] * fixture["logs_per_request"],
        "traces": fixture["requests"] * 3,
    }:
        raise RuntimeError("Native analytical query returned wrong counts")
    return {"status": result["status"], "replica": result["replica"], "records": rows}


def api_test():
    path = ROOT / "results/api" / uuid.uuid4().hex
    cookie = login()
    configure_sources(cookie)
    team_ids = []
    results = []
    for host in ["app1:8000", "app2:8000", "gateway:8000", "gateway:8000"]:
        value = request(host, "/team", cookie=cookie)
        results.append({"host": host, **value})
        if value["status"] != 200:
            save(path / "failed.json", results)
            raise RuntimeError("Cross-replica session failed")
        team_ids.append(json.loads(value["body"])["_id"])
    if len(set(team_ids)) != 1:
        raise RuntimeError("Replicas disagree on team")
    save(
        path / "session.json",
        {
            "same_team": True,
            "responses": [
                {k: v for k, v in row.items() if k != "cookies"} for row in results
            ],
        },
    )
    from telemetry import case_paths

    fixtures = [
        json.loads(p.read_text())
        for p in case_paths()
        if (p.parent / "status.json").exists()
        and json.loads((p.parent / "status.json").read_text()).get("passed")
    ]
    if fixtures:
        fixture = max(fixtures, key=lambda f: f["requests"])
        save(
            path / "analytical-queries.json",
            {
                host: analytical_query(host, cookie, fixture)
                for host in ["app1:8000", "app2:8000", "gateway:8000"]
            },
        )
    print(path)


def query_failover():
    from telemetry import case_paths

    fixture = next(
        json.loads(p.read_text())
        for p in case_paths()
        if json.loads(p.read_text())["requests"] == 10000
        and (p.parent / "status.json").exists()
        and json.loads((p.parent / "status.json").read_text()).get("passed")
    )
    cookie = login()
    baseline = analytical_query("gateway:8000", cookie, fixture)
    path = ROOT / "results/query-failover" / uuid.uuid4().hex
    before = owned("app1")
    probes = []
    try:
        command("kill", "--signal", "SIGKILL", "app1")
        killed = owned("app1")
        save(path / "fault.json", {"container": killed["Id"], "state": killed["State"]})
        if (
            killed["State"]["Running"]
            or killed["State"]["ExitCode"] != 137
            or killed["State"]["OOMKilled"]
        ):
            raise RuntimeError("App crash proof failed")
        for index in range(10):
            started = time.monotonic()
            try:
                probes.append(
                    {
                        "index": index,
                        "ok": True,
                        **analytical_query("gateway:8000", cookie, fixture),
                        "elapsed_ms": (time.monotonic() - started) * 1000,
                    }
                )
            except RuntimeError as error:
                probes.append(
                    {
                        "index": index,
                        "ok": False,
                        "error": str(error),
                        "elapsed_ms": (time.monotonic() - started) * 1000,
                    }
                )
            time.sleep(1)
    finally:
        command("start", "app1")
        wait_ready("app1:8000")
        after = owned("app1")
        save(
            path / "result.json",
            {
                "fixture": fixture,
                "baseline": baseline,
                "probes": probes,
                "same_container": before["Id"] == after["Id"],
                "scope": "Retained-data native API query routing; no writer during this additional probe",
            },
        )
    if not all(p["ok"] and p["replica"] == "app2" for p in probes[2:]):
        raise RuntimeError(
            "Native query routing failed after the two-probe discovery allowance"
        )
    print(path)
