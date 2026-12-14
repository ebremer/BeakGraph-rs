#!/bin/bash
# The before/after check each patch passed: on a clean 6d58aa2, the test part
# alone must fail, and with the fix part it must pass.
# usage: verify-patch.sh <reference worktree> <patch> <test-selector> <label>
W=$1; P=$(cd "$(dirname "$2")" && pwd)/$(basename "$2"); T=$3; L=$4
cd "$W" || exit 2
git checkout -q --detach 6d58aa2 && git reset -q --hard 6d58aa2 && git clean -q -fd src
mvn -o -q clean > /dev/null 2>&1
git apply --include='src/test/*' "$P" || { echo "$L: test part does not apply"; exit 2; }
echo "== $L: test only (expect failure)"
mvn -o test -Dtest="$T" > "verify-$L-before.log" 2>&1; echo "exit=$?"
grep -E "Tests run:.*Fail" "verify-$L-before.log" | tail -1
git apply --exclude='src/test/*' "$P" || { echo "$L: fix part does not apply"; exit 2; }
echo "== $L: test + fix (expect success)"
mvn -o test -Dtest="$T" > "verify-$L-after.log" 2>&1; echo "exit=$?"
grep -E "Tests run:.*Fail" "verify-$L-after.log" | tail -1
git reset -q --hard 6d58aa2 && git clean -q -fd src
