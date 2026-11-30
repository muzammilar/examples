"""Pure validation: a kind-looking context name alone is not ownership proof."""


def assert_private_configuration(configuration, expected_context):
    """Only kind's embedded TLS identity may address the selected loopback API."""
    if not isinstance(configuration, dict):
        raise RuntimeError("Expected private kubeconfig object")
    contexts = configuration.get("contexts", [])
    if (
        not isinstance(contexts, list)
        or len(contexts) != 1
        or not isinstance(contexts[0], dict)
        or contexts[0].get("name") != expected_context
    ):
        raise RuntimeError("Private kubeconfig contains unexpected contexts")
    context = contexts[0].get("context", {})
    if not isinstance(context, dict) or set(context) != {"cluster", "user"}:
        raise RuntimeError("Private context has unexpected cluster/user binding")
    clusters = configuration.get("clusters", [])
    if (
        not isinstance(clusters, list)
        or len(clusters) != 1
        or not isinstance(clusters[0], dict)
        or clusters[0].get("name") != context["cluster"]
    ):
        raise RuntimeError("Private context has no unique cluster binding")
    cluster = clusters[0].get("cluster", {})
    if (
        not isinstance(cluster, dict)
        or set(cluster) != {"server", "certificate-authority-data"}
        or not all(isinstance(value, str) and value for value in cluster.values())
    ):
        raise RuntimeError(
            "Private cluster requires embedded CA and no proxy, file CA or TLS overrides"
        )
    server = cluster["server"]
    prefix = "https://127.0.0.1:"
    port = server.removeprefix(prefix)
    if (
        not server.startswith(prefix)
        or not port.isascii()
        or not port.isdecimal()
        or not 1 <= int(port) <= 65535
    ):
        raise RuntimeError("Private context does not address this owned kind API")
    users = configuration.get("users", [])
    if (
        not isinstance(users, list)
        or len(users) != 1
        or not isinstance(users[0], dict)
        or users[0].get("name") != context["user"]
    ):
        raise RuntimeError("Private context has no unique user binding")
    credentials = users[0].get("user", {})
    if (
        not isinstance(credentials, dict)
        or set(credentials) != {"client-certificate-data", "client-key-data"}
        or not all(isinstance(value, str) and value for value in credentials.values())
    ):
        raise RuntimeError("Expected the owned kind client-certificate identity")
    return cluster


def assert_private_context(configuration, ports, expected_context):
    cluster = assert_private_configuration(configuration, expected_context)
    expected = {"https://" + p["HostIp"] + ":" + p["HostPort"] for p in ports}
    if cluster["server"] not in expected:
        raise RuntimeError("Private context does not address this owned kind API")


def assert_verified_teardown(receipt, container_id, current_witnesses):
    if (
        receipt.get("cluster_id") != container_id
        or not receipt.get("verified")
        or receipt.get("witnesses") != current_witnesses
    ):
        raise RuntimeError("Verified teardown receipt does not match owned cluster")


def reusable_build(receipt, image, image_id, input_hash):
    return bool(
        image_id
        and receipt.get("image") == image
        and receipt.get("image_id") == image_id
        and receipt.get("input_manifest_sha256") == input_hash
    )
