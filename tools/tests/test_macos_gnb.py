"""Synthetic marker tests only. No Mac tools or real binaries are executed."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from check_macos_gnb import check_pair


HEADER = b"\xcf\xfa\xed\xfe" + b"\0" * 8 + b"\x02" + b"\0" * 19
VERSION = b"GNB version 1.7.0 protocol version 1.7.0\0"
OLD = b"GNB version Dev 1.7.0  protocol version 1.7.0\0"
UTUN = b"YQDESK_UTUN_FD_V1\0"


class MacGnbTests(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.engine = self.root / "gnb"
        self.ctl = self.root / "gnb_ctl"
        self.engine.write_bytes(HEADER + VERSION + UTUN + b"node-detect-worker\0multi-socket\0port-detect\0")
        self.ctl.write_bytes(HEADER + VERSION + b"GNB Ctl\0status\0address-secure\0")

    def test_release_pair(self):
        check_pair(self.root)

    def test_requires_inherited_utun_in_engine(self):
        original = self.engine.read_bytes()
        self.ctl.write_bytes(self.ctl.read_bytes() + UTUN)
        for marker in (b"", b"YQDESK_UTUN_FD_V10\0"):
            self.engine.write_bytes(original.replace(UTUN, marker))
            with self.assertRaisesRegex(ValueError, "inherited utun"):
                check_pair(self.root)

    def test_rejects_missing_index_port_control(self):
        self.engine.write_bytes(self.engine.read_bytes().replace(b"port-detect\0", b""))
        with self.assertRaisesRegex(ValueError, "missing required"):
            check_pair(self.root)

    def test_both_tools_must_match(self):
        for path in (self.engine, self.ctl):
            original = path.read_bytes()
            for bad in (OLD, VERSION + OLD, b"", VERSION.replace(b"protocol version 1.7.0",
                                                                  b"protocol version 1.6.0")):
                with self.subTest(name=path.name, bad=bad), self.assertRaisesRegex(ValueError, path.name):
                    path.write_bytes(original.replace(VERSION, bad))
                    check_pair(self.root)
            path.write_bytes(original)

    def test_rejects_missing_or_wrong_tool(self):
        self.ctl.unlink()
        with self.assertRaisesRegex(ValueError, "gnb_ctl"):
            check_pair(self.root)
        self.ctl.write_bytes(self.engine.read_bytes())
        with self.assertRaisesRegex(ValueError, "gnb_ctl"):
            check_pair(self.root)

    def test_required_network_switches(self):
        original = self.engine.read_bytes()
        for option in (b"multi-socket", b"node-detect-worker"):
            with self.subTest(option=option), self.assertRaisesRegex(ValueError, "options"):
                self.engine.write_bytes(original.replace(option, b""))
                check_pair(self.root)

    def test_rejects_unthinned_or_non_executable(self):
        original = self.engine.read_bytes()
        for bad in (b"\xca\xfe\xba\xbe" + original[4:], original[:12] + b"\x06" + original[13:]):
            with self.assertRaisesRegex(ValueError, "native Mac executable"):
                self.engine.write_bytes(bad)
                check_pair(self.root)


if __name__ == "__main__":
    unittest.main()
