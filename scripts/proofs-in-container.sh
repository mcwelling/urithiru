#!/bin/zsh
# Runs the proof gates in a container holding the pinned toolchain
# (verification/toolchain/Containerfile), so they need nothing installed but
# Podman or Docker. With no arguments runs all three gates; otherwise runs the
# scripts named, e.g. `proofs-in-container.sh verify-aeneas`.
#
# The checkout is mounted at /src. The Lake packages and builds, the cargo
# target and the cargo registry live in volumes over it, so the container
# never writes the host's .lake or target (which hold macOS builds) and a
# second run reuses the first's builds. The first run fetches Mathlib's cache
# and Veil and builds the rest: expect about half an hour and 10-15 GB.
# The container is capped at URITHIRU_PROOFS_MEMORY (default 7g), so running
# out of memory fails the build instead of stalling the engine's VM, and
# checks the Veil modules one at a time (all three at once need over 7 GB).
# `URITHIRU_PROOFS_ENGINE=docker` picks the engine; `--rebuild` rebuilds the
# image; `--reset` removes the volumes first.
set -euo pipefail
ROOT=${0:A:h:h}
ENGINE=${URITHIRU_PROOFS_ENGINE:-$( (( $+commands[podman] )) && print podman || print docker)}
IMAGE=localhost/urithiru-proofs:$(shasum -a 256 $ROOT/verification/toolchain/Containerfile | cut -c1-12)
VOLS=(aeneas veil refinement target cargo)

rebuild=0; gates=()
for a in "$@"; do
  case $a in
    --rebuild) rebuild=1 ;;
    --reset) for v in $VOLS; do $ENGINE volume rm -f urithiru-proofs-$v >/dev/null; done ;;
    *) gates+=(${a%.sh}) ;;
  esac
done
(( $#gates )) || gates=(verify-aeneas check-veil verify-refinement)

if (( rebuild )) || ! $ENGINE image inspect $IMAGE >/dev/null 2>&1; then
  $ENGINE build -t $IMAGE -f $ROOT/verification/toolchain/Containerfile $ROOT/verification/toolchain
fi

cmd=${(j: && :)${gates/#/scripts/}/%/.sh}
exec $ENGINE run --rm --memory ${URITHIRU_PROOFS_MEMORY:-7g} --memory-swap ${URITHIRU_PROOFS_MEMORY:-7g} \
  -e VEIL_ONE_AT_A_TIME=1 \
  -v $ROOT:/src \
  -v urithiru-proofs-aeneas:/src/verification/aeneas/.lake \
  -v urithiru-proofs-veil:/src/verification/veil/.lake \
  -v urithiru-proofs-refinement:/src/verification/refinement/.lake \
  -v urithiru-proofs-target:/src/target \
  -v urithiru-proofs-cargo:/usr/local/cargo/registry \
  $IMAGE zsh -c $cmd
