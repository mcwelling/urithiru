#!/bin/zsh
# Gives verification/veil a .lake holding Veil and its dependencies, prebuilt, as an APFS
# copy-on-write clone of the shared toolchain's checkout: near-zero extra disk, no download,
# no rebuild. Falls back to an ordinary `lake build` fetch (Veil publishes release builds) if
# the shared checkout is missing, is at another rev than lakefile.toml pins, or cloning fails.
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
DEST=$ROOT/verification/veil
[[ -d $DEST/.lake/packages/veil/.lake/build ]] && { print "veil already present in $DEST/.lake"; exit 0; }
fallback() { print -u2 "link-veil: $1; lake will fetch Veil on the first build"; exit 0; }
PIN=$(sed -n 's/^rev = "\(.*\)"/\1/p' $DEST/lakefile.toml | head -1)
[[ -d $VEIL_HOME/.lake/build ]] || fallback "no built Veil at $VEIL_HOME"
[[ $(git -C $VEIL_HOME rev-parse HEAD) == $PIN ]] || fallback "shared Veil is not at the pinned rev $PIN"
cmp -s $VEIL_HOME/lean-toolchain $DEST/lean-toolchain || fallback "lean-toolchain differs from Veil's"
rm -rf $DEST/.lake
mkdir -p $DEST/.lake/packages
{ cp -cR $VEIL_HOME $DEST/.lake/packages/veil &&
  rm -rf $DEST/.lake/packages/veil/.lake/packages &&
  cp -cR $VEIL_HOME/.lake/packages/. $DEST/.lake/packages/ ; } 2>/dev/null ||
  { rm -rf $DEST/.lake; fallback "copy-on-write clone failed"; }
print "cloned prebuilt Veil and its dependencies into $DEST/.lake (copy-on-write)"
