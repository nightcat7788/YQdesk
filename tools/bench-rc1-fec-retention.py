"""Compare FEC heap retention with the previous archived implementation.

Run from the repo root. The second argument is a disposable copy of the
current checkout with its own target directory. Use its real layout plan,
the original counting allocator and the same repair assertions in both runs.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import zipfile

FEC = "crates/yq-core/src/media/fec.rs"
PLAN = "crates/yq-core/src/protocol/shard.rs"
PROBE = Path("tools/bench-rc1-layouts.rs")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def instrument(source, module, can_sweep):
    imports = (
        'use yq_core::protocol;\n#[allow(dead_code)]\n'
        f'#[path="{module}/fec.rs"] mod measured;\n'
        'use measured::FecCodec;'
    )
    source = source.replace("use yq_core::media::fec::FecCodec;", imports)
    source = source.replace("let mut results = [0; 4];", "let mut results = [0; 7];")
    # Advance the maintenance clock explicitly to avoid sleeping. No caller
    # can force eviction in the reference version, which has no sweep.
    steps = []
    if can_sweep:
        steps.extend(["let t = std::time::Instant::now();",
                      "let mut sweep = measured::LayoutSweep::new(t);"])
    for second in (10, 20, 30):
        if can_sweep:
            steps.append(f"sweep.tick(&codec, t + std::time::Duration::from_secs({second}));")
        steps.append(f"results[{second//10+3}] = BYTES.load(Relaxed) - before;")
        if second == 10:
            steps.append("exercise(&codec, MAX_DATA_SHARDS, 8);")
    steps.extend(["exercise(&codec, MAX_DATA_SHARDS, 8);", "drop(codec);"])
    assert source.count("drop(codec);") == 1
    return source.replace("drop(codec);", "\n    ".join(steps))


def run(previous, checkout, output):
    root = checkout.resolve()
    if root == Path.cwd().resolve() or not (root / "Cargo.lock").is_file():
        raise ValueError("provide a disposable checkout")
    examples = root / "crates/yq-core/examples"
    examples.mkdir(exist_ok=True)
    with zipfile.ZipFile(previous) as archive:
        old = archive.read(FEC)
        assert archive.read(PLAN).decode().splitlines() == Path(PLAN).read_text("utf8").splitlines()
    for path in (PLAN, FEC, "Cargo.lock"):
        assert Path(path).read_text("utf8") == (root / path).read_text("utf8")
    implementations = {"previous": old, "current": Path(FEC).read_bytes()}
    bench = PROBE.read_text("utf8")
    cmd = ["cargo", "build", "--locked", "--offline", "--release", "-p", "yq-core",
           "--features", "testutil", "-j", "2"]
    for label, module in implementations.items():
        name = "retention_" + label
        (examples / name).mkdir(exist_ok=True)
        (examples / name / "fec.rs").write_bytes(module)
        (examples / (name + ".rs")).write_text(
            instrument(bench, name, label == "current"), encoding="utf8")
        cmd.extend(["--example", name])
    subprocess.run(cmd, cwd=root, env=dict(os.environ, CARGO_TARGET_DIR=str(root / "target")),
                   check=True)
    results = {}
    for label, module in implementations.items():
        binary = "retention_" + label + (".exe" if os.name == "nt" else "")
        samples = []
        for _ in range(3):
            raw = subprocess.check_output([root / "target/release/examples" / binary], text=True)
            match = re.fullmatch(r"live_bytes (\[.*\]) residual (-?\d+)", raw.strip())
            assert match and int(match[2]) == 0
            values = json.loads(match[1])
            assert len(values) == 7
            print(label, values)
            samples.append(values)
        results[label] = dict(fec_sha256=digest(module), live_bytes=samples, residual=0)
    report = dict(probe_sha256=digest(PROBE.read_bytes()), driver_sha256=digest(Path(__file__).read_bytes()),
                  ratios=[1, 2, 4, 8], k_range=[1, 64], missing_data_shard=0,
                  after_sweep_seconds=[10, 20, 30], reused_after_first_tick=[64, 16], results=results)
    with output.open("x", encoding="utf8") as file:
        json.dump(report, file, indent=2)
        file.write("\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("output", type=Path)
    run(**vars(parser.parse_args()))
