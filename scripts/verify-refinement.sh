#!/bin/zsh
# The refinement proofs: the code's decisions (Aeneas's extraction of
# urithiru-core) are the Veil model's steps. They must build, with no sorry
# and no axiom beyond Lean's standard three, and each mutant of the extracted
# code must break them (non-vacuity).
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
cd $ROOT
# Both sides current: the extraction matches the Rust, the model its generator.
$ROOT/scripts/extract-lean.sh
python3 $ROOT/scripts/gen_protocol_models.py >/dev/null
git diff --quiet -- verification/veil/Model || { print -u2 "the Veil models are out of date; run scripts/check-veil.sh and commit"; exit 1; }
$ROOT/scripts/link-refinement.sh >/dev/null
cd verification/refinement
LOG=$ROOT/target/refinement.log; mkdir -p ${LOG:h}
lake build > $LOG 2>&1 || { grep -E '^error' $LOG | head -20; exit 1; }
# Lean warns "declaration uses 'sorry'", but the wording drifts: 4.35 quotes
# it with backticks, and under `set_option pp.proofs false` (as in
# Refinement/Steps.lean) the sorry is printed as `⋯`. So match the warning,
# not the word: Lean prints "declaration uses" for nothing else.
has_sorry() { grep -qE "declaration uses " $1 }
if has_sorry $LOG; then print -u2 "sorry found; see $LOG"; exit 1; fi
if grep -nE '^\s*axiom ' Refinement/*.lean Refinement.lean; then print -u2 "an axiom is declared in the proofs"; exit 1; fi
python3 - $LOG <<'PY'
import re, sys
text = open(sys.argv[1]).read().replace("\n", " ")
allowed = {"propext", "Classical.choice", "Quot.sound"}
found = re.findall(r"'(Refinement\.[^']+)' depends on axioms: \[([^\]]*)\]", text)
if len(found) != 3:
    sys.exit(f"expected 3 axiom reports, found {len(found)}: are the #print axioms lines in Refinement.lean?")
bad = [(n, a) for n, a in found if not {x.strip() for x in a.split(",") if x.strip()} <= allowed]
for n, a in bad:
    print(f"unexpected axioms in {n}: {a}")
print(f"{len(found)} theorems, standard axioms only" if not bad else "")
sys.exit(1 if bad else 0)
PY

# Mutants: each changes what the extracted code decides in a way the model
# would notice, so the refinement must fail. (Resume/Adopt and the three
# refusals drive the model alike, so swapping within them is not a mutant.)
GEN=$ROOT/verification/aeneas/Core/Generated.lean
cp $GEN $ROOT/target/Generated.lean.orig
PROOFS=$ROOT/verification/refinement/Refinement/Steps.lean
cp $PROOFS $ROOT/target/${PROOFS:t}.orig
trap 'cp $ROOT/target/Generated.lean.orig $GEN; cp $ROOT/target/${PROOFS:t}.orig $PROOFS' EXIT
mutants=(
  'adopt removes|then ok Decision.Adopt|then ok Decision.Recreate'
  'fresh under a session removes|then ok Decision.RefuseFresh|then ok Decision.Recreate'
  'the other engine in use is taken over|then ok Decision.RefuseOtherEngine|then ok Decision.Recreate'
  'a sound container is recreated|then ok Decision.Resume|then ok Decision.Recreate'
  'a busy start goes ahead|then ok Decision.RefuseBusy|then ok Decision.Recreate'
  'a failed mount check recreates|ExecFailed => ok AfterResume.KeepUnchecked|ExecFailed => ok AfterResume.Recreate'
  'a lost mount is kept|Unmounted => ok AfterResume.Recreate|Unmounted => ok AfterResume.Keep'
  'leaving always removes|ok (¬ others_in_session)|ok true'
)
for m in $mutants; do
  name=${m%%|*}; rest=${m#*|}; from=${rest%%|*}; to=${rest#*|}
  cp $ROOT/target/Generated.lean.orig $GEN
  python3 -c 'import sys; p,f,t=sys.argv[1:]; s=open(p).read(); assert f in s, f; open(p,"w").write(s.replace(f,t,1))' $GEN "$from" "$to"
  if lake build Refinement > $ROOT/target/refinement-mutant.log 2>&1; then
    print -u2 "mutant survived: $name"; exit 1
  fi
  grep -q '^error: Refinement/Steps.lean' $ROOT/target/refinement-mutant.log ||
    { print -u2 "mutant broke the build, not the proof: $name; see target/refinement-mutant.log"; exit 1; }
  print "mutant killed: $name"
done

# Gate mutant: a stray sorry'd theorem, which no #print axioms line covers,
# must still fail the gate (Lean 4.35 changed the warning's quotes, and here
# pp.proofs false prints the sorry as `⋯`; each time the old check matched
# nothing).
cp $ROOT/target/Generated.lean.orig $GEN  # the last code mutant is still in place
print '\ntheorem gate_mutant_sorry : (1 : Nat) = 2 := by sorry' >> $PROOFS
lake build Refinement > $ROOT/target/gate-mutant.log 2>&1 || { print -u2 "the gate mutant broke the build; see target/gate-mutant.log"; exit 1; }
has_sorry $ROOT/target/gate-mutant.log || { print -u2 "gate mutant survived: the sorry check missed a stray sorry"; exit 1; }
cp $ROOT/target/${PROOFS:t}.orig $PROOFS
print "gate mutant killed: a stray sorry"
cp $ROOT/target/Generated.lean.orig $GEN
lake build Refinement > /dev/null 2>&1
print "refinement gate: ok"
