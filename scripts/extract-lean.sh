#!/bin/zsh
# Extracts the core crate to Lean. Without --write, fails on any drift from the checked-in copy.
set -euo pipefail
ROOT=${0:A:h:h}; source $HOME/.local/share/correctness-toolchain/env.sh
OUT=$ROOT/target/aeneas-generated; EXPECTED=$ROOT/verification/aeneas/Core/Generated.lean
mkdir -p $OUT
cargo clean -q -p urithiru-core --manifest-path $ROOT/Cargo.toml
( cd $ROOT/crates/urithiru-core && $CHARON cargo --preset=aeneas --rustc-arg=--cfg=charon --dest-file $ROOT/target/core.llbc -- --lib )
$AENEAS -backend lean -namespace Core -warnings-as-errors -abort-on-error -dest $OUT $ROOT/target/core.llbc
if [[ ${1:-} == --write ]]; then cp $OUT/Core.lean $EXPECTED; print "updated $EXPECTED"
else diff -u $EXPECTED $OUT/Core.lean && print "extraction matches $EXPECTED"; fi
