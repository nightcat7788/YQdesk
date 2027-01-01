"""Summarize matched M4 runs, keeping repeated seeds and failed gates visible.

python tools/report-rc1-playout.py docs/review-0.5/rc1-week12
The prefix must identify one complete series of *-comparison.json files.
"""
import argparse
import json
from pathlib import Path
from statistics import median


BASE = [18, 19, 20, 24, 17, 23, 29, 7]
GROUPS = {
    "default": {
        "release": BASE,
        "extended": [8, 9, 10, 11, 12, 13, 14, 15, 16, 21, 22, 25, 26, 27, 28, 30],
        "quiet": BASE,
    },
    "repeated": {"tails": [22, 25, 27] * 4, "seed18": [18] * 8},
    "capped": {"capped": BASE, "capped-reverse": BASE, "capped-confirm": BASE * 2},
    "v2": {"smooth": BASE, "smooth-reverse": BASE},
}


def load_series(prefix):
    builds = None
    fixtures = {}
    for group, stages in GROUPS.items():
        pairs = []
        for stage, seeds in stages.items():
            path = Path(f"{prefix}-{stage}-comparison.json")
            data = json.loads(path.read_bytes())
            fixture = (data["probe"], data["binaries"])
            capped = group in ("capped", "v2")
            if fixtures.setdefault(capped, fixture) != fixture:
                raise ValueError(f"{path} has a different probe or executable")
            weeks = tuple(sorted(map(int, data["binaries"])))
            if builds is None:
                builds = weeks
            rows = data["samples"]
            if len(weeks) != 2 or weeks != builds or len(rows) != 2 * len(seeds):
                raise ValueError(f"{path} has unmatched runs")
            # Pair before grouping by build. The same seed may occur in
            # opposite orders, or in different runs with different results.
            for i, seed in enumerate(seeds):
                pair = sorted(rows[2*i:2*i+2], key=lambda row: row["week"])
                if tuple(row["week"] for row in pair) != weeks or any(
                    row["seed"] != seed or row["status"] != 0
                    or not 0 < row["clock_samples"] <= row["frames"] <= 300
                    for row in pair
                ):
                    raise ValueError(f"{path} pair {i+1} is incomplete or failed")
                pairs.append(pair)
        yield group, pairs


def summarize(pairs):
    def metrics(rows):
        return {
            "frames": sum(r["frames"] for r in rows),
            "clock_samples": sum(r["clock_samples"] for r in rows),
            "median_p95_ms": median(r["p95_glass_ns"] for r in rows) / 1e6,
            "median_p95_gap_ms": median(r["p95_gap_ns"] for r in rows) / 1e6,
            "max_gap_ms": max(r["max_gap_ns"] for r in rows) / 1e6,
            "second_gaps": sum(r["second_gaps"] for r in rows),
        }

    return {
        "pairs": len(pairs),
        "more_frames": sum(b["frames"] > a["frames"] for a, b in pairs),
        "lower_p95": sum(b["p95_glass_ns"] < a["p95_glass_ns"] for a, b in pairs),
        "both": sum(
            b["frames"] > a["frames"] and b["p95_glass_ns"] < a["p95_glass_ns"]
            for a, b in pairs
        ),
        "builds": {rows[0]["week"]: metrics(rows) for rows in zip(*pairs)},
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("prefix", type=Path)
    groups = dict(load_series(parser.parse_args().prefix))
    groups["all"] = [pair for pairs in groups.values() for pair in pairs]
    print(json.dumps({name: summarize(pairs) for name, pairs in groups.items()}, indent=2))
