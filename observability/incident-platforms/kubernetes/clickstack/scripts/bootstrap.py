"""Verify native ClickStack app, Mongo metadata, source defaults and ingress auth."""

import json
import time
import uuid

from lab import RESULTS, kubectl, save

SCRIPT = """
const [url,method,body,cookie,token]=process.argv.slice(1);
const headers={'Content-Type':'application/json'};
if(cookie)headers.Cookie=cookie;
if(token)headers.Authorization=token;
const response=await fetch(url,{method,headers,body:body==='null'?undefined:body,redirect:'manual',signal:AbortSignal.timeout(5000)});
const text=await response.text();
if(text.length>1048576)throw Error('Oversized native API response');
console.log(JSON.stringify({status:response.status,body:text,cookies:response.headers.getSetCookie()}));
"""


def native_request(pod, path, *, body=None, cookie="", token=""):
    endpoints = {
        "/ready": "http://127.0.0.1:8000/ready",
        "/installation": "http://127.0.0.1:8000/installation",
        "/login/password": "http://127.0.0.1:8000/login/password",
        "/register/password": "http://127.0.0.1:8000/register/password",
        "/team": "http://127.0.0.1:8000/team",
        "/connections": "http://127.0.0.1:8000/connections",
        "/sources": "http://127.0.0.1:8000/sources",
        "/collector-health": "http://clickstack-collector:13133/",
        "/collector-logs": "http://clickstack-collector:4318/v1/logs",
    }
    return json.loads(
        kubectl(
            "exec",
            pod,
            "--container",
            "app",
            "--",
            "node",
            "--input-type=module",
            "-e",
            SCRIPT,
            endpoints[path],
            "POST" if body is not None else "GET",
            json.dumps(body),
            cookie,
            token,
        ).stdout
    )


def bootstrap():
    kubectl("rollout", "status", "deployment/clickstack-app", "--timeout=180s")
    pods = json.loads(
        kubectl(
            "get",
            "pods",
            "--selector",
            "app.kubernetes.io/instance=clickstack,app=clickstack",
            "-o",
            "json",
        ).stdout
    )["items"]
    pods = [pod for pod in pods if not pod["metadata"].get("deletionTimestamp")]
    if len(pods) != 1:
        raise RuntimeError("Expected exactly one owned native application Pod")
    pod = pods[0]["metadata"]["name"]
    destination = RESULTS / "bootstrap" / uuid.uuid4().hex
    ready = native_request(pod, "/ready")
    save(destination / "ready.json", ready)
    if ready["status"] != 200:
        raise RuntimeError("Native application is not ready")
    installation = native_request(pod, "/installation")
    save(destination / "installation-before.json", installation)
    exists = json.loads(installation["body"])["isTeamExisting"]
    credentials = {
        "email": "incident@example.test",
        "password": "Local-Incident-P4ssword!",
    }
    if not exists:
        credentials["confirmPassword"] = credentials["password"]
    auth = native_request(
        pod, "/login/password" if exists else "/register/password", body=credentials
    )
    save(destination / "native-auth.json", auth)
    if auth["status"] not in [200, 302, 303] or not auth["cookies"]:
        raise RuntimeError("Native metadata login/registration failed")
    cookie = "; ".join(c.split(";", 1)[0] for c in auth["cookies"])
    for endpoint in ["/team", "/connections", "/sources"]:
        value = native_request(pod, endpoint, cookie=cookie)
        save(destination / (endpoint[1:] + ".json"), value)
        if value["status"] != 200:
            raise RuntimeError("Native metadata API failed: " + endpoint)
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        try:
            value = native_request(pod, "/collector-health")
            save(destination / "collector-health.json", value)
            if value["status"] == 200:
                break
        except RuntimeError:
            pass
        time.sleep(1)
    else:
        raise TimeoutError("Native collector did not become ready")
    unauthorized = native_request(pod, "/collector-logs", body={})
    authorized = native_request(
        pod, "/collector-logs", body={}, token="local-incident-ingestion-token-only"
    )
    save(
        destination / "ingress-auth.json",
        {"unauthorized": unauthorized, "authorized": authorized},
    )
    if unauthorized["status"] not in [401, 403] or authorized["status"] != 200:
        raise RuntimeError("Native ingress authentication contract failed")
    save(
        destination / "status.json",
        {
            "native_bootstrap_passed": True,
            "scope": "App/Mongo/source defaults and empty ingress probes; workload correctness is separate",
        },
    )


if __name__ == "__main__":
    bootstrap()
