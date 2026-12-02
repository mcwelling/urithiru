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
if grep -q "declaration uses 'sorry'" $LOG; then print -u2 "sorry found; see $LOG"; exit 1; fi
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
print "aeneas gate: ok"
