#!/usr/bin/env bash
# Runs the fork-bomb tests of the exec cleanup (P7), which `cargo test` skips:
# they run a real fork bomb, capped by `ulimit -u`, and that cap is the whole
# user's, so on a shared machine nothing else of that user can fork while it
# runs. Here they run in a throwaway container, as a user of their own, with
# a pids limit as well. `URITHIRU_ENGINE=docker` picks the engine (default:
# podman if installed). Takes about 10 minutes, mostly the build.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
ENGINE=${URITHIRU_ENGINE:-$(command -v podman >/dev/null && echo podman || echo docker)}
exec "$ENGINE" run --rm --pids-limit 4096 -v "$ROOT:/src:ro" \
  docker.io/library/rust:1.95.0-bookworm bash -c '
set -e
useradd -m t
mkdir /tmp/u && tar -C /src --exclude=./target --exclude=./.lake -cf - . | tar -C /tmp/u -xf -
chown -R t /tmp/u
su t -s /bin/bash -c "export PATH=/usr/local/cargo/bin:\$PATH RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/home/t/.cargo
cd /tmp/u && cargo test -q --lib -- --ignored fork_bomb --test-threads 1 2>&1 | grep -v \"fork: \""
'
