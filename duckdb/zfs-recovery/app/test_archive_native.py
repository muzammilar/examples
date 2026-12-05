"""Offline opt-in dispatch controls; no SSH or database process is started."""

import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import Mock, patch


def load(name, lab, history=None):
    path = Path(__file__).with_name(name + ".py")
    spec = importlib.util.spec_from_file_location("control_" + name, path)
    value = importlib.util.module_from_spec(spec)
    with patch.dict(sys.modules, {"lab": lab, "history": history or Mock()}):
        spec.loader.exec_module(value)
    return value


def descriptor():
    helper = "/nix/store/" + "a" * 32 + "-ducklab-guest-archive-0.1.0"
    return {
        "guest_boot_id": "00000000-0000-0000-0000-000000000001",
        "manifest": {
            "schema_version": 1,
            "stage": "optional-guest-archive-runtime",
            "activation": "none",
            "platform": "aarch64-linux",
            "duckdb_version": "1.5.5",
            "helper_store_path": helper,
            "executable": helper + "/bin/ducklab-archive",
            "binary_sha256": "b" * 64,
            "libduckdb_sha256": "c" * 64,
            "runtime_tar_sha256": "d" * 64,
            "runtime_closure": [helper]
            + ["/nix/store/" + str(n) * 32 + "-dependency" for n in range(6)],
            "source_sha256": {
                "guest-archive/" + name: "e" * 64
                for name in ("CMakeLists.txt", "archive.cpp", "archive.hpp", "main.cpp")
            },
        },
    }


def observation(mode, pins):
    return {
        "mode": mode,
        "source_sha256": pins["manifest"]["source_sha256"],
        "duckdb_version": "1.5.5",
        "tables": ["events"],
        "wall_ns": 10,
        "peak_rss_bytes": 20,
        "user_cpu_seconds": 0.0,
        "system_cpu_seconds": 0.0,
        "native_process_io": "rchar: 1\n",
        "scope": "fixture",
    }


class NativeDispatch(unittest.TestCase):
    def test_plain_lab_ssh_retains_actual_argv_and_legacy_uses_root(self):
        lab = types.SimpleNamespace(
            SSH=["ssh", "-p", "2222"],
            ssh=Mock(return_value='{"mode":"recover"}'),
            ssh_args=Mock(return_value=["root-ssh", "primary", "helper"]),
        )
        history = types.SimpleNamespace(save=Mock())
        control = load("archive_verify", lab, history)
        argv = [
            "/tmp/ducklab-archive-" + "a" * 32 + "/ducklab-archive",
            "recover",
            "database",
            "output",
        ]
        with patch.object(
            control.subprocess,
            "run",
            return_value=subprocess.CompletedProcess([], 0, '{"mode":"recover"}', ""),
        ) as run:
            control.native_job(
                Path("/evidence"),
                "token",
                "recover",
                argv,
                as_lab=True,
                guest_boot_id=descriptor()["guest_boot_id"],
            )
            self.assertEqual(run.call_args.args[0][:-1], lab.SSH + ["lab@primary"])
            self.assertTrue(
                run.call_args.args[0][-1].endswith("exec " + shlex.join(argv))
            )
            self.assertIn(descriptor()["guest_boot_id"], run.call_args.args[0][-1])
            lab.ssh.assert_not_called()
            self.assertEqual(history.save.call_args_list[0].args[1]["argv"], argv)
            exported = [argv[0], "export", *argv[2:], "events"]
            clone = "ducklab/verify-" + "c" * 32
            control.native_job(
                Path("/evidence"),
                "token",
                "export",
                exported,
                as_lab=True,
                guest_boot_id=descriptor()["guest_boot_id"],
                readonly_clone=clone,
            )
            command = run.call_args.args[0][-1]
            self.assertIn("findmnt -n -o SOURCE,FSTYPE,VFS-OPTIONS", command)
            self.assertIn('test "$1" = ' + clone, command)
            self.assertIn('test "$2" = zfs', command)
            self.assertIn("*,ro,*)", command)
            self.assertTrue(command.endswith("exec " + shlex.join(exported)))
            run.reset_mock()
            run.return_value = subprocess.CompletedProcess(
                [], 0, b'{"mode":"recover"}', b""
            )
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                self.assertEqual(
                    control.native_job(root, "legacy", "recover", argv),
                    {"mode": "recover"},
                )
                self.assertEqual(
                    (root / "native-ssh-legacy-recover.stdout").read_bytes(),
                    b'{"mode":"recover"}',
                )
            lab.ssh_args.assert_called_once_with("primary", shlex.join(argv))
            run.assert_called_once_with(
                ["root-ssh", "primary", "helper"],
                capture_output=True,
                timeout=600,
            )
            lab.ssh.assert_not_called()

    def test_native_clone_flow_binds_pins_ownership_and_transferred_bytes(self):
        pins = descriptor()
        body = b"event_id\r\n1\r\n"
        digest = hashlib.sha256(body).hexdigest()
        lab = types.SimpleNamespace(duckdb=types.SimpleNamespace(__version__="1.5.5"))

        def ssh(node, command):
            self.assertEqual(node, "primary")
            if "ENTRY %f" in command:
                output = re.search(r"/tmp/ducklab-export-[0-9a-f]{32}", command)[0]
                return "ENTRY events.csv\0" + digest + "  " + output + "/events.csv\0"
            return ""

        lab.ssh = Mock(side_effect=ssh)
        native = load("archive_native", lab)
        job = Mock(
            side_effect=[observation("recover", pins), observation("export", pins)]
        )

        def transfer(source, destination):
            self.assertTrue(source.startswith("lab@primary:/tmp/ducklab-export-"))
            Path(destination).write_bytes(body)

        with tempfile.TemporaryDirectory() as directory:
            files, report = native.clone_exports(
                Path(directory),
                "ducklab/data",
                ["events"],
                pins,
                job=job,
                transfer=transfer,
            )
            self.assertEqual(files["events"].read_bytes(), body)
            self.assertEqual(report["native_runtime"], pins)
        for call in job.call_args_list:
            self.assertIs(call.kwargs["as_lab"], True)
            self.assertEqual(call.args[3][0].split("/")[-1], "ducklab-archive")
            self.assertEqual(call.args[3][1], call.args[2])
        commands = [call.args[1] for call in lab.ssh.call_args_list]
        for command in commands:
            parsed = subprocess.run(
                ["bash", "-n"], input=command, text=True, capture_output=True
            )
            self.assertEqual(parsed.returncode, 0, parsed.stderr)
            if any(
                token in command
                for token in (
                    "mkdir -m",
                    "zfs snapshot",
                    "chown lab:lab",
                    "zfs set readonly",
                )
            ):
                self.assertTrue(command.startswith(native.fence_command(pins)))
        ownership = next(command for command in commands if "chown lab:lab" in command)
        self.assertNotIn("chown -R", ownership)
        self.assertIn("findmnt", ownership)
        self.assertNotIn("/srv/ducklab/data", ownership)
        self.assertIn("test -f ", ownership)
        self.assertNotIn("&&", ownership)
        self.assertTrue(
            any(
                "ln -s " + pins["manifest"]["executable"] in command
                for command in commands
            )
        )

    def test_nul_readback_does_not_split_a_crafted_filename_into_entries(self):
        pins = descriptor()
        output = "/tmp/ducklab-export-" + "a" * 32
        lab = types.SimpleNamespace(
            ssh=Mock(
                return_value=(
                    "ENTRY .spill\nENTRY events.csv\0"
                    + "f" * 64
                    + "  "
                    + output
                    + "/events.csv\0"
                )
            )
        )
        native = load("archive_native", lab)
        with self.assertRaisesRegex(RuntimeError, "output inventory"):
            native.readback(pins, output, ["events"])
        command = lab.ssh.call_args.args[1]
        self.assertIn("test -d " + output, command)
        self.assertIn("sha256sum --zero", command)

    def test_wrong_source_and_bad_runtime_refuse_progress(self):
        pins = descriptor()
        lab = types.SimpleNamespace(
            duckdb=types.SimpleNamespace(__version__="1.5.5"), ssh=Mock()
        )
        native = load("archive_native", lab)
        pins["manifest"]["source_sha256"].pop("guest-archive/main.cpp")
        with self.assertRaises(ValueError):
            native.runtime_pins(pins)
        lab.ssh.assert_not_called()
        pins = descriptor()
        wrong = observation("recover", pins)
        wrong["source_sha256"] = {}
        with self.assertRaises(RuntimeError):
            native.receipt(wrong, "recover", ["events"], pins["manifest"])
        command = []
        lab.ssh = lambda node, text: command.append(text)
        native.guard(pins)
        # Every guard is standalone: a failed first test must not skip its peer
        # and continue through bash -e to the next operation.
        self.assertNotIn("&&", command[0])
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "continued"
            program = (
                "test -f /nonexistent-ducklab-control\ntest ! -L /nonexistent-ducklab-control\nprintf unsafe > "
                + shlex.quote(str(marker))
            )
            result = subprocess.run(["bash", "-euc", program], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(marker.exists())


if __name__ == "__main__":
    unittest.main()
