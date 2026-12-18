#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
WAVE="${1:-eval}"
NOTES="${2:-}"

# 1. Correctness gates: TLA+ parse + release unit tests
/Users/stef/.ai/bin/tlc --parse "$ROOT_DIR/spec/Launcher.tla" >/dev/null

TEST_OUT="$(cargo test --release --manifest-path "$ROOT_DIR/Cargo.toml" -- --nocapture 2>&1)"
SCAN_MS="$(echo "$TEST_OUT" | sed -n 's/.*scan_applications: [0-9]* apps in \([0-9.]*\) ms/\1/p' | head -n1)"
FUZZY_US="$(echo "$TEST_OUT" | sed -n 's/.*avg fuzzy query: \([0-9.]*\) µs/\1/p' | head -n1)"

# 2. Release build
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml" >/dev/null 2>&1
TARGET_DIR="$(cargo metadata --manifest-path "$ROOT_DIR/Cargo.toml" --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')"
BIN="$TARGET_DIR/release/command-space"
BIN_KB="$(stat -f%z "$BIN" | awk '{printf "%.1f", $1/1024}')"

# 3. 5x end-to-end AppKit benchmark runs -> median
TMP="$(mktemp)"
trap 'rm -f "$TMP"' EXIT
for _ in 1 2 3 4 5; do
    "$BIN" --bench >> "$TMP"
done

python3 - "$TMP" "$WAVE" "$SCAN_MS" "$FUZZY_US" "$BIN_KB" "$ROOT_DIR" "$NOTES" <<'PY'
import statistics, sys, subprocess

tmp, wave, scan_ms, fuzzy_us, bin_kb, root, notes = sys.argv[1:]
rows = []
with open(tmp) as f:
    for line in f:
        if line.startswith("BENCH "):
            kv = dict(tok.split("=", 1) for tok in line.strip().split()[1:])
            rows.append({k: float(v) for k, v in kv.items()})

def med(k):
    return statistics.median(r[k] for r in rows)

commit = subprocess.check_output(["git", "-C", root, "rev-parse", "--short", "HEAD"], text=True).strip()

print(
    f"wave={wave} commit={commit} "
    f"startup_ms={med('startup_ms'):.2f} (app={med('app_ms'):.2f} ui={med('ui_ms'):.2f}) "
    f"warm_show_ms={med('warm_show_ms'):.3f} keystroke_us={med('keystroke_us'):.1f} "
    f"arrow_us={med('arrow_us'):.1f} fuzzy_us={fuzzy_us} scan_ms={scan_ms} "
    f"rss_mb={med('rss_mb'):.1f} bin_kb={bin_kb}"
)
print(
    f"TSV\t{wave}\t{commit}\t-\t{med('startup_ms'):.2f}\t{med('app_ms'):.2f}\t{med('ui_ms'):.2f}\t"
    f"{med('warm_show_ms'):.3f}\t{med('keystroke_us'):.1f}\t{med('arrow_us'):.1f}\t"
    f"{fuzzy_us}\t{scan_ms}\t{med('rss_mb'):.1f}\t{bin_kb}\t{notes}"
)
PY
