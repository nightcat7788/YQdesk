"""Exercise local Mac packaging with synthetic data and mocked subprocesses."""
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import build_macos_gnb_host as mac


class MacHostArchiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.root = self.base / "workspace"
        self.manifest = self.root / "packaging/windows/gnb-win64.json"
        self.manifest.parent.mkdir(parents=True)
        self.archive = self.base / "test archive.zip"
        self.selected = ("gnb/Makefile.inc", "gnb/Makefile.Darwin",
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

    def create(self, extra=()):
        with zipfile.ZipFile(self.archive, "w") as package:
            for name in self.selected + tuple(extra):
                if isinstance(name, str) and "\\" in name:
                    # ZipInfo converts backslashes at construction on Windows.
                    raw_name = name
                    name = zipfile.ZipInfo()
                    name.filename = raw_name
                package.writestr(name, b"fixture")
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

    def test_make_or_host_failure_removes_sources(self):
        for stage in (0, 1):
            self.run_command.reset_mock()
            self.run_command.side_effect = [None] * stage + [subprocess.CalledProcessError(1, "fixture")]
            with self.assertRaises(subprocess.CalledProcessError):
                mac.build(self.archive)
            self.assertEqual(self.run_command.call_count, stage + 1)
            self.assertFalse(self.run_command.call_args_list[0].kwargs["cwd"].exists())


if __name__ == "__main__":
    unittest.main()
