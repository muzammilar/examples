"""Pure validation: a kind-looking context name alone is not ownership proof."""


def assert_private_context(configuration, ports, expected_context):
    contexts = configuration.get("contexts", [])
    if len(contexts) != 1 or contexts[0]["name"] != expected_context:
        raise RuntimeError("Private kubeconfig contains unexpected contexts")
    cluster_key = contexts[0]["context"]["cluster"]
    clusters = [
        c["cluster"]
        for c in configuration.get("clusters", [])
        if c["name"] == cluster_key
    ]
    if len(clusters) != 1:
        raise RuntimeError("Private context has no unique cluster binding")
    server = clusters[0]["server"]
    expected = {"https://" + p["HostIp"] + ":" + p["HostPort"] for p in ports}
    if server not in expected or not server.startswith("https://127.0.0.1:"):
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
