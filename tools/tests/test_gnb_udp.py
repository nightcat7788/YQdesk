"""Offline synthetic evidence only. No engine, capture or network access."""
import importlib.util
import io
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location(
    "check_gnb_udp", Path(__file__).resolve().parents[1] / "check_gnb_udp.py")
udp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(udp)


def check(rows):
    return udp.review(io.StringIO(",".join(udp.HEADER) + "\n" + "\n".join(rows)))


def incident():
    # Approximate the reported cadence, not an imported capture.
    return [f"{tick},udp,e1,{sport},e2,{18467 + i}"
            for i, tick in enumerate(range(0, 60000, 109))
            for sport in range(10001, 10006)]


class GnbUdp(unittest.TestCase):
    def test_five_sockets_rotating_destinations(self):
        data = check(incident())
        self.assertEqual(data["packets"], 2755)
        self.assertEqual(data["longest_run"], 551)
        self.assertEqual(data["adjacent_steps"], 550)
        self.assertEqual(data["peak_distinct_1s"], 50)
        self.assertEqual(data["first_alert_ms"], 109)
        self.assertEqual(data["verdict"], "hold")
        self.assertNotIn("18467", str(data))

    def test_fixed_port_duplicates_and_rolling_boundary(self):
        rows = ["0,on,,,,"]
        rows.extend(f"{ms},udp,e1,9090,e2,9002" for ms in range(950, 1999))
        rows.extend(["1999,udp,e1,9090,e2,9050", "2000,off,,,,"])
        data = check(rows)
        self.assertEqual(data["peak_distinct_1s"], 2)
        self.assertEqual(data["verdict"], "needs_field_review")
        self.assertEqual(check(["0,udp,e1,1,e2,1", "1000,udp,e1,1,e2,10"])["peak_distinct_1s"], 1)

    def test_cross_second_interleaved_rotating_sources_and_wrap(self):
        data = check(["999,udp,e1,9,e2,2", "1000,udp,e1,9,e4,1",
                      "1001,udp,e1,10,e2,1", "1005,udp,e1,11,e2,65535"])
        self.assertEqual(data["longest_run"], 3)
        self.assertEqual(data["first_alert_ms"], 1001)

    def test_interleaved_same_target_keepalive_cannot_hide_new_neighbour(self):
        for first, second in [(18467, 18468), (9002, 9001), (65535, 1), (1, 65535)]:
            with self.subTest(first=first, second=second):
                data = check([f"900,udp,e1,1,e2,{first}", "915,udp,e1,2,e2,997",
                              f"1009,udp,e1,3,e2,{second}", f"1010,udp,e1,4,e2,{second}"])
                self.assertEqual(data["first_alert_ms"], 1009)
                self.assertEqual(data["interleaved_steps"], 1)
                self.assertEqual(data["longest_run"], 1)
                self.assertEqual(data["verdict"], "hold")

    def test_window_refresh_eviction_and_target_separation(self):
        rows = ["0,udp,e1,11,e2,99", "10,udp,e1,12,e2,99",
                "500,udp,e1,11,e2,99", "700,udp,e1,13,e2,50"]
        self.assertEqual(check(rows + ["1499,udp,e1,14,e2,100"])["interleaved_steps"], 1)
        clear = check(rows + ["1499,udp,e1,14,e3,100", "1500,udp,e1,15,e2,100"])
        self.assertEqual(clear["interleaved_steps"], 0)
        self.assertEqual(clear["peak_distinct_1s"], 3)
        self.assertEqual(clear["verdict"], "needs_field_review")

    def test_duplicate_burst_preserves_packet_count_without_new_flows(self):
        data = check(["0,udp,e1,10,e2,42"] * 20000 + ["1000,udp,e1,10,e2,95"])
        self.assertEqual(data["peak_distinct_1s"], 1)
        self.assertEqual(data["packets"], 20001)
        self.assertEqual(data["verdict"], "needs_field_review")

    def test_stop_and_outage_independent(self):
        data = check(["0,off,,,,", "1,udp,e1,1,e2,9002",
                      "2,on,,,,", "3,udp,e1,1,e2,9002"])
        self.assertEqual(data["after_off"], 1)
        self.assertEqual(data["verdict"], "hold")
        self.assertEqual(check(["0,outage,,,,"])["verdict"], "hold")

    def test_invalid_or_blank_never_clears_the_gate(self):
        for rows in ([], ["1,off,,,,"], ["1,udp,e1,1,192.0.2.1,1"],
                     ["2,on,,,,", "1,udp,e1,1,e2,1"], ["0,udp,e1,1,e2,65536"],
                     ["1,udp,e1,0,e2,2"], ["0,off,private,,,"]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                check(rows)
