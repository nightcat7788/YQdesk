"""Repeat the unchanged Rust timing gates under bounded local CPU load.

Run with python tools/bench-rc1-timing.py --output <new.json>. Only the
release unit test fixture is executed. It does not open a desktop session.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import threading
import time
import zlib

ROOT = Path(__file__).resolve().parents[1]
PACKET = "transport::impair::tests::a_packet_joined_behind_a_later_head_is_not_held_to_the_head"
AUDIO = "audio::sender::tests::a_quiet_poll_turns_around_without_an_extra_sleep"
TRACE = re.compile(r"impair inbox: (\d+) delivered, (\d+) early joiners, lateness us p95 (\d+) max (\d+)")
TURNAROUND = re.compile(r"audio turnaround us (\d+)")


def release_tests():
    cmd = ["cargo", "test", "--locked", "--release", "-p", "yq-core",
           "--features", "testutil", "--lib", "--no-run", "--message-format=json"]
    build = subprocess.run(cmd, cwd=ROOT, check=True, text=True, capture_output=True,
                           encoding="utf8")
    artifacts = [json.loads(line) for line in build.stdout.splitlines()]
    binary, = [Path(item["executable"]) for item in artifacts
               if item.get("executable") and item["target"]["name"] == "yq_core"
               and item["profile"]["test"]]
    return binary


def background(done, ready, counts, idx):
    # C compression releases the Python GIL. Keep a hard time and memory
    # bound so a slow or failed test cannot strand load generators.
    block = bytes(range(256)) * 1024
    ready.wait(timeout=10)
    count = 0
    until = time.monotonic() + 90
    while not done.is_set() and time.monotonic() < until:
        zlib.compress(block, 3)
        count += 1
    counts[idx] = count


def run(exe, rounds, workers):
    done = threading.Event()
    ready = threading.Barrier(workers + 1)
    counts = [0] * workers
    threads = [threading.Thread(target=background, args=(done, ready, counts, i),
                                daemon=True) for i in range(workers)]
    result = dict(load_workers=workers, rounds=rounds, samples=[], failures=0)
    for thread in threads:
        thread.start()
    try:
        ready.wait(timeout=10)
        start = time.monotonic()
        for i in range(rounds):
            test = subprocess.run([str(exe), "--exact", PACKET, AUDIO, "--nocapture",
                                   "--test-threads=1"], cwd=ROOT, timeout=12, text=True,
                                  encoding="utf8", errors="replace", stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT)
            report = TRACE.search(test.stdout)
            audio = TURNAROUND.search(test.stdout)
            ok = (test.returncode == 0 and report is not None and audio is not None
                  and "test result: ok. 2 passed; 0 failed" in test.stdout
                  and all(t.is_alive() for t in threads))
            sample = dict(round=i+1, passed=ok)
            if report:
                sample.update(zip(("delivered", "early", "p95_us", "max_us"),
                                  map(int, report.groups())))
            if audio:
                sample["audio_us"] = int(audio[1])
            if not ok:
                result["failures"] += 1
                print(test.stdout, flush=True)
            result["samples"].append(sample)
        result["duration_s"] = round(time.monotonic() - start, 3)
    finally:
        done.set()
        for thread in threads:
            thread.join()
    result["compression_blocks"] = sum(counts)
    if workers and not all(counts):
        raise RuntimeError("load generator failed")
    measured = [row for row in result["samples"] if "max_us" in row]
    if measured:
        result["median_p95_us"] = statistics.median(s["p95_us"] for s in measured)
        result["worst_us"] = max(s["max_us"] for s in measured)
    result["worst_audio_us"] = max((s["audio_us"] for s in result["samples"]
                                    if "audio_us" in s), default=None)
    print({k: v for k, v in result.items() if k != "samples"}, flush=True)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rounds", type=int, default=20, choices=range(1, 101))
    parser.add_argument("--workers", type=int, default=min(4, max(1, (os.cpu_count() or 2)//2)),
                        choices=range(1, 9))
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = release_tests()
    results = [run(binary, args.rounds, n) for n in (0, args.workers)]
    report = dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                  logical_processors=os.cpu_count(), cases=[PACKET, AUDIO], runs=results)
    with args.output.open("x", encoding="utf8") as file:
        json.dump(report, file, indent=2)
        file.write("\n")
    raise SystemExit(int(any(r["failures"] for r in results)))
