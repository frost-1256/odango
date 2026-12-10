#!/usr/bin/env bash
# Headless throughput benchmark (parser + grid) for every SIMD level.
# Output: one JSON object per line (see crates/odango-term/benches/throughput.rs).
#
#   scripts/bench.sh              # all levels this CPU supports, plus the vte baseline
#   scripts/bench.sh avx2         # one level only (odango parser only)
set -euo pipefail
cd "$(dirname "$0")/.."

cargo bench -q -p odango-term --features vte-reference --no-run 2>/dev/null
levels=("${@:-}")
if [[ -z "${levels[0]}" ]]; then
    levels=(scalar portable sse2)
    grep -qw avx2 /proc/cpuinfo 2>/dev/null && levels+=(avx2)
    # Reference parser once (it does not use odango-simd).
    cargo bench -q -p odango-term --features vte-reference -- vte 2>/dev/null | grep '^{'
fi
for level in "${levels[@]}"; do
    ODANGO_SIMD="$level" cargo bench -q -p odango-term --features vte-reference -- odango 2>/dev/null | grep '^{'
done
