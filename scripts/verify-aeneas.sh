#!/bin/zsh
# The proofs about urithiru-core: the extracted Lean must match the Rust
# (no drift), the proofs must build, with no sorry and no axiom beyond Lean's
# standard three.
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
cd $ROOT
cargo test -q -p urithiru-core
cargo clippy -q -p urithiru-core --all-targets -- -D warnings
$ROOT/scripts/extract-lean.sh
cd verification/aeneas
$ROOT/scripts/link-mathlib.sh >/dev/null
LOG=$ROOT/target/aeneas.log
lake build > $LOG 2>&1 || { tail -30 $LOG; exit 1; }
# Lean warns "declaration uses 'sorry'", but the wording drifts: 4.35 quotes
# it with backticks, and under `set_option pp.proofs false` (as in
# Refinement/Steps.lean) the sorry is printed as `⋯`. So match the warning,
# not the word: Lean prints "declaration uses" for nothing else.
has_sorry() { grep -qE "declaration uses " $1 }
if has_sorry $LOG; then print -u2 "sorry found; see $LOG"; exit 1; fi
if grep -nE '^\s*axiom ' Core/*.lean; then print -u2 "an axiom is declared in the proofs"; exit 1; fi
# Every theorem's axioms, as printed by Proofs.lean, must be the standard three.
python3 - $LOG <<'PY'
import re, sys
text = open(sys.argv[1]).read().replace("\n", " ")
allowed = {"propext", "Classical.choice", "Quot.sound"}
found = re.findall(r"'([^']+)' depends on axioms: \[([^\]]*)\]", text)
bad = [(n, a) for n, a in found if not {x.strip() for x in a.split(",") if x.strip()} <= allowed]
if not found:
    sys.exit("no axiom report found: are the #print axioms lines in Proofs.lean?")
for n, a in bad:
    print(f"unexpected axioms in {n}: {a}")
print(f"{len(found)} theorems, standard axioms only" if not bad else "")
sys.exit(1 if bad else 0)
PY

# Mutants: each breaks a property the proofs state, so a proof must fail.
GEN=$ROOT/verification/aeneas/Core/Generated.lean
cp $GEN $ROOT/target/Generated.lean.orig
PROOFS=$ROOT/verification/aeneas/Core/Proofs.lean
cp $PROOFS $ROOT/target/${PROOFS:t}.orig
trap 'cp $ROOT/target/Generated.lean.orig $GEN; cp $ROOT/target/${PROOFS:t}.orig $PROOFS' EXIT
mutants=(
  'legacy removes any project (P5)|else core.slice.cmp.PartialEqSlice.eq core.cmp.PartialEqU8 source project|else ok true'
  'legacy removes after a failed inspect (P5)|if inspected|if true'
  'uppercase hex digits (P6)|97#u8 + i|65#u8 + i'
  'a nibble is dropped from the name (P6)|let i24 ← hex_digit i23|let i24 ← hex_digit i21'
)
for m in $mutants; do
  name=${m%%|*}; rest=${m#*|}; from=${rest%%|*}; to=${rest#*|}
  cp $ROOT/target/Generated.lean.orig $GEN
  python3 -c 'import sys; p,f,t=sys.argv[1:]; s=open(p).read(); assert f in s, f; open(p,"w").write(s.replace(f,t,1))' $GEN "$from" "$to"
  if lake build > $ROOT/target/aeneas-mutant.log 2>&1; then
    print -u2 "mutant survived: $name"; exit 1
  fi
  grep -q '^error: Core/Proofs.lean' $ROOT/target/aeneas-mutant.log ||
    { print -u2 "mutant broke the build, not a proof: $name; see target/aeneas-mutant.log"; exit 1; }
  print "mutant killed: $name"
done

# Gate mutant: a stray sorry'd theorem, which no #print axioms line covers,
# must still fail the gate (Lean 4.35 changed the warning's quotes, and the
# old check matched nothing).
cp $ROOT/target/Generated.lean.orig $GEN  # the last code mutant is still in place
print '\ntheorem gate_mutant_sorry : (1 : Nat) = 2 := by sorry' >> $PROOFS
lake build > $ROOT/target/gate-mutant.log 2>&1 || { print -u2 "the gate mutant broke the build; see target/gate-mutant.log"; exit 1; }
has_sorry $ROOT/target/gate-mutant.log || { print -u2 "gate mutant survived: the sorry check missed a stray sorry"; exit 1; }
cp $ROOT/target/${PROOFS:t}.orig $PROOFS
print "gate mutant killed: a stray sorry"
cp $ROOT/target/Generated.lean.orig $GEN
lake build > /dev/null 2>&1
print "aeneas gate: ok"
