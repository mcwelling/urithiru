#!/bin/zsh
# Model-check gate: regenerates and builds the lifecycle models, then judges each
# result by its `-- expect:` line. A violation fails the Lake build, so the exit
# code is not the verdict; veil_expect.py is.
set -uo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
python3 $ROOT/scripts/gen_lifecycle_models.py
python3 $ROOT/scripts/gen_protocol_models.py
$ROOT/scripts/link-veil.sh
cd $ROOT/verification/veil
LOG=$ROOT/target/veil.log; mkdir -p ${LOG:h}
# Current: the code as it was (findings). Protocol: the fixed design, its
# optional fixes, and its invariants for any number of clients. Mutants:
# one fix off each, each must break its property.
# VEIL_ONE_AT_A_TIME=1 checks the three modules one after another, for
# machines that can't hold all three at once (proofs-in-container.sh sets it).
if [[ -n ${VEIL_ONE_AT_A_TIME:-} ]]; then
  : > $LOG; for m in Model.Current Model.Protocol Model.Mutants; do lake build $m >> $LOG 2>&1; done
else
  lake build Model.Current Model.Protocol Model.Mutants > $LOG 2>&1
fi
python3 $ROOT/scripts/veil_expect.py $LOG Model/Current.lean Model/Protocol.lean Model/Mutants.lean || exit 1
# The invariants must be proved. Under #check_invariants each goal reads
# "name ... ✅"; anything else (❌ refuted, 💥 the solver threw, ❓ unknown)
# leaves it unproved, and Veil also reports "could not be discharged" or an
# error on the #check_invariants line. (The mutants' expected "❌ Violation"
# lines have no "...".) Fixed strings, not a class like [^✅]: in a C locale
# that matches bytes, and ❌ shares ✅'s first byte, so a refuted goal slipped
# through.
unproved() {
  grep -F '... ' $LOG | grep -vF '... ✅'
  grep -F 'could not be discharged' $LOG
  grep -E '^error: .*must establish the invariant' $LOG
}
if [[ -n "$(unproved)" ]]; then
  print -u2 "an invariant isn't proved; see $LOG"; unproved | head -5 >&2; exit 1
fi
# The invariants' SMT proofs are rebuilt in Lean (veil.smt.trust false, set by
# the generator), so cvc5 isn't trusted for them; Veil warns of any it trusts.
if grep -q 'Trusting SMT solver' $LOG; then
  print -u2 "an invariant's SMT proof wasn't rebuilt in Lean; see $LOG"
  grep 'Trusting SMT solver' $LOG | head -5 >&2; exit 1
fi

grep -q 'No satisfying trace' $LOG && { print -u2 "a non-vacuity witness failed; see $LOG"; exit 1; }
print "veil gate: ok"
