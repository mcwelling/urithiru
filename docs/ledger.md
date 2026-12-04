# Coverage ledger: Urithiru's container lifecycle

What is proved, what is only tested, and what is assumed, per property of [`spec.md`](spec.md) (revision 5). Measured against the previous bar (unit tests and a few real-engine tests), not against perfection: this is not a claim that the lifecycle is bug-free.

As of 2026-12-04.

## How the layers connect

```
docs/spec.md (properties, assumptions; owner-signed)
   │
   ├── verification/veil/Model/Current.lean    the code as it was: each bug pinned to a cause
   ├── verification/veil/Model/Protocol.lean   the fixed design: model check + inductive invariants
   ├── verification/veil/Model/Mutants.lean    one fix off each: each breaks its property
   │
   ├── crates/urithiru-core                    the design's decisions, as pure Rust
   │      ├─ verification/aeneas/Core/Proofs.lean   Aeneas proofs on the extracted code (kernel-checked)
   │      └─ verification/refinement               the extracted decisions are the model's steps (kernel-checked)
   │
   ├── src/lib.rs (start_or_resume_locked)     the driver: locks, engine calls, marker
   │      ├─ tests/sim.rs                     driver simulation: obligations and properties checked on every trace
   │      └─ unit tests (fake engine), tests/real_engine.rs (real Podman, CI: Docker and Podman)
   │
   └── src/lib.rs (kill_tagged_script)         the exec cleanup
          └─ tests/proc_sim.rs                process simulation: forks, pid reuse, the tombstone
```

The model's `inspect` step and `urithiru_core::decide` are the same decision, written twice. **They are connected by proof** (`verification/refinement`, gate `scripts/verify-refinement.sh`). The model's decision steps are exactly what the extracted code decides, each stated as an `↔` about Veil's own transition relation, kernel-checked with Lean's standard axioms:
- `inspect_is_decide`: `inspect` is `decide`;
- `mount_check_is_after_resume`: `mount_ok`, `mount_lost` and `mount_exec_failed` are `after_resume`;
- `leave_is_leave_removes`: `leave` is `leave_removes`.

So the code takes no decision the model lacks, and the model none the code doesn't. Eight mutants of the extracted code each break a proof, for example adopt turned into recreate, a failed mount check that recreates, or a leave that always removes. Veil's link from these transitions to the form its invariant proofs use (`tr_eq_wpSucc`) is kernel-checked too.

Two things are not proved, but are checked on every trace of the driver simulation (`tests/sim.rs`):
- `observe`, which says how the driver builds the `Observation` from what it reads (obligation 8, below);
- the order and locking of the driver's other steps (obligations 1–7).

The simulation runs two or three clients of one project, each its own `Container` on its own thread, against an in-memory engine (one or two engines), sharing one marker and its locks on a real filesystem. A seeded scheduler lets one engine call or operation happen at a time and injects engine restarts (mounts may be lost), stops, lost mounts and failed execs, runs and starts; a seed replays the same trace. The driver reports its lock, marker, session and decision steps (`urithiru::trace`), and each is checked as it happens against the engine's true state: obligations 1–5, 7 and 8, and P1, P2, P3, P4 and P12. Over 5,000 seeds (about 10,000 container runs and 11,000 resumes, with 4,500 engine faults, 1,700 failed execs and 3,500 failed runs or starts), no violation, and every decision is reached. Eight mutants of the driver each fail it (`scripts/sim-mutants.sh`): no start lock, the probe with its own session open, the probe ignored, a stale marker read as this one, a failed `podman start` ignored, a failed mount check read as lost, a leave that doesn't probe, and the session opened before the marker is written. It doesn't model a client crashing mid-start (a thread can't release its locks as a process would; the model has crashes) or obligations 6, 9 and 10.

## Per property

| Property | Proof on the model | Carried to code | Other evidence | Needs |
|---|---|---|---|---|
| **P1** no session loses its container | Inductive for any number of clients and containers (`#check_invariants`, **SMT-trusted**). Model check: no violation (2 clients, 2 ids). Includes a client leaving (`leave`). | **Theorem** `decide_never_removes_under_a_session` and `decide_refuses_fresh_under_a_session` (kernel-checked); `after_resume_recreates_only_on_a_lost_mount`; `mount_check_spec`; `leave_removes_only_unused`. **Refinement:** the model's `inspect`, mount-check and `leave` steps are the code's decisions, so the model's P1 applies to them. | Driver simulation: no violation in 5,000 seeds, and the driver mutants that break P1 (a failed mount check read as lost, the probe ignored, a leave that doesn't probe) are caught. Mutants: no shared lock, a failed exec counted as a lost mount, unguarded fresh, no adopting, no guard with a torn marker, an unguarded leave (Syl's old exit): each breaks P1. Fake-engine test: an open session refuses fresh and is adopted. Real Podman: two clients at once, fresh refused, adopting. | A1, A2, A3, A6, A7, A13, A14, A15, A16 |
| **P2** agreement | Inductive, SMT-trusted; model check as for P1. | Not carried by a theorem: it follows from the driver holding the start lock across a whole start (an obligation, below), which the driver simulation checks. | Driver simulation: no violation in 5,000 seeds. Real Podman: two clients starting one project at once name the same container. | A1, A2, A3, A15 |
| **P3** postcondition of a start | `ProtocolP3` (the fixed design plus running containers, engine stops and the container start): model check, no violation (1 client, 315,640 states); inductive for any number of clients, SMT-trusted (660 goals with P1, P2, P4 and P12). Checked at a start's return: the named container is running and mounted, labelled with this client's options or another session was open when it decided, and the marker holds it; claimed unless the engine faulted after the container was last started (a stop, a lost mount, or a failed exec of the mount check on a running container). Other clients may act. Witness: a stopped container is started again by a resume. Mutant `StartUnchecked` (a failed `podman start` ignored) breaks it. | Not carried by a theorem: it rests on the driver returning a failed `podman start` (obligation 10) and on obligations 1 and 4. | Driver simulation, with failed `podman start`s and engine stops injected: no violation in 5,000 seeds; with the start's error ignored it fails. Fake-engine test `a_resume_whose_start_fails_is_an_error` (fails without the fix). Real-engine tests check running, mounted, label and marker after starts. | A1, A2, A6 |
| **P4** resume, don't recreate | Inductive (`needless` ghost), SMT-trusted. | **Theorem** `decide_resumes_a_sound_container`; refinement as for P1. | Driver simulation: no `rm` or `run` without a Recreate decision or a lost mount. Unit tests; real-engine resumes keep their container. | A2, A3, A6 |
| **P5** legacy removal confined | Not modelled (a single decision, no interleaving). | **Theorem** `legacy_removes_only_this_project`: `legacy_removes` is true exactly when `inspect` succeeded and the `/workspace` source is non-empty and equals the project path byte for byte. Mutants (equality dropped; a failed inspect ignored) each break it. | Unit tests of the decision and of `remove_legacy` against a stand-in engine, including a source with a trailing space (once trimmed to match). | A7 |
| **P6** deterministic naming | Not modelled (a pure function). | **Theorems** `hex10_spec` (never panics; each byte's two nibbles as hex digits), `hex10_is_hex` (every byte `0`–`9` or `a`–`f`) and `hex10_injective` (different digests, different hash parts). Mutants (uppercase digits; a nibble dropped) each break one. The rest is review: `name_for` is `<prefix>-` and `hex10` of the first 5 bytes of SHA-256 of the path's bytes (obligation 9). | Unit tests: the name is unchanged for UTF-8 paths, and two non-UTF-8 paths that the old code (hashing a lossy UTF-8 rendering) named alike now differ. | A7, A16 |
| **P7** no leftover processes | Process simulation (`tests/proc_sim.rs`), a model of the scan as the scripts do it: a loop forking at every step is gone in a few passes (a single pass misses its forks), and a command whose wrapper starts after the tombstone never runs. **A fork bomb defeats the scan**: once each process forks about as often as a pass takes, no run clears it within 1,000 passes, with or without a pids limit, since each kill frees a pid the bomb refills. A scan that stops each process (SIGSTOP) before killing them all clears every case in 3–5 passes under a pids limit, since a stopped process can't fork and keeps its pid. Not yet in the code. | Not carried. | Real tests of timeouts and cancels (Syl's `real_podman.rs`). Both known gaps fixed: the cleanup scans until a pass kills nothing (unit test, Linux: a command forking throughout), and leaves a tombstone that every exec checks before it runs (unit test: a command started after its cleanup never runs, failing without the tombstone). Real-engine test `a_cancelled_command_leaves_nothing_running`: a forking command that times out, and 20 commands cancelled as they start. | A8, A9, A11 |
| **P8** cleanup confined | Not modelled. | Not carried. | Unit test of the kill script's match. PID reuse: the cleanup kills through a pidfd (python3's `os.pidfd_open`), opened before the pid's environment is read, so a reused pid is never hit; this holds by construction and isn't tested on a real kernel, since forcing a pid's reuse needs privileges CI lacks. The process simulation reuses pids fast: the pidfd scan never hit another process in 1,000 runs, and the shell fallback hit one 11 times (A10). Unit tests (Linux) that the pidfd scan and the shell fallback each kill only tagged processes, forked ones included. Without python3 3.9+ or Linux 5.3+, the fallback compares the start time before and just before the kill, which narrows the window but doesn't close it. | A10, A11 |
| **P9** exec returns on time | Not modelled. | Not carried. | Real timeout test. Unit tests that a child doesn't keep a pipe it inherited by mistake (`spawn.rs`, with a control showing it would without the fix). | A12, A17 |
| **P10** OOM kills only to commands that could cause them | Not modelled. | **Theorems** `oom_kills_during_counts_only_while_running` (the count at the end less the later of the counts at the command's start and the client's start, with no underflow) and `oom_kills_during_unknown_is_zero` (kernel-checked). | The shared counter is gone: each exec's wrapper reads the count just before and just after its command, while its own process is alive, and reports both on a last stderr line that `exec` takes off. Unit tests of that line and of the wrapper. Real-engine test `an_oom_kill_goes_only_to_commands_that_were_running`: the killed command and one running alongside report the kill, and a command started afterwards doesn't. | A11 |
| **P11** no cross-project removal | Model check (`ProtocolProjects`: a second project's containers share the baked image; 1 client, 263,908 states, no violation) and inductive for any size, SMT-trusted. Witnesses: both projects' containers on one engine with a session open; `rmi` removing the image once unused. Mutant `RmiForce` (`rmi -f`) breaks it: the other project runs a container on Podman, our `rmi -f` removes it. | Not carried: it rests on `remove_container` running `rm -f` on this project's name and `rmi` without `-f` (review, and the unit test `a_missing_image_is_built_and_a_hard_remove_spares_other_projects`). | The unit test checks the command line; the real tests don't exercise a second project's container. | A1, A6, A7 |
| **P12** no mutual recreation | Inductive, SMT-trusted. | **Theorem** `decide_refuses_the_other_engine_in_use`; adopting is covered by `decide_never_removes_under_a_session`; refinement as for P1. | Driver simulation, with clients of differing options and on both engines: no two engines' containers in use at once, no violation in 5,000 seeds. Mutant (no guard, no engine in the marker) breaks P12. Fake-engine and real tests of adopting. | A2, A15 |
| **P13** finished commands keep what they started | Not modelled. | Not carried. | Real test `a_finished_command_keeps_its_server` (Syl). | A8 |

## What the model changed

- **The session guard is the essential fix.** Every path that removes the container checks, under the start lock, that no other session is open (except a mount check that ran and found the mount lost).
- **Given the guard, two planned fixes aren't needed by any property:** the atomic marker write and the engine in the marker. With each turned off, P1, P2, P4 and P12 still hold (no violation in 4,352,912 and 3,185,488 states). Both stay as hardening: the atomic write means **A5 no longer has to hold**, and the engine lets an error name it.
- **An invariant I first wrote was wrong,** not the design: a start that finds a lost mount may recreate the container while other sessions are open. The model check found it.

## Obligations on unverified code (the driver, `src/lib.rs`)

These are what the proofs assume of the code around the core functions (`decide`, `hex10`, `legacy_removes`) and the models. They're met by review and the tests above, not proved; the driver simulation checks 1–5, 7 and 8 on every trace:

1. The start lock (`<marker>.lock`, exclusive `flock`) is held from before the marker is read until after the marker is written and the session lock is taken.
2. The client's own session is closed before `others_in_session` probes, so the probe sees only other clients.
3. `others_in_session` is a non-blocking exclusive try on `<marker>.session`: `WouldBlock` means a session is open; any other error stops the start rather than guessing.
4. The marker is written (write-then-rename) and the session lock taken only after the container is started, still under the start lock.
5. Every removal of the container during a start goes through a `Decision::Recreate` from `decide`, or an `AfterResume::Recreate` from a mount check that ran (`mount_check` on `mountpoint`'s exit code).
6. A session lasts as long as the client: the shared lock's file lives in the `Container` and its clones, and is released when the last is dropped or the process exits.
7. `remove_if_unused` holds the start lock, ends its own session before probing, and removes only when `leave_removes` says so. Callers that leave a project use it, not `remove`.
8. The `Observation` that `start_or_resume_locked` builds is the refinement's `observe`: `marker` is `OtherEngine` when the marker names the other engine, else `Mine` when its id is the live container on this engine, else `Stale` if there is a marker, else `Absent` (and `Absent` when `fresh`); `label_ok` holds only for `Mine`; and a mount check that ran (`Mounted`, `Unmounted`) reports the mount as it is (`mountSaw`).
9. `name_for` hashes the path's own bytes (`as_os_str().as_bytes()`), passes the digest's first 5 bytes to `hex10`, and returns `<prefix>-` followed by its 10 characters; the name's length is fixed past the prefix, so it is injective in the prefix and the digest. `remove_legacy` passes `inspect`'s success, its output less one trailing newline (and carriage return), and `project_dir`'s bytes to `legacy_removes`, and removes only when it says so.
10. A resume returns the error when `podman start` fails, rather than going on to the mount check (which can't run in a stopped container, and would read as unchecked).

**A finding from the tests:** a released `flock` can look held for a moment while the same process forks a child, because the child holds a copy of every descriptor until it execs. A waiting start just waits; a `fresh` issued in that instant is refused and can be retried. The tests retry for up to two seconds.

**A finding from Syl's tests:** on macOS the standard library makes a pipe and only then marks it close-on-exec, so a child spawned by another thread in between inherits it. A long-lived child (an MCP server, a slow `exec`) then holds the pipe open, and whoever reads it waits past any timeout, which breaks P9. A standalone reproduction stalled 6 of 3,000 short commands under load. Every child Urithiru spawns now closes, just before exec, each descriptor above stderr that isn't close-on-exec (`src/spawn.rs`); the reproduction then stalled none. This relies on every spawn in the process doing the same or being short-lived (**A17**): Syl does the same for its own spawns.

## Gaps

- **The driver's sequence.** The decisions are proved to be the model's steps, but the driver's I/O around them is only simulated, not proved: that it reads, removes, runs and writes in the model's order under the locks, and builds the observation as `observe` does (obligations 1–8). The simulation checks them on 5,000 seeded interleavings with engine faults, but not a client crashing mid-start.
- **SMT trust.** The model's invariants are cvc5-checked and trusted, not reconstructed for Lean's kernel. Reconstruction hasn't been tried.
- **P3 at 2 clients.** `ProtocolP3`'s state runs out of 7 GB at 2 clients, so its model check is at 1; the claim for other clients acting rests on its inductive invariants (SMT-trusted).
- **Every lifecycle property is modelled.** (P5 and P6 are single decisions, carried by theorems instead. Engine restarts are covered: every start, `ensure` after a restart included, ends the client's own session under the start lock, and a restart's lost mounts and failing execs are actions; a stopped container keeps its id, label and marker, so nothing else in the decision changes.)
- **P8 without python3.** In an image with no python3 3.9+, PID reuse is narrowed, not ruled out (A10).
- **P7 under a fork bomb.** The process simulation shows the scan loses to a command whose every process forks about once per pass or faster: passes stop at 1,000 with processes left. A stop-first scan fixes it in the model under a pids limit; it isn't in the code yet. A command that forks from one loop is cleared.
- **Not in CI:** the Aeneas, Veil and refinement gates take about 30 minutes together, too slow for every PR. They run locally (`scripts/verify-aeneas.sh`, `scripts/check-veil.sh`, `scripts/verify-refinement.sh`), either with the correctness toolchain installed or, with only Podman or Docker, in a container holding the pinned toolchain (`scripts/proofs-in-container.sh`, built from `verification/toolchain/Containerfile`). The container's first run builds Veil from source and takes over an hour; later runs reuse its volumes. In the container the Veil modules are checked one at a time, since all three at once need more than 7 GB.

## Trusted base

The Lean kernel; Veil; cvc5 (trusted for the model's invariants); Charon and Aeneas (the extraction); rustc and the Rust standard library (`File::lock`, `try_lock`, `lock_shared`, `rename`); the OS's `flock` (A15) and atomic `rename`; Podman and Docker (A1, A2); tokio; the host clock (A12); the CPU.
