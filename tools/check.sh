#!/usr/bin/env bash
# check.sh - the quality gate everywhere yq-core builds: Linux, macOS, and
# Git Bash on Windows. The Windows-only crates (the platform crate, the
# bench, the app) have their own gate in check.ps1.
#
# Runs, in order; the first failing step aborts with a non-zero exit and
# names the step that failed:
#   1. cargo fmt --all -- --check
#   2. cargo clippy -p yq-core --all-targets --features testutil -- -D warnings
#   3. cargo clippy -p yq-server -p yq-cli --all-targets -- -D warnings
#   4. cargo test -p yq-core
#   5. cargo test -p yq-server -p yq-cli
#   6. cargo test --release -p yq-core --test end_to_end_loopback
#      --test impaired_stream --test adaptation --test keyframe_patience
#      --test fec_stream
#   7. cargo test --release -p yq-core --features testutil --lib
#   8. the parser fuzz with a million rounds (YQ_FUZZ_ROUNDS)
#
# Step 6 exists because those suites assert their bounds (290 frames, 40 ms
# a frame, 5 ms RTT; what the impaired link and the adaptation deliver) in
# release builds only: a debug build is an order of magnitude slower, and on
# a loaded machine its failures were the scheduler's. The default suites
# still check the facts those bounds rest on; this step is where the bounds
# themselves are enforced. Step 7 exists because the lib's release-only
# link bound (the 5 ms per-packet lateness pin in the impaired link) is
# compiled out of every debug step and no other release step runs the
# lib, so this is the only step where it executes. Step 8 is the
# same fuzz the default suites run (50 000 rounds), twenty times longer;
# CI's Ubuntu job runs it longer still.
#
# Example (repo root):
#   bash tools/check.sh

set -euo pipefail

# Run from the repo root no matter where the script is invoked from.
cd "$(dirname "$0")/.."

function step {
    local name="$1"
    shift
    echo ""
    echo "==> $name"
    # A command in an `or` list does not trip `set -e`; `$?` inside the
    # braces is its own exit code.
    "$@" || {
        local code=$?
        echo "FAILED step: $name (exit code $code)"
        exit "$code"
    }
}

step "cargo fmt --all -- --check" cargo fmt --all -- --check
step "cargo clippy -p yq-core --all-targets --features testutil -- -D warnings" \
    cargo clippy -p yq-core --all-targets --features testutil -- -D warnings
step "cargo clippy -p yq-server -p yq-cli --all-targets -- -D warnings" \
    cargo clippy -p yq-server -p yq-cli --all-targets -- -D warnings
step "cargo test -p yq-core" cargo test -p yq-core
step "cargo test -p yq-server -p yq-cli" cargo test -p yq-server -p yq-cli
step "cargo test --release -p yq-core (the suites whose bounds are release-only)" \
    cargo test --release -p yq-core --no-fail-fast \
    --test end_to_end_loopback --test impaired_stream --test adaptation --test keyframe_patience --test fec_stream
step "cargo test --release -p yq-core --features testutil --lib (the lib's release-only link bound)" \
    cargo test --release -p yq-core --features testutil --lib

export YQ_FUZZ_ROUNDS="${YQ_FUZZ_ROUNDS:-1000000}"
step "parser fuzz, $YQ_FUZZ_ROUNDS rounds" cargo test -p yq-core --test parse_fuzz

echo ""
echo "All checks passed."
