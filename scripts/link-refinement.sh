#!/bin/zsh
# Gives verification/refinement a .lake holding both projects' dependencies
# (Mathlib and Aeneas from verification/aeneas, Veil from verification/veil),
# prebuilt, as APFS copy-on-write clones (hard links off macOS): near-zero
# extra disk, no download, no rebuild. The two share batteries, aesop, Qq and proofwidgets at the same
# revs; lake-manifest.json pins the union.
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
DEST=$ROOT/verification/refinement
[[ -d $DEST/.lake/packages/mathlib && -d $DEST/.lake/packages/veil ]] && { print "dependencies already present in $DEST/.lake"; exit 0; }
$ROOT/scripts/link-mathlib.sh >/dev/null
$ROOT/scripts/link-veil.sh >/dev/null
[[ $(uname) == Darwin ]] && CP=(cp -cR) || CP=(cp -al)
rm -rf $DEST/.lake
mkdir -p $DEST/.lake/packages
for src in $ROOT/verification/aeneas/.lake/packages $ROOT/verification/veil/.lake/packages; do
  for d in $src/*(/); do
    [[ -e $DEST/.lake/packages/${d:t} ]] || $CP $d $DEST/.lake/packages/
  done
done
print "cloned both projects' prebuilt dependencies into $DEST/.lake"
