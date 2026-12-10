#!/usr/bin/env bash
# Performance regression check: benchmark BASE (default: origin/main) and the
# working tree on the same machine, and fail if any corpus got slower than
# THRESHOLD percent (default 10). Numbers from different machines are never compared.
#
#   scripts/bench-compare.sh [BASE] [THRESHOLD]
set -euo pipefail
cd "$(dirname "$0")/.."
base="${1:-origin/main}"
threshold="${2:-10}"

tmp="$(mktemp -d)"
trap 'git worktree remove --force "$tmp/base" >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT

git worktree add --detach "$tmp/base" "$base" >/dev/null
(cd "$tmp/base" && scripts/bench.sh avx2 2>/dev/null || ODANGO_SIMD= scripts/bench.sh portable) > "$tmp/base.jsonl"
scripts/bench.sh avx2 2>/dev/null > "$tmp/head.jsonl" || scripts/bench.sh portable > "$tmp/head.jsonl"

python3 - "$tmp/base.jsonl" "$tmp/head.jsonl" "$threshold" <<'PY'
import json, sys
load = lambda p: {(r["corpus"], r["parser"]): r["mb_per_s"] for r in map(json.loads, open(p))}
base, head, threshold = load(sys.argv[1]), load(sys.argv[2]), float(sys.argv[3])
failed = False
print(f"{'corpus':<10} {'base MB/s':>10} {'head MB/s':>10} {'change':>8}")
for key in sorted(head):
    if key not in base:
        continue
    b, h = base[key], head[key]
    change = (h - b) / b * 100
    mark = ""
    if change < -threshold:
        mark, failed = "  << REGRESSION", True
    print(f"{key[0]:<10} {b:>10.0f} {h:>10.0f} {change:>+7.1f}%{mark}")
sys.exit(1 if failed else 0)
PY
