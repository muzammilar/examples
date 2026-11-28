"""Pure OCI-reference and registry-byte validation for offline native imports."""

import hashlib
import re


def canonical_digest_reference(image):
    repository, separator, digest = image.rpartition("@")
    if not separator or not re.fullmatch("sha256:[0-9a-f]{64}", digest):
        raise ValueError("Expected an immutable SHA256 image reference")
    if ":" in repository.rsplit("/", 1)[-1]:
        repository = repository.rsplit(":", 1)[0]
    if "/" not in repository:
        repository = "docker.io/library/" + repository
    elif not any(
        character in repository.split("/")[0] for character in ".:"
    ) and not repository.startswith("localhost/"):
        repository = "docker.io/" + repository
    return repository + "@" + digest


def verified_manifest(raw, digest):
    if hashlib.sha256(raw).hexdigest() == digest.removeprefix("sha256:"):
        return raw
    # buildx may append a display newline; the content digest still decides.
    stripped = raw.rstrip(b"\n")
    if hashlib.sha256(stripped).hexdigest() != digest.removeprefix("sha256:"):
        raise ValueError("Registry manifest bytes differ from pinned digest")
    return stripped
