#!/usr/bin/env bash
# Land one change: merge main, check the merged tree, run its own tests on ARM, push.
# usage: tools/land.sh LANE_WORKTREE SUBJECT -- [TEST COMMAND ON THE ARM HOST]
# The wide run and x86 follow the push. A red main gets reverted through this script.
# The test command may be empty only when the change is docs/ and *.md alone.
set -euo pipefail

[ $# -ge 3 ] && [ "$3" = -- ] && [ -n "$2" ] || { sed -n '3p' "$0" >&2; exit 2; }
lane=$(cd "$1" && git rev-parse --show-toplevel) subject=$2
shift 3
cd "$lane"
common=$(cd "$(git rev-parse --git-common-dir)" && pwd -P)
py() { uv run --no-project python -B tools/venv_exec.py python "$@"; }
stop() { echo "land: $*" >&2; exit 1; }

[ -z "$(git status --porcelain)" ] || stop "commit or remove the changes in $lane first"

# One writer of main at a time. The kernel ends the lock with this process.
lock=$common/molt-integrate.lock
exec 9>>"$lock"
if ! /usr/bin/lockf -s -t 0 9; then
  echo "land: waiting for $lock, held by:" >&2
  (exec 9>&-; lsof -n "$lock" | awk -v me=$$ 'NR > 1 && $2 != me { print "  " $1, "pid", $2 }') >&2 || true
  /usr/bin/lockf -s 9
fi

# This one command fetches and merges main, regenerates, and runs lint, format,
# generators, registries and policy. A source conflict or a red check ends it.
static=(tools/molt_dev.py land --static-only --candidate-controller --repo "$lane")
start=$SECONDS
py "${static[@]}"
base=$(git rev-parse origin/main)
! git diff --quiet "$base" HEAD || stop "nothing to land"
py - "$base" <<'PY'
import sys
from pathlib import Path
from tools.landing_receipt import _common_dir, refuse_donor_growth, require_review

base, cwd = sys.argv[1], Path.cwd()
refuse_donor_growth(base, "HEAD", cwd=cwd)
require_review(_common_dir(cwd), base, "HEAD", cwd=cwd)
PY
static_seconds=$((SECONDS - start))

# The landing commit has main first, so `git revert -m 1` takes back the whole change.
tip=$(git rev-parse HEAD) tree=$(git rev-parse 'HEAD^{tree}')
landing=$(git commit-tree "$tree" -p "$base" -p "$tip" -m "$subject")
py tools/check_commit_attribution.py --range "$base..$landing"

start=$SECONDS
if [ $# -gt 0 ]; then
  # Every toolchain a test of the product can start. A test that builds WASM
  # starts node and the WASI linker; without them it fails before its first row.
  py tools/trunk_landing.py exec --repo "$lane" \
    --toolchain python --toolchain git --toolchain uv \
    --toolchain cargo --toolchain rustc \
    --toolchain node --toolchain wasi-clang --toolchain wasm-ld -- "$@"
elif ! git diff --quiet "$base" "$tip" -- . ':!docs' ':!*.md'; then
  stop "this change has code: give its test command after --"
fi
test_seconds=$((SECONDS - start))

[ "$(git rev-parse HEAD)" = "$tip" ] && [ -z "$(git status --porcelain)" ] || stop "$lane moved"
py - "$common" "$base" "$tip" "$tree" "$landing" \
  "${static[*]}" "$static_seconds" "$*" "$test_seconds" <<'PY'
import json, sys
from pathlib import Path
from tools.landing_receipt import compiler_patch_id, script_record_path

common, base, tip, tree, landing, static, static_s, test, test_s = sys.argv[1:]
runs = [
    {"command": static, "exit": 0, "seconds": int(static_s)},
    {"command": test, "exit": 0, "seconds": int(test_s)},
]
review = compiler_patch_id(base, tip, cwd=Path.cwd())
record = dict(base=base, tip=tip, tree=tree, commit=landing, review=review, runs=runs)
path = script_record_path(Path(common), tree=tree, base=base)
path.parent.mkdir(parents=True, exist_ok=True)
path.write_text(json.dumps(record, indent=2) + "\n", encoding="utf-8")
PY
# A plain push is fast-forward only. The hook also refuses a base that is not main.
git push origin "$landing:refs/heads/main"
exec 9>&-
echo "land: $landing is on main. To revert: git revert -m 1 $landing, then this script"

main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')
py tools/molt_dev.py detached-run --name "postsubmit-$landing" --cwd "$main" -- \
  uv run --no-project python -B tools/venv_exec.py python \
  tools/molt_dev.py queue postsubmit --repo "$main"
