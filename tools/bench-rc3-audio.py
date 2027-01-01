"""Repeat the complete Release audio_loop test binary under paired load.

Use a local cargo build. No devices, session credentials or remote peers.
Each pair alternates zero and six additional compression threads. Keep all
failed rounds in the JSON and exit nonzero if any original test fails.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import threading
import time


background = runpy.run_path(str(Path(__file__).with_name("bench-rc1-timing.py")))["background"]
METRICS = re.compile(
    r"audio 2%: behind_p50_ms=Some\((\d+)\) underflows=(\d+) late=(\d+) "
    r"played=(\d+) losses=(\d+) covered=(\d+) max_write_gap_us=(\d+)"
)
FIELDS = ("behind_p50_ms", "underflows", "late", "played", "losses", "covered", "max_write_gap_us")
CLEAN = re.compile(
    r"audio clean: p50_us=(\d+) underflows=(\d+) late=(\d+) played=(\d+) "
    r"writes=(\d+) behind_p50_ms=Some\((\d+)\) max_write_gap_us=(\d+)"
)
CLEAN_FIELDS = ("p50_us", "underflows", "late", "played", "writes", "behind_p50_ms", "max_write_gap_us")


def sample(binary, pair, workers):
    done = threading.Event()
    ready = threading.Barrier(workers + 1)
    counts = [0] * workers
    threads = [threading.Thread(target=background, args=(done, ready, counts, i), daemon=True)
               for i in range(workers)]
    for thread in threads:
        thread.start()
    try:
        ready.wait(timeout=10)
        start = time.monotonic()
        test = subprocess.run([str(binary), "--test-threads=4", "--show-output"],
                              capture_output=True, timeout=70)
        elapsed = time.monotonic() - start
    finally:
        done.set()
        for thread in threads:
            thread.join()
    output = (test.stdout + b"\n" + test.stderr).decode("utf-8", "replace")
    print(output, flush=True)
    metrics = METRICS.search(output)
    clean = CLEAN.search(output)
    passed = (test.returncode == 0 and metrics is not None and clean is not None and all(counts)
              and "test result: ok. 3 passed; 0 failed; 0 ignored;" in output)
    row = dict(pair=pair, load_workers=workers, compression_blocks=sum(counts),
               duration_s=round(elapsed, 3), passed=passed, exit_code=test.returncode)
    if metrics:
        row.update(zip(FIELDS, map(int, metrics.groups())))
    if clean:
        row["clean"] = dict(zip(CLEAN_FIELDS, map(int, clean.groups())))
    if not passed:
        row["failed_tests"] = re.findall(r"^test (\S+) \.\.\. FAILED", output, re.M)
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="Local Release audio_loop test executable")
    parser.add_argument("output", type=Path, help="New JSON report")
    parser.add_argument("--pairs", type=int, choices=range(3, 21), default=3)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    results = dict(binary_sha256=digest, logical_processors=os.cpu_count(), samples=[])
    with args.output.open("x", encoding="utf8") as report:
        for pair in range(1, args.pairs + 1):
            for workers in ((0, 6) if pair % 2 else (6, 0)):
                results["samples"].append(sample(binary, pair, workers))
        results["same_binary"] = hashlib.sha256(binary.read_bytes()).hexdigest() == digest
        json.dump(results, report, indent=2)
        report.write("\n")
    return 0 if results["same_binary"] and all(s["passed"] for s in results["samples"]) else 1


if __name__ == "__main__":
    raise SystemExit(main())
