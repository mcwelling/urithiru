# Spec: Urithiru container lifecycle and exec

Status: **Revision 6. Sections 1 and 2 signed off by the owner on 2026-12-01; P12's wording broadened and re-signed on 2026-12-02; A17 added and signed off on 2026-12-02; revision 5 signed off on 2026-12-02; revision 6 signed off on 2026-12-05.** Changes to sections 1 or 2 need a new sign-off, recorded here.

Revision 6 (2026-12-05), signed off by the owner: P7's note now describes the stop-first cleanup, which the process simulation found a fork bomb needs.

Revision 5 (2026-12-02), signed off by the owner: P7, P8 and P10 were fixed (Urithiru #16, #17, #18), so their notes on the old code now say what the code does. P10's last bullet says which `ensure` it means. A10 narrows to containers without a pidfd.

Revision 4 (2026-12-02): a new assumption, A17, for P9, signed off by the owner. It records a pipe leak found in Syl's tests on macOS; the fix is in `src/spawn.rs`.

Revision 3 (2026-12-02): P12 covered clients that "differ in options, or in engine". Since Phase 1 the container label covers its whole definition, so clients differing in image, mounts, environment or user clash the same way; P12 now says so. The rest of the work follows from this file. "Correct" means "matches this spec". The human owns sections 1 (properties) and 2 (assumptions); the agent drafts them and owns everything downstream. Code is not changed until sections 1 and 2 are signed off.

Revision 2 changes, after review:
- **New properties:** P11 (no cross-project removal), P12 (no mutual recreation), P13 (finished commands keep their processes).
- **P1:** a `fresh` start no longer overrides another session. The "no longer running" exception is replaced by "mount found lost".
- **P10:** now promises that a kill goes only to commands that were running when it happened.
- **A4:** withdrawn and turned into P12.
- **A2:** loses the two-engine case to P12.
- **A6:** no longer covers engine VM restarts, which the model now includes as an event.
- **New assumptions:** A14–A16.
- **New:** section 1.5, the gaps that are recorded but not promised.

Scope: `src/lib.rs` at `40d9cb2` (section 3 was refreshed to it on 2026-12-02; sections 1 and 2 are as signed):
- the lifecycle: `start_or_resume`, `ensure`, `remove`, the marker file and the options label;
- command execution and cleanup: `exec`, `exec_argv`, `kill_tagged`;
- out-of-memory reporting: `new_oom_kills`.

Out of scope:
- whether setup or baking produced a good image;
- stats parsing, which gets property-based tests only;
- engine detection, except that two engines can each claim the same project (P12);
- `interactive`.

Notation:
- A **client** is one `Container` value. Clones share its `lifecycle` mutex and `oom_seen` counter; separately constructed values share neither, even inside one process.
- A **session** is a client from the moment its `start_or_resume` or `ensure` returns `Ok` until one of these happens:
  - its caller drops the last clone;
  - its caller calls `remove`;
  - its process exits.

  A session must be visible to other processes, including after a crash. The current code has no such mechanism; providing one is a phase 3 design question.
- **Clients of a project** are all clients, in any process and on any engine, with the same marker path. P6 and A16 make them compute the same container name.
- A container is **lost** when it is removed, or replaced by another container under the same name.
- An **engine restart** stops every container on the engine. Container ids, labels and filesystems survive it. `/workspace` bind mounts may be lost, and any running exec fails. A restart is an event in the model, not a broken assumption.

Check tags: V = Veil model check, I = Veil inductive invariant, A = Aeneas proof on the extracted core, S = deterministic simulation, R = opt-in tests against a real engine, T = unit or property tests.

## 1. Properties

### Lifecycle (no timing assumption)

#### P1. No session loses its container to another client (V, I, S)
While a session is open, no `start_or_resume` or `ensure` by **another client of the project** loses the session's container. That includes engine restarts in between. In particular:
- A call with `fresh = true` while another session of the project is open returns an error and removes nothing.
- A call whose options differ from the open session's options removes nothing (see P12).

There is one exception. The other client started the container and then found `/workspace` unmounted, and that finding came from a successful mount check. A failed `exec` of the check is not evidence that the mount is lost. Explicit calls to `remove` are not covered, because they are a caller's decision.

*Expected to fail on the current code* in four ways. The model should produce a trace for each:
1. **The setup window.** The marker is written only at the end of a start, after setup, which can take minutes. A second client starting in that window sees the marker and the live id disagree, and removes the container.
2. **Per-value lock.** The `lifecycle` mutex is per value, so it doesn't exclude clients in other processes or separately constructed `Container`s.
3. **Torn marker read** (see A5).
4. **Unchecked removals.** `fresh` removes the container unconditionally. `workspace_mounted()` returns false when its `exec` fails, so an engine error looks like a lost mount.

#### P2. Agreement (V, I, S)
When concurrent `start_or_resume` and `ensure` calls by clients of a project all return `Ok`, and none passed `fresh`, they all name the same container id. After they return, the marker holds that id.

#### P3. Postcondition of a successful start (V, S, R)
When `start_or_resume` or `ensure` returns `Ok`, and since the start last started the container the engine hasn't stopped it, lost its mount, or failed to run the mount check in it (other clients may act meanwhile):
- the container named `name` is running;
- `/workspace` is mounted from `project_dir`;
- its options label equals this client's options or, when another session was already open as it decided, the label the container already had (see P12);
- the marker holds its id and its engine.

#### P4. Resume, don't recreate (V, A, S)
`start_or_resume(fresh = false)` keeps the existing container, without `rm` or `run`, when all of the following hold:
- the marker names this engine and the live container's id;
- the options label matches, or another session of the project is open (see P12);
- `/workspace` is still mounted after start.

It recreates the container only when one of those fails and P1 allows it. This is the property that keeps a user's container state across restarts, engine restarts included.

#### P5. Legacy removal is confined to this project (A, T, R)
`remove_legacy` removes the legacy-named container only if its `/workspace` mount source equals this `project_dir`. R checks the mount source Docker Desktop reports on macOS.

#### P6. Deterministic naming (A, T)
`name_for` depends only on `prefix` and the bytes of `project_dir`. Clients of a project compute the same name (given A16), and different projects get different names (given A7).

#### P11. No cross-project removal (V, S, R)
No operation by a client of project A removes, replaces or stops a container of project B. That includes `remove(hard = true)` and `fresh = true`.

*Expected to fail on the current code under Podman.* `remove(true)` runs `rmi -f` on the baked image, which every project of a caller shares, and Podman's `rmi -f` first removes every container using that image. Docker's `rmi -f` only untags the image. R confirms the behaviour of both engines.

#### P12. No mutual recreation (V, I, S)
Clients of a project that differ in anything the container is created with (its options, user, image, mounts or environment), or in engine, never take turns recreating the project's container.

Definition: a client whose container definition differs from that of an open session uses the existing container, and reports the difference to its caller.

Engines: the marker records the engine along with the id. A client on another engine fails with an error naming the engine that holds the project. It takes over only if no session of the project is open.

*Expected to fail on the current code.* With different options, each client sees the other's label as changed and recreates the container. With two engines, each sees the other's id in the shared marker and recreates its own container, while both containers write to the same bind mount.

### Exec (timing-dependent)

#### P7. Cancelled and timed-out commands leave nothing running (S, R)
Within a bounded time after `exec` or `exec_argv` returns `TimedOut` or `Cancelled`, no process carrying that call's `URITHIRU_EXEC` tag is running in the container. This includes:
- processes that left the process group or session;
- processes forked during cleanup;
- a process the engine starts only after the cancel. This happens when the cancel arrives just after the exec request.

*How the code meets it (since #16):*
- The cleanup stops before it kills: SIGSTOP to each tagged process until a pass finds none running, then SIGKILL until none is left. A process forked during a pass is found by the next. A stopped process can't fork and keeps its pid, so under the container's pids limit even a fork bomb runs out. Each phase stops at 1,000 passes. Without a pids limit (Docker's default), a bomb is bounded only by the pid space or memory.
- The cleanup first leaves a tombstone, and every exec checks for it before its command runs, so a command the engine starts after the cleanup never runs.
- *Still true:* if the cleanup can't run (A9 fails), the in-container `timeout -s KILL` backstop only reaches `timeout`'s own process group.

#### P8. Cleanup is confined to its own command (S, R, T)
`kill_tagged(tag)` sends signals only to processes whose initial environment contains `URITHIRU_EXEC=<tag>` exactly. It never touches other execs, other sessions, or the container's PID 1.

*How the code meets it (since #17):* the cleanup opens a pidfd for each pid before it reads that pid's environment, and kills through the pidfd. So a pid that's reused during the scan is never hit. Without a pidfd (no python3 3.9+, or Linux before 5.3), it checks the process's start time just before the kill, which narrows that window but doesn't close it (A10).

#### P9. Exec returns on time (S, R)
`exec` and `exec_argv` return within `timeout + 10 s` (the `kill_tagged` bound) plus scheduling slack, even if the command ignores signals or the engine hangs. Cancellation is likewise observed within 10 s.

#### P13. Finished commands keep what they started (S, R, T)
When `exec` or `exec_argv` returns normally, with any exit code, Urithiru signals none of its processes. A server the command started stays running. This rules out cleanup that kills every tagged process every time, which would satisfy P7 and P8 trivially. The opt-in test `a_finished_command_keeps_its_server` already checks part of this.

### Out-of-memory reporting (no timing assumption)

#### P10. OOM kills go only to commands that could have caused them (A, T, S)
- The count reported for a command is 0 when it cannot be read. Computing it never panics or overflows.
- A kill is reported only to commands that were running when it happened, so never to one that started afterwards. Several overlapping commands may all report the same kill.
- No kill from before the client's latest start is reported: its latest `start_or_resume`, or `ensure` that restarted the container. *(Revision 5: was "latest `start_or_resume` or `ensure`", which could include an `ensure` that found the container running and did nothing.)*

*How the code meets it (since #18):* each exec reads the container's kill count just before and just after its command, while its own process is alive. It reports the count at the end less the later of the count at its start and the count at the client's latest start (`urithiru_core::oom_kills_during`, proved in Lean). Attributing a kill to exactly the command that caused it is not promised (section 1.5).

## 1.5 Gaps: recorded, not promised

- **Exact OOM attribution.** Telling which of several overlapping commands caused a kill needs a cgroup per exec.
- **Start has no time bound.** `start_or_resume` and `ensure` can block indefinitely if the engine hangs, because setup and the after-start commands run with no timeout. Setup can legitimately take minutes.
- **P1 needs session visibility.** The other clients must be able to tell that a session is open, and see it end when its process crashes. The current code has no such mechanism, so P1 depends on the phase 3 design (for example, a shared `flock` held for the life of the session and an exclusive one to replace the container; see A15).

## 2. Assumptions

| # | Assumption | Needed by | How it could fail |
|---|---|---|---|
| A1 | `run --name N` fails if a container named N exists on that engine. The check and the create are atomic. | P1, P2, P3 | An engine or remote API without name uniqueness. |
| A2 | `inspect`, `start`, `rm -f`, `run` and `exec` on one name are linearizable on one engine. Each takes effect at a single point between the request and the response. | P1–P4, P11, P12 | Docker contexts or remote hosts with caching. |
| A3 | Container ids are unique and never reused. | P1, P2, P4 | Practically never. Ids are 64 hex characters. |
| A4 | *Withdrawn in revision 2.* Clients with different options are now handled by P12. | — | — |
| A5 | A reader of the marker sees either the whole old record or the whole new one, never a torn value. | P1, P2, P4, P12 | **Violated by the current code.** `std::fs::write` truncates and then writes in place, so a concurrent reader can see an empty or partial id, treat the live container as a leftover, and remove it. Kept as an assumption so the model shows what goes wrong without it; phase 3 makes it true with write-then-rename. |
| A6 | Nothing outside Urithiru creates, removes or stops containers with this name, or removes the baked image. Engine restarts are events in the model, not violations of this. | P1, P3, P4, P11 | The user runs `podman rm`; `podman system prune`; the engine VM is deleted and recreated. |
| A7 | The 10-hex-character (40-bit) SHA-256 prefix differs for every project on the host. | P1, P5, P6, P11 | Collision. Negligible below about 10⁵ projects. |
| A8 | Every process a command starts keeps `URITHIRU_EXEC=<tag>` in its initial environment (`/proc/<pid>/environ`). | P7 | `env -i`, `sudo` with env reset, or a daemon started through a supervisor outside the tag. |
| A9 | When a command is cancelled or times out, the container is running, and `kill_tagged`'s engine `exec` gets to run within 10 s. | P7 | The engine is hung, or the container is stopped. The in-container `timeout` then covers only its own process group. |
| A10 | Exec tags (`pid-seq-nanos`) are unique across all processes that exec into the container. In a container where the cleanup has no pidfd (no python3 3.9+, or Linux before 5.3), also: a pid found in `/proc` names the same process when `kill` reaches it. *(Revision 5: the pid half applied to every container.)* | P8 | Tags: PID reuse within one second together with an equal sequence number and equal nanoseconds, or clients on different hosts sharing one engine. Pids, without a pidfd: reuse between the start-time check and the `kill`, made likely by a fork storm inside the container's PID namespace. |
| A11 | Inside the container, `/proc` is visible, `kill` works, `/proc/<pid>/environ` is readable for the command's processes, and the cgroup's `memory.events` (v2) or `oom_control` (v1) is readable. | P7, P8, P10 | Rootless engines with restricted `/proc`; a cgroup v1 layout that differs; commands running as another user than the cleanup (for example the planned host-uid mode under rootful Docker, or setuid binaries). |
| A12 | The host's monotonic clock and tokio's timer advance normally. | P9 | A suspended laptop or VM. |
| A13 | A client process may crash at any point, including between `run` and the marker write. The model includes crashes, so this is not an assumption. It is listed here so it isn't forgotten. | — | — |
| A14 | Nothing inside the container can write the marker file. | P1, P2, P4, P12 | A profile puts the marker in the writable workspace instead of a read-only mount, so code in the container can forge or delete it. Syl's profile satisfies this: `.syl` is mounted read-only. |
| A15 | Once phase 3 adds it: the marker file's filesystem gives working advisory locks (`flock`) between processes on the host, released when the holding process exits. | P1, P2, P12 | Network filesystems (NFS, SMB) or synced folders with weak lock semantics. |
| A16 | Every client of a project reaches it through the same canonical path bytes. | P6, P1 | `canonicalize` fails and the code falls back to the path as given. A case-insensitive macOS filesystem may keep two spellings of one path; this is unverified. |
| A17 | No child process spawned on the host keeps a pipe end it inherited by mistake for longer than a short command runs. Urithiru's children close every inherited descriptor that isn't close-on-exec just before exec; other code in the same process (Syl's own spawns, for example) has to do the same or start only short-lived children. | P9 | On macOS, std marks a new pipe close-on-exec only after making it, so a child another thread spawns in between inherits it. A long-lived child (an MCP server, a slow command) holding the write end keeps whoever reads the pipe waiting past any timeout. |

**Without timing assumptions:** P1–P6, P10, P11 and P12 need no clock, so their failures are protocol bugs, not slow machines. P7, P9 and P13 are the timing-dependent properties. P13 is timing-dependent only in its test: it promises that nothing is sent.

## 3. Protocol (current behaviour, `40d9cb2`)

Refreshed after Urithiru's roadmap Phases 1–5. The lifecycle skeleton is unchanged from `2d881db`, so the model's findings still apply; what changed is noted in **bold**.

The engine holds, for each name, either nothing or a container with:
- an `id`;
- a running or stopped flag;
- a `label`: **now not only the options but a hash of everything the container was created with (image, mounts, environment, user, main process, devcontainer fingerprint, runtimes volume)**;
- a mounted or unmounted flag for `/workspace`;
- the image it was created from.

The marker is a host file holding an id. It does not yet record the engine. Each lifecycle step below is one engine or file operation; the gaps between them are where other clients' steps, crashes and engine restarts can interleave. Two engines on one host are two separate engine states that share the marker.

`start_or_resume(fresh)` holds the per-value `lifecycle` mutex for its whole run.

1. `saved ← fresh ? none : read(marker)`
2. If `saved` is set: `live ← inspect(name).id`. A failed inspect gives none.
3. If `saved = live`, decide whether the container changed: `changed ← inspect(name).label ≠ my_label`. An empty label means the default from before labels existed. A failed inspect means unchanged. **Since the label covers the whole definition, two clients of a project with different profiles (not just options) disagree here.**
4. **Resume** when `saved = live` and nothing changed:
   1. `start(name)`, ignoring errors;
   2. **as root, the host user's account (in host-user mode)**; the after-start commands; **the devcontainer's `postStartCommand`**;
   3. `mounted ← exec(name, mountpoint -q /workspace) succeeded`. **A failed exec still counts as unmounted.** If not mounted: `rm -f(name)`, then a cold start.
5. **Otherwise:**
   1. `remove_legacy`;
   2. `rm -f(name)`, plus, if `fresh`, **`rmi(image)` without `-f`, which fails while any container uses the image. (Before, `rmi -f` on Podman first removed every container, of any project, built from it: P11 was broken. The code now meets P11, and the model checks it: see section 5.)**
   3. a cold start.
6. **`sync_runtimes`: write the `go.mod` version into mise's system config; read the declared runtimes in the container; run the installer container for any missing (a separate container, mounting the shared runtimes volume read-write; it can take minutes).**
7. `oom_seen ← read_oom_kills()`.
8. `write(marker, inspect(name).id)`, **still with `std::fs::write`, which truncates first**. This is the first marker write since step 1, so the time from step 5's `run` to here **now includes image builds (cold start) and runtime installs (step 6)**: the window in which another client's start sees a stale marker is longer than before.

**Cold start:**
1. **Build whatever image is missing: Urithiru's base, the profile's setup layer, its packages layer, or a devcontainer's Dockerfile and Features (possibly minutes). An `image_override` builds nothing.**
2. `run -d --name name … image` **with an inert `sh` main process (no shell startup files) and the full label**. Per A1, this fails if the name is taken.
3. **As root, the host user's account; then** the after-start commands; **then the devcontainer's create and start commands.**

**`ensure`:** if `alive()`, return. Otherwise take the lock, check `alive()` again, and run steps 1–7 with `fresh = false`.

**`exec(cmd, T, cancel)`:**
1. Make a fresh tag t.
2. Spawn `engine exec --env URITHIRU_EXEC=t … timeout -s KILL (T+2)s bash -c cmd`. The engine may start the process in the container at any time up to the response, including after step 4 below begins.
3. Read stdout and stderr together.
4. On reaching T, or on cancel, kill the engine client, then `kill_tagged(t)`, bounded at 10 s. `kill_tagged` runs one pass over `/proc/*/environ`, sending `kill -KILL <pid>` to every process whose environment has the exact line `URITHIRU_EXEC=t`.
5. On a normal return, nothing is killed.

**`new_oom_kills`:** read the container's `oom_kill` count `now`, then `before ← swap(oom_seen, now)`, and return `now − before` (saturating; 0 if `before` was never set). One counter per client, shared by every concurrent exec of that client.

## 4. Engine semantics depended on

- **Podman and Docker:** `run --name` uniqueness (A1), `rm -f` idempotent on a missing name, `start` idempotent on a running container, `inspect` exits non-zero on a missing name.
- **`rmi -f` differs.** Podman removes the containers using the image first; Docker removes only the tag. R confirms both. P11 must hold on both.
- Container ids never change for a container's lifetime, including across stop and start and across engine restarts.
- A stopped container keeps its label, mounts and filesystem. A restart may lose the `/workspace` bind mount, for example after the Podman VM restarts. The code checks for this.
- An `exec` into a stopped or restarting container fails. That failure is not evidence about the mount (P1).

## 5. Verification plan

| Layer | What | Covers |
|---|---|---|
| Design (phase 3) | Move the lifecycle decisions (steps 1–5 and the cold-start choices) into a pure `lifecycle-core` function, `step(state, observation) -> (state, command)`, with no I/O. Ids become opaque `u64` handles in the core and the driver maps strings to them. The engine sits behind a trait in the driver crate, so the simulation can supply a deterministic fake. Candidate changes, decided only after sign-off: a session lock on the marker (shared for the life of a session, exclusive to replace the container); a marker record of engine, id and options written by write-then-rename; a mount check that tells "unmounted" from "exec failed"; `fresh` that removes only this project's container and image; a cancel tombstone plus a cleanup scan that repeats until a pass finds nothing; an OOM count read at the start of each exec. | Makes P1–P4, P7, P10–P12 checkable |
| Veil model | N clients, each running the step sequence above one step at a time. The environment: <ul><li>one or two engines, each with containers for two projects;</li><li>the shared marker, with a torn-write state to test A5;</li><li>client crashes;</li><li>engine restarts that may drop mounts;</li><li>mount-check execs that may fail.</li></ul> Model check 2–3 clients. Design mutants: <ul><li>a lock shared only within one process;</li><li>a non-atomic marker;</li><li>no `alive()` re-check in `ensure`;</li><li>differing options;</li><li>two engines with no engine in the marker;</li><li>`rmi -f` that removes users of the image;</li><li>a failed exec treated as unmounted.</li></ul> | P1–P4, P11, P12 (V) |
| Inductive invariants | Once the design is fixed, prove P1, P2, P11 and P12 for any number of clients. | P1, P2, P11, P12 (I) |
| Aeneas | Extract `lifecycle-core` and the pure helpers: <ul><li>`name_for`'s formatting;</li><li>`parse_oom_kills`;</li><li>the OOM count arithmetic;</li><li>the label comparison.</li></ul> Prove panic freedom, the decision table (P4), and P10's arithmetic. | P4, P5, P6, P10 (A) |
| Simulation | Several `Container` clients against an in-memory engine. A deterministic scheduler interleaves engine calls and injects crashes, failed `run`s, failed execs, engine restarts, lost mounts and torn marker reads. A separate process-tree simulation covers: <ul><li>forks during the `kill_tagged` scan;</li><li>commands the engine starts after a cancel;</li><li>pid reuse between scan and kill;</li><li>concurrent execs with OOM kills at chosen times.</li></ul> | P1–P3, P7–P13 (S) |
| Real engine (opt-in) | On both Podman and Docker: <ul><li>forking stress commands, `setsid` daemons and cancellation storms;</li><li>cancels immediately after spawn;</li><li>two processes calling `start_or_resume` at once, one of them during setup;</li><li>`fresh` with a second project's container present;</li><li>a finished command's server surviving;</li><li>the legacy mount source on Docker Desktop.</li></ul> | P3, P5, P7–P9, P11, P13 (R) |
| Mutants | Targeted mutants per layer, plus `cargo mutants` triage. | All checks |

**Refinement**, a proof that `step_sim` links `lifecycle-core` to the Veil model, is optional for a first pass. Without it, the model and the code are connected only by the simulation and by review. The ledger will say so.

**First results (2026-12-01, Veil model check, `scripts/check-veil.sh`).** `verification/veil/Model/Current.lean`, generated by `scripts/gen_lifecycle_models.py`, has one module per cause. Each module checks one property at 2 clients and 3 ids; modules expecting no violation are also checked at 3 clients and 4 ids. All 14 verdicts match their `-- expect:` lines.

| Module | Cause turned on | Verdict | Shortest trace, in words |
|---|---|---|---|
| CurrentP1, P2, P12 | All, as the code is | violates P1, P2, P12 | Combinations of the rows below. |
| NoLockP1 | No cross-process lock | violates P1 | A runs X and is in setup. B reads the still-empty marker. A writes the marker and opens its session. B removes X. |
| NoLockP2 | No cross-process lock | violates P2 | Two starts both decide to recreate, so they end with sessions on different containers. |
| TornUnderLockP1 | Truncating marker write, **with** the lock | violates P1 | B, resuming A's X, crashes between truncate and fill. The marker stays empty, and B's next start removes X. **This corrects the draft:** the lock does not make A5 unnecessary, because crashes (A13) break it on their own. |
| SpuriousMountP1 | A failed exec counts as a lost mount | violates P1 | B resumes, its mount check's exec fails, and B removes A's X. |
| FreshP1 | `fresh = true` | violates P1 | B starts fresh while A's session holds X, and removes it. |
| OptionsP1 | Different options | violates P1 | B's options differ, B sees the label as changed, and B removes A's X. |
| EnginesP12 | Two engines, one marker | violates P12 | A on Podman and B on Docker each open a session for the same project. |
| LockedP1, LockedP2 | None: lock across start, atomic marker, checked mount, no fresh, one engine, same options | no violation (1,608 and 22,320 states) | The witness trace shows two sessions sharing one container, so the result isn't vacuous. |

Not yet checked:
- **P11:** two projects sharing a baked image.
- **Engine restarts.**
- **P7–P10 and P13:** these belong to the simulation, not the model.

These results are bounded model checks, not proofs. The Locked rows are evidence for the phase 3 design, to be proved for any number of clients with `#check_invariants` on `Model/Protocol.lean`.

**The fixed design (2026-12-02, `Model/Protocol.lean`, generated by `scripts/gen_protocol_models.py`).** Modelled before any code changes, as agreed.

The design:
- **Start lock:** one exclusive `flock`, shared across processes, held for a whole start.
- **Session guard:** each open session holds a shared lock on a session file. A start may remove the container only when no other client holds it (probed by trying for an exclusive lock), except after a successful mount check finds the mount lost.
- **Marker:** written by write-then-rename, and recording the engine.
- **Mount check:** a failed `exec` of the check isn't a lost mount.
- **`fresh`:** refuses while another session is open.
- **Different definitions:** a client whose definition differs from an open session's adopts the container.
- **Other engines:** a client on the other engine refuses while a session is open.

Results, all in `scripts/check-veil.sh`:

| Check | Result |
|---|---|
| Model check, 2 clients and 2 ids, P1, P2, P4 and P12 plus 20 auxiliary invariants | No violation, 3,185,488 states. Witnesses: two sessions sharing one container, and a client with another definition adopting it. |
| **Inductive invariants** (`#check_invariants`): P1, P2, P4, P12 and the 20 clauses, for **any number of clients and containers** | All preserved by every action and established by initialisation. 432 goals proved by cvc5. Since 2026-12-05 cvc5's proofs are rebuilt and checked by Lean's kernel (`veil.smt.trust false`), so cvc5 isn't trusted for them. |
| Mutant: no shared start lock | Breaks P1: a removal check and the removal race another start. |
| Mutant: a failed exec counted as a lost mount | Breaks P1. |
| Mutant: `fresh` unguarded | Breaks P1. |
| Mutant: no adopting | Breaks P1. |
| Mutant: no session guard, and a truncating marker | Breaks P1. |
| Mutant: no session guard, and no engine in the marker | Breaks P12. |
| Design without the atomic marker | **No violation** of P1, P2, P4 or P12 (4,352,912 states). |
| Design without the engine in the marker | **No violation** (3,185,488 states). |

**What the model changed in the design:**
- **The session guard is the essential fix.** Every path that removes a container must check that no other session is open, under the start lock; that covers `fresh` and adopting too.
- **Given the guard, the atomic marker and the engine in the marker aren't needed by any property.** A torn marker now makes a start refuse, or replace a container nobody is using; a client on another engine is refused by the guard. Both stay in the design as hardening: the atomic write means A5 no longer has to hold, and recording the engine lets the error name it.
- **The first model check took 3 clients and 4 ids and was stopped after 20 minutes without a result,** once mounts could be lost at any moment. Small instances are for finding bugs; the guarantee for any size is the invariant proof.

**Implemented (2026-12-02, `lifecycle-fix`).** `crates/urithiru-core` holds the decision as pure Rust: `decide`, `after_resume` and `mount_check`, the model's `inspect` and mount-check steps. `src/lib.rs`'s `start_or_resume_locked` drives it:
- the start lock: an exclusive `flock` on `<marker>.lock`;
- the session lock: a shared `flock` on `<marker>.session`, held for the life of the client, and probed with a non-blocking exclusive try;
- a marker written atomically as `<engine> <id>`.

`verification/aeneas` proves, kernel-checked with standard axioms only, that `decide` never removes the container while another session is open, refuses `fresh` and the other engine under a session, and resumes a sound marked container, and that only a mount check that ran and found the mount lost recreates. A mutant (recreate in place of adopt) breaks the first proof. See [`ledger.md`](ledger.md) for what's proved, tested and assumed.

**Leaving (2026-12-02).** `Container::remove_if_unused` ends a client's session and, under the start lock, removes the container only if no other session is open. The model gains a `leave` action: the fixed design still shows no violation (4,362,832 states), its invariants are still inductive (456 goals, SMT-trusted then; kernel-checked since 2026-12-05), and a mutant whose leave removes regardless (Syl's old exit) breaks P1. Kernel-checked: `leave_removes_only_unused`.

**Two projects and engine restarts (2026-12-03).**
- **P11.** `ProtocolProjects` adds a second project whose containers share the baked image, and `rmi`, which a hard remove or a fresh start runs on it. Without `-f`, `rmi` fails, changing nothing, while any container uses the image. Results: no violation (1 client, 263,908 states); P11 inductive for any size (22 goals, SMT-trusted then; kernel-checked since 2026-12-05); witnesses that both projects' containers can share the image with a session open, and that `rmi` removes the image once nothing uses it. The mutant `RmiForce` (`rmi -f`: Podman first removes every container using the image, Docker only untags it) breaks P11 in two steps: the other project runs a container on Podman, and our `rmi -f` removes it.
- **Engine restarts.** A restart stops the containers, may lose mounts and makes execs fail. The model's `start` now matches the code's start and `ensure`: under the start lock, the client ends its own session and starts again (before, `start` required the client to have no session). Lost mounts and failed mount-check execs were already actions; a stopped container keeps its id, label and marker, and resuming starts it whatever its state, so a restart changes nothing else in the decision. The main model's results are unchanged: no violation in 4,362,832 states, 456 goals inductive.
- **The gate.** `check-veil.sh` treated only a refuted goal (❌) as a failure, so a goal on which cvc5 threw (💥) passed. It now fails on any goal not proved (✅), and on "could not be discharged".

**P5 and P6 (2026-12-03).** Both are single decisions, so they're carried by Aeneas proofs, not the model.
- **P6.** `urithiru-core::hex10` turns the digest's first 5 bytes into the name's 10 hex digits. Kernel-checked: it never panics (`hex10_spec`), every byte is a lowercase hex digit (`hex10_is_hex`), and different digests give different names (`hex10_injective`). **A finding:** `name_for` hashed `to_string_lossy()` of the path, so two paths that aren't valid UTF-8 could render alike and share a name, against P6's "the bytes of `project_dir`". It now hashes the path's own bytes; names of UTF-8 paths are unchanged.
- **P5.** `urithiru-core::legacy_removes` decides the legacy removal. Kernel-checked (`legacy_removes_only_this_project`): it removes exactly when `inspect` succeeded and the `/workspace` source is non-empty and equals the project path byte for byte. **A finding:** the driver trimmed all surrounding whitespace from the source, so a legacy container of `/x ` could be removed for project `/x`. It now strips only the template's newline; and it compares bytes, where it compared `Path`s (which also ignore a trailing `/`). The project path is canonical, so a matching legacy mount is still found.
- **Mutants**, now in `scripts/verify-aeneas.sh`: equality dropped, and a failed inspect ignored (P5); uppercase digits, and a nibble dropped (P6). Each breaks a proof.

**P3 (2026-12-04).** `ProtocolP3` adds to the fixed design what P3 needs: whether each container is running, an engine stop, and the resume's `podman start` as its own step, which can fail; the mount check runs only in a running container. P3 is checked when a start returns `Ok`: the named container is running and mounted, its label is this client's options or another session was open when it decided, and the marker holds it and its engine.
- **Scope.** Other clients may act during the start: under the start lock none of their actions reach the container. The claim is void if the engine faults after the container was last started (a stop, a lost mount, or a failed exec of the mount check on a running container), since no code can prevent that; the start's own mount check covers faults before it.
- **Results.** No violation (1 client, 315,640 states). At 2 clients the state runs out of the gate's 7 GB; checked once outside it (2026-12-05), no violation in 77,076,800 states (30 minutes, 8.5 GB). Inductive for any number of clients with P1, P2, P4 and P12 (660 goals, kernel-checked since 2026-12-05). A witness: a stopped container is started again by a resume. The main model is unchanged, so the refinement still applies.
- **A finding.** A resume ignored a failed `podman start`. The mount check then couldn't run in the stopped container, read as unchecked, and the start returned `Ok` with the container stopped; `ensure` would "restore" it the same way. The mutant `StartUnchecked` (the old code) breaks P3. The driver now returns the error; the fake-engine test `a_resume_whose_start_fails_is_an_error` fails without the fix.
- **A finding in the gate.** `check-veil.sh` found unproved goals with the pattern `[^✅]`, which in the container's C locale is a class of bytes; `❌` shares `✅`'s first byte, so a refuted goal passed there (on macOS's UTF-8 locale it worked). It hid one goal of the new invariants, fixed by adding `resume_has_saved`. The gate now compares fixed strings and fails on an error from `#check_invariants`. Rerun with the fix, every earlier result stands: the main model's 456 goals and `ProtocolProjects`' 22 are proved.

**Simulation (2026-12-04).** Both simulations of the plan above are built.
- **The driver** (`tests/sim.rs`). Two or three clients of one project, each a `Container` on its own thread, run starts (fresh or not), `ensure`, `remove_if_unused` and process restarts against an in-memory engine that this test binary serves (one or two engines), with the marker and its locks on a real filesystem. A seeded scheduler lets one engine call or operation happen at a time and injects engine restarts (mounts may be lost), stops, lost mounts and failed execs, runs and starts; a seed replays the same trace. Since 2026-12-05 it also crashes clients mid-operation (see below). The driver reports its lock, marker, session and decision steps (`urithiru::trace`); each is checked against the engine's true state as it happens: the ledger's obligations 1–5, 7 and 8, and P1, P2, P3, P4 and P12.
- **Results.** No violation in 5,000 seeds: about 10,000 container runs and 11,000 resumes, with 4,500 engine faults, 1,700 failed execs and 3,500 failed runs or starts; every decision is reached (`RefuseBusy` 13 times). 300 seeds run in `cargo test` in about 5 s. Eight driver mutants each fail it (`scripts/sim-mutants.sh`). Not covered: torn marker reads, which the atomic write rules out; concurrent execs with OOM kills (P10's S).
- **Client crashes (2026-12-05).** A client can crash just after any step the driver reports, or at an engine call, before or after the engine acts. Its thread unwinds, which closes its start-lock and session files as a process's death would; the engine refuses its later calls; a marker it writes before its next step is on disk, so the world records it; and a new process takes its place and goes on with the script. A client that takes the start lock waits until a dying one has closed all its files, since a process's death frees them together but an unwinding thread frees the start lock first. No violation in 10,000 seeds, with about 15,000 crashes. The crashes found no driver bug. They found harness bugs: a stuck run that already had a violation never stopped, and three ways the model and the files disagreed around a crash.
- **The cleanup** (`tests/proc_sim.rs`). A model of the container's processes and of the scan as `PIDFD_SCAN` and `shell_scan` do it, one tick per step: a loop forking at every tick is cleared in a few passes, where one pass misses its forks; a wrapper started after the tombstone never runs; under fast pid reuse the pidfd scan never hits another process, and the shell fallback does (A10).
- **A finding: a fork bomb defeated the scan.** When every process the command starts forks too, about once per pass or faster, no run cleared it within 1,000 passes, with or without a pids limit: each kill frees a pid the bomb refills, and a pass grows with the processes it scans. Both scans now stop first: SIGSTOP to each tagged process not already stopped until a pass finds none running, then SIGKILL until a pass finds none. A stopped process can't fork and keeps its pid, so under a pids limit the bomb runs out; in the model every case clears in 4–5 passes. New unit tests (Linux) clear a real fork bomb, capped by `ulimit -u`, with each scan within a 60 s deadline, and fail with the old one (both old scans were still running at the deadline); and kill a process that was already stopped, which the stop phase passes over.

**Still to do:**
- **Refinement:** done for the decisions (2026-12-02). `verification/refinement` proves that the model's `inspect`, mount-check and `leave` steps are exactly what the extracted `decide`, `after_resume` and `leave_removes` decide; eight mutants each break it. The driver's I/O around the decisions is connected by review and the driver simulation (ledger obligations 1–8), not by proof.
- **P7 and P10:** fixed (#16, #18), with P8 (#17). The simulations are built, and the cleanup stops before it kills (2026-12-04; see above).
- **P11 and engine restarts:** done (2026-12-03); see below.
- **P5 and P6:** done (2026-12-03); see below.
- **P3:** done (2026-12-04); see above.
- **SMT reconstruction:** done (2026-12-05). The generator sets `veil.smt.trust false`, so Veil has lean-smt rebuild each invariant goal's cvc5 proof for Lean's kernel: all 1,201 goals of the protocol models, in about 2.5 minutes (the whole gate, model checks included, takes 7.5). `check-veil.sh` fails on any goal Veil trusts. One exception, explicit in the model: P3's non-vacuity witness `resume_restarts`, whose rebuild exceeds `simp`'s recursion limit; a witness shows only that the model isn't vacuous.

**Expected first results** (as drafted before the model ran), each a phase 3 design change made only after this spec is signed off:
- **P1 violations.** The model should show four:
  - removal during the setup window;
  - the per-value lock;
  - a torn marker read;
  - a failed mount check treated as a lost mount.
- **P11 violation:** `fresh` under Podman.
- **P12 violations:** two clients with different options, and two engines, recreating each other's containers.
- **P7 survivors** in the process simulation: one from a fork during the scan, and one from a command started after the cancel.
- **P10 violation:** a command that started after a kill collects it.
