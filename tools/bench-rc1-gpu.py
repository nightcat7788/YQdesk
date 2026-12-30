"""Alternate two Release synth_capture test executables on one Windows GPU.

Build each trusted checkout with cargo test --locked --release -p yq-platform-windows
--features testutil --test synth_capture --no-run. Keep a copy of each executable.
Both binaries must contain the same two ignored 4K tests and original assertions.
Run: python tools/bench-rc1-gpu.py previous.exe current.exe output.json
"""
import argparse
import hashlib
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys

RICH = re.compile(
    r"^synth 3840x2160@60 rich: 120 frames .*?= ([\d.]+) fps, ([\d.]+) Mbit/s; "
    r"generate .s/frame p50 (\d+) max (\d+); encode ms/frame p50 ([\d.]+) p99 ([\d.]+); keyframes (\d+)$",
    re.MULTILINE,
)
PLAIN = re.compile(r"^synth 3840x2160@60 plain: .*?120 frames .*?= ([\d.]+) fps;", re.MULTILINE)
FIELDS = ("fps", "mbps", "generate_p50_us", "generate_max_us", "encode_p50_ms", "encode_p99_ms", "keyframes")


def measure(executable):
    result = subprocess.run(
        [executable, "--ignored", "--test-threads=1", "--show-output"],
        capture_output=True, encoding="utf8", errors="replace", timeout=90,
    )
    rich = RICH.findall(result.stdout)
    plain = PLAIN.findall(result.stdout)
    ok = (result.returncode == 0 and len(rich) == len(plain) == 1
          and "test result: ok. 2 passed; 0 failed; 0 ignored;" in result.stdout)
    if not ok:
        print(result.stdout, result.stderr, flush=True)
    metrics = dict(zip(FIELDS, map(float, rich[0]))) if len(rich) == 1 else {}
    if len(plain) == 1:
        metrics["plain_fps"] = float(plain[0])
    return dict(passed=ok, exit_code=result.returncode, **metrics)


def run(args):
    binaries = {key: getattr(args, key).resolve(strict=True) for key in ("previous", "current")}
    hashes = {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in binaries.items()}
    rows = []
    with args.output.open("x", encoding="utf8") as dest:
        for i in range(args.pairs):
            for key in binaries if i % 2 == 0 else reversed(binaries):
                sample = dict(pair=i+1, build=key, **measure(binaries[key]))
                print(sample, flush=True)
                rows.append(sample)
        # Include unsuccessful measurements in summaries. Do not substitute
        # a new trial if the driver, cadence or timing check fails.
        medians = {}
        for key in binaries:
            group = [r for r in rows if r["build"] == key]
            medians[key] = {k: statistics.median(r[k] for r in group)
                            for k in (*FIELDS, "plain_fps") if all(k in r for r in group)}
        json.dump(dict(binaries=hashes, samples=rows, medians=medians), dest, indent=2)
        dest.write("\n")
    return all(r["passed"] for r in rows)


if __name__ == "__main__":
    # A redirected Windows console may default to a legacy code page
    # which cannot print the microsecond sign in a failed test's log.
    sys.stdout.reconfigure(errors="backslashreplace")
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("previous", "current", "output"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--pairs", type=int, default=6, choices=range(1, 31))
    raise SystemExit(0 if run(parser.parse_args()) else 1)
