"""Prepare the optional native archive runtime on an already fenced owned guest."""

from contextlib import ExitStack
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import tarfile
import tempfile
import traceback
import uuid

import archive_native
import history
import lab


BUNDLE = Path("/opt/lab/guest-archive")
FILES = (
    "manifest.json",
    "runtime.tar.gz",
    "runtime-closure.txt",
    "runtime.sha256",
    "install-runtime.sh",
)


def root_owned(path):
    if path.resolve(strict=True) != path:
        raise RuntimeError("native runtime input must be canonical and unlinked")
    for item in (path, *path.parents):
        info = item.stat()
        if info.st_uid != 0 or info.st_mode & 0o022:
            raise RuntimeError(
                "native runtime input ancestry is not protected: " + str(item)
            )


def remove_upload(runtime, guest, identity, hashes):
    """Remove only this verified volatile input copy, never installed runtime state."""
    if not re.fullmatch(
        r"/var/lib/ducklab-archive-package-[0-9a-f]{32}", guest
    ) or not re.fullmatch(r"[0-9]+:[0-9]+", identity):
        raise ValueError("unexpected native runtime upload identity")
    command = f"""for parent in / /var /var/lib {guest}; do
  test "$(realpath -e "$parent")" = "$parent"
  test "$(stat -c %u "$parent")" = 0
  mode=$(stat -c %a "$parent")
  test "$((8#$mode & 0022))" = 0
done
test "$(stat -c %a {guest})" = 700
test "$(stat -c '%d:%i' {guest})" = {identity}
"""
    excluded = " ".join("! -name " + shlex.quote(name) for name in FILES)
    command += (
        f"unexpected=$(find {guest} -mindepth 1 -maxdepth 1 {excluded} -print -quit)\n"
        'test -z "$unexpected"\n'
    )
    for name in FILES:
        path = guest + "/" + name
        command += shlex.join(["test", "-f", path]) + "\n"
        command += shlex.join(["test", "!", "-L", path]) + "\n"
        command += f'test "$(stat -c %u {path})" = 0\n'
        command += (
            "printf '%s  %s\\n' "
            + shlex.join([hashes[name], path])
            + " | sha256sum --check --status\n"
        )
    command += shlex.join(["rm", "--", *(guest + "/" + name for name in FILES)]) + "\n"
    command += shlex.join(["rmdir", "--", guest]) + "\nsync -f /var/lib\n"
    archive_native.root_command(runtime, command)


def prepare(root):
    """No provisioning: the caller has already fenced primary and verified promotion."""
    root = Path(root).absolute()
    if root.resolve(strict=True) != root or not root.is_dir():
        raise ValueError("expected a canonical existing archive run directory")
    token = uuid.uuid4().hex
    stem = "runtime-preparation-" + token
    guest = "/var/lib/ducklab-archive-package-" + token
    hashes, runtime, command = {}, None, None
    logs = {name: stem + "." + name for name in ("stdout", "stderr")}
    try:
        root_owned(BUNDLE)
        with ExitStack() as stack:
            inputs, sizes, metadata = {}, {}, {}
            total = 0
            for name in FILES:
                path = BUNDLE / name
                root_owned(path)
                before = path.stat()
                if not stat.S_ISREG(before.st_mode):
                    raise RuntimeError("nonregular native runtime input: " + name)
                total += before.st_size
                if total > 128 * 1024 * 1024:
                    raise RuntimeError("native runtime package exceeds 128 MiB")
                if name != "runtime.tar.gz" and before.st_size > 128 * 1024:
                    raise RuntimeError("oversized native runtime metadata: " + name)
                descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                stream = stack.enter_context(os.fdopen(descriptor, "rb"))
                info = os.fstat(stream.fileno())
                if (
                    info.st_uid != 0
                    or info.st_mode & 0o022
                    or not stat.S_ISREG(info.st_mode)
                    or (
                        info.st_dev,
                        info.st_ino,
                        info.st_size,
                    )
                    != (before.st_dev, before.st_ino, before.st_size)
                ):
                    raise RuntimeError(
                        "native runtime input changed while opening: " + name
                    )
                digest = hashlib.sha256()
                remaining = info.st_size
                while remaining:
                    chunk = stream.read(min(1024 * 1024, remaining))
                    if not chunk:
                        raise RuntimeError("truncated native runtime input: " + name)
                    digest.update(chunk)
                    remaining -= len(chunk)
                if stream.read(1):
                    raise RuntimeError("native runtime input grew: " + name)
                hashes[name] = digest.hexdigest()
                stream.seek(0)
                inputs[name], sizes[name] = stream, info.st_size
                if name != "runtime.tar.gz":
                    metadata[name] = stream.read(info.st_size)
                    if hashlib.sha256(metadata[name]).hexdigest() != hashes[name]:
                        raise RuntimeError("native runtime metadata changed: " + name)
            manifest = json.loads(metadata["manifest.json"])
            if hashes["runtime.tar.gz"] != manifest["runtime_tar_sha256"]:
                raise RuntimeError("native runtime archive differs from local manifest")
            roots = ("\n".join(manifest["runtime_closure"]) + "\n").encode()
            if metadata["runtime-closure.txt"] != roots:
                raise RuntimeError("native runtime closure differs from local manifest")
            if (
                metadata["runtime.sha256"]
                != (hashes["runtime.tar.gz"] + "  runtime.tar.gz\n").encode()
            ):
                raise RuntimeError("native runtime archive sidecar differs")
            boot = lab.ssh(
                "primary",
                """test "$(systemctl show ducklab.service -p MainPID --value)" = 0
test "$(systemctl is-active ducklab.service || true)" = inactive
cat /proc/sys/kernel/random/boot_id""",
            )
            runtime = archive_native.runtime_pins(
                {"manifest": manifest, "guest_boot_id": boot}
            )
            runtime["preparation"] = {
                "receipt": stem + "-verified.json",
                "cleanup_receipt": stem + "-cleanup.json",
                "guest_package": guest,
                "artifact_sha256": hashes,
            }
            pins = [
                guest,
                hashes["manifest.json"],
                hashes["runtime.tar.gz"],
                hashes["runtime-closure.txt"],
                manifest["helper_store_path"],
                manifest["binary_sha256"],
                manifest["libduckdb_sha256"],
            ]
            installer = shlex.join(["bash", guest + "/install-runtime.sh"])
            arguments = shlex.join(pins)
            # /var/lib is on the guest OS disk. No lab-writable transfer path.
            command = (
                archive_native.fence_command(runtime)
                + f"""export PATH=/usr/sbin:/usr/bin:/sbin:/bin
umask 077
for parent in / /var /var/lib; do
  test "$(realpath -e "$parent")" = "$parent"
  test "$(stat -c %u "$parent")" = 0
  mode=$(stat -c %a "$parent")
  test "$((8#$mode & 0022))" = 0
done
mkdir -m 0700 {guest}
stat -c 'guest-package-identity %d:%i' {guest}
tar --extract --file - --directory {guest} --no-same-owner --no-same-permissions
"""
            )
            for name in FILES:
                command += shlex.join(["test", "-f", guest + "/" + name]) + "\n"
                command += shlex.join(["test", "!", "-L", guest + "/" + name]) + "\n"
                command += (
                    "printf '%s  %s\\n' "
                    + shlex.join([hashes[name], guest + "/" + name])
                    + " | sha256sum --check --status\n"
                )
            command += archive_native.fence_command(runtime)
            command += f"""if ! test -e /nix && ! test -L /nix; then
  {installer} {arguments}
fi
{installer} --verify {arguments}
"""
            history.save(
                root / (stem + "-started.json"),
                {"runtime": runtime, "command": command, "logs": logs},
            )
            # Disk-backed envelope is streamed to SSH, never buffered as one byte string.
            envelope = stack.enter_context(tempfile.TemporaryFile(dir=root))
            with tarfile.open(fileobj=envelope, mode="w|") as transport:
                for name, stream in inputs.items():
                    entry = tarfile.TarInfo(name)
                    entry.size = sizes[name]
                    entry.mode = 0o600
                    transport.addfile(
                        entry,
                        io.BytesIO(metadata[name]) if name in metadata else stream,
                    )
            envelope.seek(0)
            stdout = stack.enter_context((root / logs["stdout"]).open("xb"))
            stderr = stack.enter_context((root / logs["stderr"]).open("xb"))
            try:
                result = subprocess.run(
                    lab.ssh_args("primary", command),
                    stdin=envelope,
                    stdout=stdout,
                    stderr=stderr,
                    timeout=600,
                )
            finally:
                for stream in (stdout, stderr):
                    stream.flush()
                    os.fsync(stream.fileno())
            if result.returncode:
                raise RuntimeError(
                    "native runtime preparation failed; preserve "
                    + str(root / logs["stderr"])
                )
        with (root / logs["stdout"]).open("rb") as stream:
            identities = [
                match[1].decode()
                for line in stream
                if (
                    match := re.fullmatch(
                        rb"guest-package-identity ([0-9]+:[0-9]+)\n", line
                    )
                )
            ]
        if len(identities) != 1:
            raise RuntimeError("missing or ambiguous guest upload identity")
        runtime["preparation"]["guest_package_identity"] = identities[0]
        archive_native.guard(runtime)
        history.save(
            root / (stem + "-verified.json"), {"runtime": runtime, "logs": logs}
        )
        remove_upload(runtime, guest, identities[0], hashes)
        history.save(
            root / (stem + "-cleanup.json"),
            {
                "guest_package": guest,
                "identity": identities[0],
                "removed": True,
                "guest_boot_id": runtime["guest_boot_id"],
            },
        )
        return runtime
    except BaseException:
        history.save(
            root / (stem + "-failure.json"),
            {
                "error": traceback.format_exc(),
                "runtime": runtime,
                "artifact_sha256": hashes,
                "command": command,
                "logs": logs,
            },
        )
        raise
