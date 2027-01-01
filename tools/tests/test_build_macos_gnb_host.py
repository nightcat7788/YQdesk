"""Exercise local Mac packaging with synthetic data and mocked subprocesses."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_macos_gnb_host as mac


DRIVER = """static void if_up_script();
static void if_down_script();
int init_tun_darwin();
static void setifmtu();
static int open_tun_darwin() { if_up_script(gnb_core); }
static int read_tun_darwin();
static int close_tun_darwin() { if_down_script(gnb_core); close(fd); }
"""
LOOP = 'exec_loop_script(gnb_core,"if_loop_darwin.sh");'


class MacHostArchiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.root = self.base / "workspace"
        self.manifest = self.root / "packaging/windows/gnb-win64.json"
        self.manifest.parent.mkdir(parents=True)
        self.archive = self.base / "test archive.zip"
        self.selected = ("gnb/Makefile.inc", "gnb/Makefile.Darwin", "gnb/" + mac.DARWIN_DRIVER,
                         "gnb/src/cli/gnb.c", "gnb/src/cli/gnb_ctl.c", "gnb/libs/lib/a.h")
        self.work = self.base / "output"
        self.work.mkdir()
        for change in (patch.object(mac, "ROOT", self.root), patch.object(sys, "platform", "darwin"),
                       patch.dict(os.environ, {"CI": "", "GITHUB_ACTIONS": "", "MAKEFLAGS": "ignored",
                                               "BASH_ENV": "ignored", "YQDESK_MAC_GNB_DIR": "unused"}),
                       patch.object(tempfile, "gettempdir", return_value=str(self.base))):
            change.start()
            self.addCleanup(change.stop)
        runner = patch.object(subprocess, "run")
        self.run_command = runner.start()
        self.addCleanup(runner.stop)
        self.create()

    def create(self, extra=(), loop=LOOP):
        contents = {"gnb/" + mac.DARWIN_DRIVER: DRIVER, "gnb/src/cli/gnb.c": loop}
        with zipfile.ZipFile(self.archive, "w") as package:
            for name in self.selected + tuple(extra):
                if isinstance(name, str) and "\\" in name:
                    # ZipInfo converts backslashes at construction on Windows.
                    raw_name = name
                    name = zipfile.ZipInfo()
                    name.filename = raw_name
                package.writestr(name, contents.get(name, b"fixture"))
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest().upper()
        self.manifest.write_text(json.dumps({"opengnb": {"archiveSha256": digest}}), "utf-8")

    def test_reads_only_code_from_verified_bytes(self):
        self.create(("gnb/conf/node.conf", "gnb/conf/private.key", "gnb/gnb_config/a.sh",
                     "gnb/libs/prebuilt.o", "gnb/src/secret.key", "__MACOSX/gnb/src/._file.c"))
        read = zipfile.ZipFile.read
        with patch.object(zipfile.ZipFile, "read", autospec=True, side_effect=read) as reads:
            mac.extract_sources(self.archive, self.work)
        self.assertEqual([call.args[1].filename for call in reads.call_args_list], list(self.selected))
        actual = {p.relative_to(self.work).as_posix() for p in self.work.rglob("*") if p.is_file()}
        self.assertEqual(actual, {n[4:] for n in self.selected})
        self.run_command.assert_not_called()

    def test_digest_mismatch_precedes_unpacking(self):
        self.archive.write_bytes(b"not a zip")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            mac.build(self.archive)
        self.run_command.assert_not_called()

    def test_filtered_archive_requires_its_own_exact_digest(self):
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.manifest.write_text(json.dumps({"opengnb": {"archiveSha256": "0"*64}}), "utf-8")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            mac.extract_sources(self.archive, self.work)
        with patch.object(mac, "MAC_INPUTS_SHA256", digest):
            mac.extract_sources(self.archive, self.work)
        self.assertTrue((self.work / mac.DARWIN_DRIVER).is_file())

    def test_metadata_validation_precedes_extraction(self):
        symlink = zipfile.ZipInfo("gnb/src/link.c")
        symlink.create_system = 3
        symlink.external_attr = (stat.S_IFLNK | 0o777) << 16
        for name in ("gnb/src/../../unsafe.c", "/a", "C:/bad", r"gnb\src\bad.c",
                     "gnb/src/cli/GNB.C", "gnb/src//nested/file.h", symlink):
            with self.subTest(name=name):
                self.create((name,))
                with self.assertRaises(ValueError):
                    mac.extract_sources(self.archive, self.work)
                self.assertEqual(list(self.work.iterdir()), [])

    def test_local_mac_only(self):
        for condition in (patch.object(sys, "platform", "win32"),
                          patch.dict(os.environ, CI="true"),
                          patch.dict(os.environ, GITHUB_ACTIONS="true")):
            with condition, self.assertRaisesRegex(ValueError, "locally"):
                mac.build(self.archive)
        self.run_command.assert_not_called()

    def test_archive_and_scratch_outside_repo(self):
        with patch.object(tempfile, "gettempdir", return_value=str(self.root)):
            with self.assertRaisesRegex(ValueError, "outside YQdesk"):
                mac.build(self.archive)
        with self.assertRaisesRegex(ValueError, "outside YQdesk"):
            mac.build(self.manifest)
        self.run_command.assert_not_called()

    def test_only_two_build_targets_and_existing_host_script(self):
        def check_inputs(command, cwd, **kwargs):
            if command[0] != "/usr/bin/make":
                return
            driver = (cwd / mac.DARWIN_DRIVER).read_text("utf-8")
            for expected in ("init_tun_darwin", "read_tun_darwin", "close(fd)", "dup(STDIN_FILENO)",
                             "close(STDIN_FILENO)", "FD_CLOEXEC", "getsockopt", "UTUN_OPT_IFNAME",
                             "YQDESK_UTUN_FD_V1"):
                self.assertIn(expected, driver)
            self.assertNotIn("_script(", driver)
            self.assertNotIn("setifmtu", driver)
            self.assertNotIn("if_loop_darwin.sh", (cwd / "src/cli/gnb.c").read_text("utf-8"))

        self.run_command.side_effect = check_inputs
        mac.build(self.archive)
        make, host = self.run_command.call_args_list
        self.assertEqual(make.args[0], ["/usr/bin/make", "-f", "Makefile.Darwin", "gnb", "gnb_ctl"])
        self.assertEqual(host.args[0], ["/bin/bash", "tools/build-macos-host.sh"])
        self.assertNotIn("MAKEFLAGS", make.kwargs["env"])
        self.assertNotIn("BASH_ENV", host.kwargs["env"])
        self.assertEqual(host.kwargs["cwd"], self.root)
        scratch = make.kwargs["cwd"]
        self.assertEqual(host.kwargs["env"]["YQDESK_MAC_GNB_DIR"], str(scratch))
        self.assertEqual(os.environ["YQDESK_MAC_GNB_DIR"], "unused")
        self.assertFalse(scratch.exists())

    def test_unrecognized_script_hook_stops_before_make(self):
        self.create(loop="unknown")
        with self.assertRaisesRegex(ValueError, "script hooks"):
            mac.build(self.archive)
        self.run_command.assert_not_called()

    def test_make_or_host_failure_removes_sources(self):
        for stage in (0, 1):
            self.run_command.reset_mock()
            self.run_command.side_effect = [None] * stage + [subprocess.CalledProcessError(1, "fixture")]
            with self.assertRaises(subprocess.CalledProcessError):
                mac.build(self.archive)
            self.assertEqual(self.run_command.call_count, stage + 1)
            self.assertFalse(self.run_command.call_args_list[0].kwargs["cwd"].exists())


@unittest.skipUnless(shutil.which("bash"), "host entry point requires Bash")
class MacKitEntryTests(unittest.TestCase):
    def test_xcode_tool_paths(self):
        probe = """
        uname() { if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi; }
        dirname() { echo tools; }
        printenv() { /usr/bin/printenv "$@"; }
        cargo() { type -P flutter; exit 0; }
        export PATH="$PWD/bin" FLUTTER_ROOT="$PWD/SDK dir"
        source "$0"
        """
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            entry = "tools/build-macos-host.sh"
            (root / "tools").mkdir()
            shutil.copyfile(mac.ROOT / entry, root / entry)
            def tool(path):
                exe = root / path
                exe.parent.mkdir(parents=True, exist_ok=True)
                exe.write_bytes(b"#!/bin/sh\nexit 1\n")
                exe.chmod(0o755)

            def run(**overrides):
                env = {k: v for k, v in os.environ.items() if "CMAKE" not in k}
                env.update(BASH_ENV="", YQDESK_MAC_GNB_DIR="", **overrides)
                return subprocess.run(["bash", "-c", probe, entry], cwd=root, env=env,
                                      capture_output=True, text=True, check=True)

            tool("SDK dir/bin/flutter")
            missing = run()
            self.assertIn("CMAKE", missing.stderr)
            self.assertTrue(missing.stdout.strip().endswith("/SDK dir/bin/flutter"))
            cmake = "CMake dir/cmake"
            tool(cmake)
            self.assertNotIn("CMAKE", run(CMAKE=cmake).stderr)
            self.assertNotIn("CMAKE", run(CMAKE="missing", CMAKE_aarch64_apple_darwin=cmake).stderr)
            tool("bin/flutter")
            tool("bin/cmake")
            existing = run()
            self.assertNotIn("CMAKE", existing.stderr)
            self.assertFalse(existing.stdout.strip().endswith("/SDK dir/bin/flutter"))
            self.assertTrue(existing.stdout.strip().endswith("/bin/flutter"))

    def test_kit_delegates_once_and_never_silently_loses_gnb(self):
        # Stop before invoking an actual compiler or the native Mac tools.
        probe = """
        uname() { if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi; }
        exec() { echo "$@"; exit 0; }
        cargo() { echo native; exit 0; }
        source "$0"
        """
        with tempfile.TemporaryDirectory() as folder:
            kit = Path(folder)
            root = kit / "Mac source"
            (root / "tools").mkdir(parents=True)
            entry = "tools/build-macos-host.sh"
            shutil.copyfile(mac.ROOT / entry, root / entry)

            def run(gnb_dir=""):
                return subprocess.run(["bash", "-c", probe, entry], cwd=root,
                                      env=dict(os.environ, BASH_ENV="", YQDESK_MAC_GNB_DIR=gnb_dir),
                                      capture_output=True, text=True)

            self.assertEqual(run().stdout.strip(), "native")
            (kit / "CODEX-MAC.md").touch()
            self.assertNotEqual(run().returncode, 0)
            (kit / "gnb-1.7.0-mac-build-inputs.zip").touch()
            self.assertEqual(run().stdout.strip(),
                             "python3 -B tools/build_macos_gnb_host.py ../gnb-1.7.0-mac-build-inputs.zip")
            self.assertEqual(run("prebuilt").stdout.strip(), "native")


if __name__ == "__main__":
    unittest.main()
