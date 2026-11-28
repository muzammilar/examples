"""Names and case ownership for native and persistent-ingress lab variants."""

import os


def selected_mode():
    mode = os.environ.get("INGRESS_MODE", "native")
    if mode not in ("native", "persistent-queue"):
        raise ValueError("Unknown isolated ingress mode")
    return mode


def case_service(backend):
    mode = selected_mode()
    if mode == "native":
        return backend
    if backend not in ("clickstack", "signoz"):
        raise ValueError("Persistent-queue variant supports ClickStack/SigNoz only")
    return backend + "-persistent-queue"


def matches_case(metadata, backend):
    return metadata.get("backend") == backend and metadata.get(
        "service", backend
    ) == case_service(backend)


def project_name():
    if selected_mode() == "native":
        return "obs-incident-platforms"
    return "obs-incident-platforms-" + case_service(os.environ.get("PLATFORM", ""))
