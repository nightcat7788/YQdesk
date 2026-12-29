"""Only synthetic Darwin outputs and connected UDP sockets on IPv4 loopback."""
import contextlib
import importlib.util
import io
import json
import socket
import tempfile
import unittest
from argparse import Namespace
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from unittest.mock import MagicMock, call, patch


SPEC = importlib.util.spec_from_file_location(
    "mac_pair", Path(__file__).resolve().parents[1] / "test-gnb-pair-macos.py")
mac = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(mac)

LOCAL = "10.199.0.2"
PEER = "10.199.0.1"
CONFIG = """en0: flags=8863<UP,BROADCAST,RUNNING,SIMPLEX,MULTICAST> mtu 1500
    inet 192.168.9.2 netmask 0xffffff00
utun4: flags=8051<UP,POINTOPOINT,RUNNING,MULTICAST> mtu 1380
    inet 10.199.0.2 --> 10.199.0.1 netmask 0xffffff00
"""
ROUTE = """   route to: 10.199.0.1
destination: 10.199.0.0
       mask: 255.255.255.0
  interface: utun4
      flags: <UP,DONE,STATIC>
"""


class MacPairTests(unittest.TestCase):
    def setUp(self):
        self.args = Namespace(local_address=LOCAL, peer_address=PEER, interface_alias=None,
                              port=49372, timeout_seconds=30)

    def test_only_private_ipv4(self):
        for peer in ("localhost", "10.1", "::1", "127.0.0.1", "224.0.0.9", "172.32.0.1",
                     "203.0.113.7", "10.1.3.1\n", LOCAL):
            with self.subTest(peer=peer), self.assertRaisesRegex(mac.ProbeError, "invalid-address"):
                mac.validate_addresses(LOCAL, peer)

    def test_darwin_route_selection(self):
        for device in ("tun2", "utun4"):
            with patch.object(mac, "read_network", side_effect=[
                    CONFIG.replace("utun4", device), ROUTE.replace("utun4", device)]) as lookup, \
                    patch.object(mac.socket, "if_nametoindex", return_value=14):
                self.assertEqual(mac.select_interface(LOCAL, PEER, None), (device, 14))
                self.assertEqual(lookup.call_args_list, [
                    call("/sbin/ifconfig", "-a"), call("/sbin/route", "-n", "get", "-inet", PEER)])

    def test_reject_wrong_or_ambiguous_route(self):
        cases = [
            (CONFIG.replace("192.168.9.2", PEER), ROUTE, None, "peer-is-local"),
            (CONFIG + CONFIG.replace("utun4", "tun1"), ROUTE, "utun4", "address-mismatch"),
            (CONFIG.replace(LOCAL, "10.199.0.8"), ROUTE, None, "address-mismatch"),
            (CONFIG.replace("utun4", "en1"), ROUTE, None, "adapter-mismatch"),
            (CONFIG.replace("RUNNING", ""), ROUTE, None, "adapter-mismatch"),
            (CONFIG, ROUTE, "utun9", "adapter-mismatch"),
            (CONFIG, ROUTE.replace("utun4", "en0"), None, "route-mismatch"),
            (CONFIG, ROUTE.replace("STATIC", "REJECT"), None, "route-mismatch"),
            (CONFIG, ROUTE.replace("10.199.0.0", "default"), None, "route-mismatch"),
            (CONFIG, ROUTE + ROUTE, None, "route-mismatch"),
        ]
        for config, route, alias, failure in cases:
            with self.subTest(failure=failure), \
                    patch.object(mac, "read_network", side_effect=[config, route]), \
                    self.assertRaisesRegex(mac.ProbeError, failure):
                mac.select_interface(LOCAL, PEER, alias)

    def test_bound_interface_and_recheck(self):
        fake = MagicMock()
        fake.getsockopt.return_value = 14
        fake.getsockname.return_value = (LOCAL, 49372)
        fake.getpeername.return_value = (PEER, 49372)
        identity = mac.identity(b"a" * 32, b"b" * 32)
        with patch.object(mac.platform, "system", return_value="Darwin"), \
                patch.object(mac.socket, "socket") as factory, \
                patch.object(mac, "exchange", return_value=identity), \
                patch.object(mac.time, "time_ns", side_effect=[1000000000, 4000000000, 5000000000]), \
                patch.object(mac, "select_interface", side_effect=[
                    ("utun4", 14), ("utun4", 14), ("utun4", 14), ("utun4", 15)]):
            factory.return_value.__enter__.return_value = fake
            report = mac.probe(self.args)
            fake.setsockopt.assert_called_once_with(socket.IPPROTO_IP, 25, 14)
            fake.bind.assert_called_once_with((LOCAL, 49372))
            fake.connect.assert_called_once_with((PEER, 49372))
            self.assertEqual(report, {
                "schema": "yqdesk.gnb-pair.v2", "overlayVerified": True,
                "localRunId": "3BA3F5F43B92602683C19AEE62A20342",
                "peerRunId": "BDB339768BC5E4FECBE55A442056919B", "pairId": "89E5FDF0327E4B9F",
                "startedUnixMs": 1000, "finishedUnixMs": 4000, "servicePeer": "unknown",
                "serviceSampleUnixMs": None, "underlayDirectVerified": False, "failure": None})
            with self.assertRaisesRegex(mac.ProbeError, "route-mismatch"):
                mac.probe(self.args)

    def test_cli_requires_darwin_and_preserves_reports(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(mac.platform, "system", return_value="Linux"), \
                patch.object(mac, "read_network") as lookup, contextlib.redirect_stdout(io.StringIO()) as output:
            file = Path(folder) / "B.json"
            args = ["--local-address", LOCAL, "--peer-address", PEER, "--report-path", str(file)]
            self.assertEqual(mac.main(args), 1)
            original = file.read_text(encoding="utf-8")
            self.assertEqual(json.loads(original)["failure"], "macos-required")
            self.assertEqual(mac.main(args), 1)
            self.assertEqual(original, file.read_text(encoding="utf-8"))
            self.assertNotIn(LOCAL, output.getvalue())
            self.assertNotIn(PEER, output.getvalue())
            lookup.assert_not_called()

    def test_real_loopback_only(self):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as a, \
                socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as b:
            for endpoint in (a, b):
                endpoint.bind(("127.0.0.1", 0))
            a.connect(b.getsockname())
            b.connect(a.getsockname())
            with ThreadPoolExecutor(max_workers=2) as pool:
                left, right = pool.map(lambda s: mac.exchange(s, 6), (a, b))
            self.assertEqual(left["pairId"], right["pairId"])
            self.assertNotEqual(left["localRunId"], right["localRunId"])
            self.assertEqual(left["localRunId"], right["peerRunId"])
            self.assertEqual(left["peerRunId"], right["localRunId"])
            b.send(b"YQG1 Q " + b"e" * 32)
            b.send(b"YQG1 A " + b"a" * 32 + b" " + b"e" * 32)
            with self.assertRaisesRegex(mac.ProbeError, "exchange-timeout"):
                mac.exchange(a, 0.3)
            self.assertIsNone(a.gettimeout())


if __name__ == "__main__":
    unittest.main()
