#!/bin/zsh
# Gives verification/aeneas a .lake (Mathlib + Aeneas backend, prebuilt) as an APFS
# copy-on-write clone of the shared workspace: near-zero extra disk, no download, no rebuild.
# Falls back to `lake exe cache get` (at the checked-in manifest's pins) if the shared workspace is missing,
# its pins differ from this project's lakefile, or cloning is not possible (non-APFS / other volume).
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
SHARED=$CORRECTNESS_TOOLCHAIN/aeneas-lean; DEST=$ROOT/verification/aeneas
[[ -d $DEST/.lake/packages/mathlib ]] && { print "mathlib already present in $DEST/.lake"; exit 0; }
fallback() { print -u2 "link-mathlib: $1; falling back to lake exe cache get"
  cd $DEST && lake exe cache get; exit 0; }
[[ -d $SHARED/.lake/packages/mathlib ]] || fallback "no shared workspace at $SHARED"
cmp -s $SHARED/lakefile.toml $DEST/lakefile.toml || fallback "lakefile differs from the shared one (different pins)"
cmp -s $SHARED/lean-toolchain $DEST/lean-toolchain || fallback "lean-toolchain differs from the shared one"
rm -rf $DEST/.lake
mkdir -p $DEST/.lake
cp -cR $SHARED/.lake/packages $DEST/.lake/ 2>/dev/null || { rm -rf $DEST/.lake; fallback "copy-on-write clone failed"; }
cp $SHARED/lake-manifest.json $DEST/
print "cloned prebuilt Mathlib/Aeneas into $DEST/.lake (copy-on-write)"
