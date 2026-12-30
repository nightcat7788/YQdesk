"""Measure Windows release DLL startup and polling in fresh, isolated profiles.

Run: python tools/bench-ffi-idle.py target/release/yq_ffi.dll --runs 5
Requires psutil. Measures the native runtime, excluding the Flutter engine.
No access setup is performed. Private/RSS deltas include the DLL and loader.
"""

import argparse
import ctypes as c
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import time

import psutil


def sample(dll, seconds, timeline=None):
    process = psutil.Process()
    with tempfile.TemporaryDirectory(prefix="yq-idle-") as tmp, os.add_dll_directory(str(dll.parent)):
        os.environ["YQDESK_PROGRAM_DATA"] = str(Path(tmp) / "service")
        profile = str(Path(tmp) / "user").encode()
        start_mem = process.memory_info()
        threads = process.num_threads()
        def checkpoint(elapsed):
            if timeline is not None:
                mem = process.memory_info()
                timeline.append(dict(seconds=elapsed,
                                     private_delta=mem.private - start_mem.private,
                                     rss_delta=mem.rss - start_mem.rss,
                                     threads_delta=process.num_threads() - threads))

        start = time.perf_counter()
        api = c.CDLL(str(dll))
        loaded = time.perf_counter()
        api.yq_ffi_init.argtypes = [c.c_char_p]
        api.yq_ffi_shutdown.restype = None
        api.yq_ffi_free_string.argtypes = [c.c_void_p]
        api.yq_ffi_free_string.restype = None
        # Resolve the same optional fast path as the Flutter app.
        poll = getattr(api, "yq_ffi_get_ui_json_since_v3", None)
        if poll is None:
            poll = getattr(api, "yq_ffi_get_ui_json_since_v2", None)
        if poll is None:
            poll = getattr(api, "yq_ffi_get_ui_json_since", api.yq_ffi_get_state_json_since)
        poll.argtypes = [c.c_uint64, c.POINTER(c.c_uint64)]
        poll.restype = c.c_void_p
        revision = c.c_uint64()
        bound = time.perf_counter()
        if api.yq_ffi_init(profile):
            raise RuntimeError("Native initialization failed")
        initialized = time.perf_counter()

        def read():
            ptr = poll(revision.value, c.byref(revision))
            if not ptr:
                return None
            try:
                return c.string_at(ptr)
            finally:
                api.yq_ffi_free_string(ptr)

        try:
            raw = read()
            initial = time.perf_counter()
            state = json.loads(raw)
            if state["allowRemote"] or not state["needsAccessSetup"]:
                raise RuntimeError("Unexpected access settings in isolated profile")
            updates = changes = total = 0
            poll_ns = 0
            checkpoint(0)
            for i in range(seconds * 5):
                time.sleep(max(0, initial + (i + 1) * 0.2 - time.perf_counter()))
                started = time.perf_counter_ns()
                payload = read()
                poll_ns += time.perf_counter_ns() - started
                if payload is not None:
                    updates += 1
                    total += len(payload)
                    changes += payload != raw
                    raw = payload
                if (i + 1) % 150 == 0 or i + 1 == seconds * 5:
                    checkpoint((i + 1) // 5)
            end_mem = process.memory_info()
            return {
                "first_snapshot_ms": round((initial - start) * 1000, 2),
                "load_ms": round((loaded - start) * 1000, 2),
                "bind_ms": round((bound - loaded) * 1000, 2),
                "init_ms": round((initialized - bound) * 1000, 2),
                "read_ms": round((initial - initialized) * 1000, 2),
                "private_delta_mib": round((end_mem.private - start_mem.private) / 2**20, 2),
                "rss_delta_mib": round((end_mem.rss - start_mem.rss) / 2**20, 2),
                "threads_delta": process.num_threads() - threads,
                "returned_snapshots": updates,
                "changed_snapshots": changes,
                "bytes_after_first": total,
                "poll_total_us": round(poll_ns / 1000, 2),
            }
        finally:
            api.yq_ffi_shutdown()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dll", type=Path)
    parser.add_argument("--baseline", type=Path, help="Alternate with an earlier DLL in separate processes")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--seconds", type=int, default=6)
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    parser.add_argument("--timeline", type=Path,
                        help="Single isolated run. Write private/RSS byte deltas every 30 s")
    args = parser.parse_args()
    if args.runs < 1 or args.seconds < 1:
        parser.error("runs and seconds must be positive")
    path = args.dll.resolve(strict=True)
    if args.timeline:
        if args.child or args.baseline:
            parser.error("timeline takes a single DLL")
        points = []
        with args.timeline.open("x", encoding="utf8") as f:
            result = sample(path, args.seconds, points)
            json.dump(dict(summary=result, timeline=points), f, indent=2)
            f.write("\n")
        print(json.dumps(result))
    elif args.child:
        print(json.dumps(sample(path, args.seconds)))
    else:
        targets = [("current", path)]
        if args.baseline:
            targets.insert(0, ("baseline", args.baseline.resolve(strict=True)))
        results = {label: [] for label, _ in targets}
        for i in range(args.runs):
            for label, dll in (targets if i % 2 == 0 else reversed(targets)):
                output = subprocess.check_output([
                    sys.executable, __file__, str(dll), "--seconds", str(args.seconds), "--child"
                ])
                row = json.loads(output.splitlines()[-1])
                results[label].append(row)
                print(label, json.dumps(row), flush=True)
        for label, rows in results.items():
            medians = {k: statistics.median(r[k] for r in rows) for k in rows[0]}
            print(label, "median", json.dumps(medians))
