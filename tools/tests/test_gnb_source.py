"""Regression checks for packaging and Git. No real engine or credentials needed."""
import hashlib
import io
import json
import lzma
import os
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_gnb_source as guard


class SourceIsolationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "payload.zip"

    def archive(self, files):
        with zipfile.ZipFile(self.path, "w") as z:
            for name, data in files.items():
                z.writestr(name, data)

    def windows(self, **files):
        self.archive({"LICENSE": guard.LICENSE, **files})
        guard.check_archive(self.path, windows=True)

    def test_reduced_windows(self):
        self.windows(**{"data/app.so": b"ELF"})

    def test_legacy_or_disguised_source(self):
        for name, data in [
            ("gnb/opengnb-source.zip", b"old"),
            ("data/gnb/private.c", b"code"),
            ("data/asset.bin", b'PK\x03\x04hidden'),
            ("data/icon.png", b'#include "gnb_core.h"\n'),
            ("gnb/gnb.exe", b"changed"),
            ("gnb/../data/info", b"unsafe"),
            ("GNB/NOTICE.txt", b"unknown"),
        ]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.windows(**{name: data})

    def test_upgrade_fixture_requires_a_complete_historical_runtime(self):
        runtime = {f"gnb/{key}": key.encode() for key in guard.RUNTIME}
        baseline = {key: hashlib.sha256(key.encode()).hexdigest().upper()
                    for key in guard.RUNTIME}
        lock = self.path.with_suffix(".json")
        lock.write_text(json.dumps({"files": baseline}))
        for flag, other in [("previous_17", "previous_18_23"), ("previous_18_23", "previous_17")]:
            with self.subTest(flag=flag), patch.object(guard, flag.upper(), lock):
                self.archive({"LICENSE": guard.LICENSE})
                with self.assertRaisesRegex(ValueError, "partial"):
                    guard.check_archive(self.path, windows=True, **{flag: True})
                self.archive({"LICENSE": guard.LICENSE, **runtime})
                self.assertEqual(guard.check_archive(self.path, windows=True, **{flag: True}),
                                 b"NOTICE.txt")
                with self.assertRaisesRegex(ValueError, "digest mismatch"):
                    guard.check_archive(self.path, windows=True)
                with self.assertRaisesRegex(ValueError, "digest mismatch"):
                    guard.check_archive(self.path, windows=True, **{other: True})
                with self.assertRaisesRegex(ValueError, "Windows baseline"):
                    guard.check_archive(self.path, **{flag: True})
        with self.assertRaisesRegex(ValueError, "Windows baseline"):
            guard.check_archive(self.path, windows=True, previous_17=True, previous_18_23=True)

    def test_upgrade_switch_cannot_override_distribution_or_single_archive(self):
        cli = [sys.executable, "-B", guard.__file__]
        pair = ["--windows", "old.zip", "--setup", "old.exe"]
        flags = ["--upgrade-from-17", "--upgrade-from-18-23"]
        for flag in flags:
            for args in [[], pair[:2], pair[2:], [*pair, "--distribution"], [*pair, "--tracked"],
                         [*pair, "--archive", "other.zip"]]:
                with self.subTest(flag=flag, args=args):
                    result = subprocess.run([*cli, flag, *args], capture_output=True)
                    self.assertEqual(result.returncode, 2)
                    self.assertIn(f"{flag} requires".encode(), result.stderr)
        result = subprocess.run([*cli, *flags, *pair], capture_output=True)
        self.assertEqual(result.returncode, 2)

    def test_extra_lock_entry_cannot_permit_source(self):
        d = json.loads(guard.LOCK.read_bytes())
        d["files"]["opengnb-source.zip"] = hashlib.sha256(b"abc").hexdigest()
        lock = self.path.with_suffix(".json")
        lock.write_text(json.dumps(d))
        with patch.object(guard, "LOCK", lock), self.assertRaisesRegex(ValueError, "allowlist"):
            self.windows()

    def test_git_inputs(self):
        guard.inspect_data("crates/yq-core/src/gnb.rs", b"fn connect() {}", tracked=True)
        for name, data in [("gnb/src/other.c", b"dummy"), ("vendor/gnb_core.h", b"x"),
                           ("log.txt", b"#define GNB_CORE 12"), ("asset", b"PK\x03\x04")]:
            with self.subTest(name=name), self.assertRaises(ValueError):
                guard.inspect_data(name, data, tracked=True)

    def test_license_required(self):
        self.archive({"README": b"hello"})
        with self.assertRaisesRegex(ValueError, "missing Apache"):
            guard.check_archive(self.path, windows=True)
        with self.assertRaisesRegex(ValueError, "differs"):
            self.windows(LICENSE=b"unsigned")

    def test_other_target_archives(self):
        self.archive({"assets/YQdesk-LICENSE.txt": guard.LICENSE})
        guard.check_archive(self.path)
        path = self.path.with_suffix(".tar.gz")
        with tarfile.open(path, "w:gz") as tar:
            record = tarfile.TarInfo("LICENSE")
            record.size = len(guard.LICENSE)
            tar.addfile(record, io.BytesIO(guard.LICENSE))
        guard.check_archive(path)

    def make_setup(self, payload):
        chunk = lzma.compress(payload, format=lzma.FORMAT_RAW,
                              filters=[{"id": lzma.FILTER_LZMA2, "dict_size": 4096}])
        self.path.write_bytes(b"MZ Inno Setup Setup Data zlb\x1a\x00" + chunk)

    def test_installer_rejects_old_or_nested_archives(self):
        self.make_setup(guard.LICENSE)
        guard.check_setup(self.path)
        self.archive({"renamed.txt": b"test"})
        for extra in (b"opengnb-source.zip", b"gnb/src/core.c", self.path.read_bytes()):
            self.make_setup(guard.LICENSE + extra)
            with self.assertRaisesRegex(ValueError, "embedded"):
                guard.check_setup(self.path)

    def test_installer_needs_the_same_runtime_notice_as_the_zip(self):
        self.make_setup(guard.LICENSE + b"old engine notice")
        guard.check_setup(self.path, expected_notice=b"old engine notice")
        with self.assertRaisesRegex(ValueError, "GNB notice"):
            guard.check_setup(self.path, expected_notice=b"new engine notice")

    def test_marker_inside_lzma2_data_does_not_split_the_payload(self):
        # A stored LZMA2 block keeps the marker literal and fully deterministic.
        for extra in (b"", b"\n#include \"gnb_core.h\"\n"):
            data = guard.LICENSE + b"zlb\x1a\x3b" + extra
            block = b"\x01" + (len(data) - 1).to_bytes(2, "big") + data + b"\x00"
            self.path.write_bytes(b"MZ Inno Setup Setup Data zlb\x1a\x00" + block)
            if extra:
                with self.assertRaisesRegex(ValueError, "embedded"):
                    guard.check_setup(self.path)
            else:
                guard.check_setup(self.path)

    def test_installer_rejects_a_second_stream_or_truncated_stream(self):
        self.make_setup(guard.LICENSE)
        raw = self.path.read_bytes()
        self.path.write_bytes(raw + raw[raw.index(b"zlb\x1a"):])
        with self.assertRaisesRegex(ValueError, "second installer stream"):
            guard.check_setup(self.path)
        self.path.write_bytes(raw[:-1])
        with self.assertRaisesRegex(ValueError, "invalid or oversized"):
            guard.check_setup(self.path)

    def test_unreadable_installer_fails_closed(self):
        self.path.write_bytes(b"MZ")
        with self.assertRaisesRegex(ValueError, "layout"):
            guard.check_setup(self.path)

    def test_rights_approval_is_bound_to_manifest(self):
        key = "YQDESK_GNB_REDISTRIBUTION_SHA256"
        for wrong in ("", "yes", "0"*64):
            with patch.dict(os.environ, {key: wrong}), self.assertRaises(ValueError):
                guard.check_distribution()
        digest = hashlib.sha256(guard.LOCK.read_bytes()).hexdigest()
        with patch.dict(os.environ, {key: digest}):
            guard.check_distribution()
