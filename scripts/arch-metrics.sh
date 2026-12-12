#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
#
# Read-only architecture metrics used during refactor reviews. It reports the
# largest source files, the longest functions, direct output calls and the
# remaining per-backend dispatch matches. It never writes to the repository.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

echo "== largest source files (lines) =="
find src -name '*.rs' -print0 \
    | xargs -0 wc -l \
    | sort -rn \
    | sed -n '2,16p'

echo
echo "== functions at least 80 lines =="
python3 - <<'PY'
import glob
import re

fn = re.compile(r'^\s*(?:pub(?:\([^)]*\))?\s+)?fn\s+([A-Za-z0-9_]+)')
rows = []
for path in glob.glob('src/**/*.rs', recursive=True):
    lines = open(path, encoding='utf-8').read().splitlines()
    for i, line in enumerate(lines):
        match = fn.match(line)
        if not match:
            continue
        depth = 0
        seen = False
        for j in range(i, len(lines)):
            depth += lines[j].count('{') - lines[j].count('}')
            if '{' in lines[j]:
                seen = True
            if seen and depth <= 0:
                size = j - i + 1
                if size >= 80:
                    rows.append((size, path, i + 1, match.group(1)))
                break

for size, path, line, name in sorted(rows, reverse=True)[:20]:
    print(f"{size:5d}  {path}:{line:<5d} {name}")
if not rows:
    print("none")
PY

echo
echo "== direct output calls in src/ =="
grep -RInE 'outln!|eprintln!|println!|eprint!|print!' src --include='*.rs' | wc -l || true

echo
echo "== remaining backend list-dispatch matches =="
if grep -RIn 'match mode {' src/backend --include='*.rs'; then
    :
else
    echo "none"
fi
