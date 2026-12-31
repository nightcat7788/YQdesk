"""Offline review of sanitized, single-host GNB egress. Never opens a socket."""

import argparse
import csv
import json
import re
from collections import Counter, OrderedDict


HEADER = ["time_ms", "event", "source", "src_port", "target", "dst_port"]


def number(raw, hi):
    if not re.fullmatch(r"[0-9]{1,12}", raw) or not 0 <= int(raw) <= hi:
        raise ValueError("invalid number")
    return int(raw)


def review(stream):
    rows = csv.reader(stream, strict=True)
    if next(rows, None) != HEADER:
        raise ValueError("schema")
    # Keep just the latest timestamp per tuple, in expiry order. Repeated
    # keepalives or video packets must not allocate an entry per packet.
    active = OrderedDict()
    ports = Counter()
    # Group by destination, so rotating source sockets cannot hide a run.
    runs = {}
    result = dict(packets=0, peak_distinct_1s=0, longest_run=0, after_off=0,
                  outages=0, adjacent_steps=0, interleaved_steps=0, first_alert_ms=None)
    last = -1
    enabled = None
    for row in rows:
        timestamp, event, source, src, target, dst = row
        now = number(timestamp, 999999999999)
        if now < last:
            raise ValueError("order")
        last = now
        if event in ("off", "on", "outage"):
            if any(row[2:]):
                raise ValueError("unexpected fields")
            if event == "outage":
                result["outages"] += 1
                if result["first_alert_ms"] is None:
                    result["first_alert_ms"] = now
            else:
                enabled = event == "on"
            continue
        if event != "udp" or not all(re.fullmatch(r"e[0-9]{1,5}", i)
                                     for i in (source, target)):
            raise ValueError("use opaque endpoint IDs")
        sport, port = number(src, 65535), number(dst, 65535)
        if not sport or not port:
            raise ValueError("port")
        # Half-open sliding window. Distinct tuples are not conntrack NEW events.
        while active and next(iter(active.values())) <= now - 1000:
            (_, _, old_target, old_port), _ = active.popitem(last=False)
            old = (old_target, old_port)
            ports[old] -= 1
            if not ports[old]:
                del ports[old]
        flow = (source, sport, target, port)
        new_port = (target, port) not in ports
        if flow in active:
            active.move_to_end(flow)
        else:
            ports[target, port] += 1
        active[flow] = now
        result["packets"] += 1
        result["peak_distinct_1s"] = max(result["peak_distinct_1s"], len(active))
        if enabled is False:
            result["after_off"] += 1
            if result["first_alert_ms"] is None:
                result["first_alert_ms"] = now
        previous, direction, length = runs.get(target, (None, 0, 0))
        if port == previous:
            continue
        step = 0 if previous is None else port - previous
        if abs(step) == 65534:
            step = -1 if step > 0 else 1
        if abs(step) == 1:
            length = length + 1 if direction == step else 2
            result["adjacent_steps"] += 1
            if result["first_alert_ms"] is None:
                result["first_alert_ms"] = now
        else:
            length = 1
            # An unrelated packet to the same target can break an otherwise
            # consecutive run. Flag new neighbouring ports within the window
            # separately; don't inflate the observed uninterrupted run.
            if new_port and ((target, port % 65535 + 1) in ports or
                             (target, (port - 2) % 65535 + 1) in ports):
                result["interleaved_steps"] += 1
                if result["first_alert_ms"] is None:
                    result["first_alert_ms"] = now
        runs[target] = (port, step, length)
        result["longest_run"] = max(result["longest_run"], length)
    if not result["packets"] and result["first_alert_ms"] is None:
        raise ValueError("no data")
    # Even a clean trace cannot establish coverage, real WAN recovery or causality.
    result["verdict"] = "hold" if result["first_alert_ms"] is not None else "needs_field_review"
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv_file")
    args = parser.parse_args()
    try:
        with open(args.csv_file, encoding="utf-8-sig", newline="") as f:
            result = review(f)
    except (OSError, ValueError, csv.Error):
        print(json.dumps({"verdict": "invalid_or_incomplete"}))
        return 1
    print(json.dumps(result, sort_keys=True))
    return 1 if result["verdict"] == "hold" else 2


if __name__ == "__main__":
    raise SystemExit(main())
