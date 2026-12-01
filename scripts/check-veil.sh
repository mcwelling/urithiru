#!/bin/zsh
# Model-check gate: regenerates and builds the lifecycle models, then judges each
# result by its `-- expect:` line. A violation fails the Lake build, so the exit
# code is not the verdict; veil_expect.py is.
set -uo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
python3 $ROOT/scripts/gen_lifecycle_models.py
$ROOT/scripts/link-veil.sh
cd $ROOT/verification/veil
LOG=$ROOT/target/veil.log; mkdir -p ${LOG:h}
lake build Model.Current > $LOG 2>&1
python3 $ROOT/scripts/veil_expect.py $LOG Model/Current.lean || exit 1
grep -q 'No satisfying trace' $LOG && { print -u2 "a non-vacuity witness failed; see $LOG"; exit 1; }
print "veil gate: ok"
