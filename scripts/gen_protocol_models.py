#!/usr/bin/env python3
"""Generate the Veil models of Urithiru's FIXED lifecycle design (phase 3 of
the correctness workflow; docs/spec.md sections 1 and 5):

  verification/veil/Model/Protocol.lean  every fix on: must show no violation,
                                         with witnesses, and its invariants
                                         are checked for any number of clients.
  verification/veil/Model/Mutants.lean   one fix off per module: each must
                                         violate the property it protects.

The design:
  lock          one start lock across processes (flock), held for a whole start
  guard         a start removes the container only when no other session is
                open (a session holds a shared lock; the start probes for an
                exclusive one), except after a successful check finds the
                mount lost
  atomic        the marker is written by write-then-rename
  mount_exec    a failed exec of the mount check isn't a lost mount
  fresh_guard   fresh refuses while another session is open
  adopt         a client whose definition differs from an open session's
                uses the container instead of recreating it
  engine_marker the marker records the engine; a client on the other engine
                refuses while a session is open
  leave_guard   a client leaving (remove_if_unused) ends its session and,
                under the start lock, removes the container only if no other
                session is open
  rmi_plain     removing the shared image (a hard remove, or fresh) uses rmi
                without -f, which fails while any container uses the image
  start_checked a resume whose `podman start` fails returns the error instead
                of going on to the mount check (which can't run on a stopped
                container, so it reads as "unchecked")

Every start (start_or_resume, and ensure after an engine restart stops the
container) ends the client's own session under the start lock and starts
again. An engine restart's other effects are already actions: a lost mount
(lose_mount) and a failing exec of the mount check (mount_exec_failed); a
stopped container keeps its id, label and marker. Stopping a container
(stop) is the restart's third effect.

P3 is the postcondition of a start that returns Ok: the container is running
and mounted, its label is this client's options or another session was open
when it decided, and the marker holds it. It is claimed unless the engine
faulted after the container was last started: a stop, a lost mount, or a
failed exec of the mount check on a running container (the ghost disturbed).
Other clients may act: under the start lock none of their actions reach it.
ProtocolP3 adds what P3 needs (running containers, stops, the container
start, the ghosts) to the fixed design. That state doesn't fit in memory at 2
clients, so it is model-checked at 1; its invariants, which include P3, are
checked for any number of clients.

ProtocolProjects adds a second project whose containers share the baked
image (P11), checked at one client: the only operation that reaches another
project's container is rmi.

Run from anywhere; scripts/check-veil.sh builds and judges them.
"""
from pathlib import Path

DIR = Path(__file__).resolve().parent.parent / "verification/veil/Model"
FIXED = dict(lock=True, guard=True, atomic=True, mount_exec=True, fresh_guard=True, adopt=True, engine_marker=True, leave_guard=True,
             rmi_plain=True, start_checked=True, projects=False, p3=False)

PROPS = {
    "P1": "safety [P1] ¬ p1bad",
    # Sessions on one engine whose containers both exist name the same one
    # (a container whose mount was lost may have been replaced: P1's exception).
    "P2": "safety [P2] session C X ∧ session D Y ∧ ceng C = ceng D ∧ named (ceng C) X ∧ named (ceng D) Y → X = Y",
    "P4": "safety [P4] ¬ needless",
    "P12": "safety [P12] (∃ x, session C x) ∧ (∃ y, session D y) → ceng C = ceng D",
    "P11": "safety [P11] ¬ p11bad",
    "P3": "safety [P3] ¬ p3bad",
}

# Inductive invariants for the fixed design (beyond the safety properties).
INVARIANTS = [
    "invariant [one_lock] lk C ∧ lk D → C = D",
    "invariant [busy_holds_lock] pc C ≠ Idle → lk C",
    "invariant [sessions_are_idle] session C X → pc C = Idle",
    "invariant [one_container_per_engine] named E X ∧ named E Y → X = Y",
    "invariant [named_was_used] named E X → used X",
    "invariant [one_session_each] session C X ∧ session C Y → X = Y",
    "invariant [removing_alone] pc C = Rm → (session D X → D = C)",
    "invariant [session_is_marked] session C X ∧ named (ceng C) X → marker X ∧ markerEng = ceng C",
    "invariant [one_marker] marker X ∧ marker Y → X = Y",
    "invariant [saved_matches_marker] (pc C = Inspect ∨ pc C = Boot ∨ pc C = Resume) ∧ saved C X → marker X",
    "invariant [saved_is_marker] (pc C = Inspect ∨ pc C = Boot ∨ pc C = Resume) ∧ ¬ fresh C ∧ marker X → saved C X",
    "invariant [saved_engine_is_marker_engine] (pc C = Inspect ∨ pc C = Boot ∨ pc C = Resume) → savedEng C = markerEng",
    "invariant [session_used] session C X → used X",
    "invariant [tmp_is_named] pc C = WFill ∧ tmp C X → named (ceng C) X",
    "invariant [named_is_tmp] pc C = WFill ∧ named (ceng C) X → tmp C X",
    "invariant [busy_same_engine] (pc C = Boot ∨ pc C = Resume ∨ pc C = Run ∨ pc C = Write ∨ pc C = WFill) ∧ session D X → ceng D = ceng C",
    "invariant [rm_only_unsound] pc C = Rm ∧ ¬ fresh C → ¬ sound_current C",
    "invariant [resumed_is_named] (pc C = Boot ∨ pc C = Resume) ∧ saved C X → named (ceng C) X ∧ markerEng = ceng C",
    "invariant [session_engine_marked] session C X → markerEng = ceng C",
    "invariant [not_fresh_unless_starting] fresh C → pc C ≠ Idle",
]

P3_INVARIANTS = [
    # P3: what a start has established so far, at each step after its decision.
    "invariant [resume_has_saved] (pc C = Boot ∨ pc C = Resume) → has_saved C",
    "invariant [resume_label] (pc C = Boot ∨ pc C = Resume) ∧ saved C X → lbl X = opt C ∨ adopted C",
    "invariant [resume_running] pc C = Resume ∧ ¬ disturbed C ∧ saved C X → running X",
    "invariant [write_post] pc C = Write ∧ ¬ disturbed C ∧ named (ceng C) X → running X ∧ mounted X ∧ (lbl X = opt C ∨ adopted C)",
    "invariant [wfill_post] pc C = WFill ∧ ¬ disturbed C → post_ok C",
]


def module(name, f, props, checks, note, invariants=False, witness=False):
    # With P3, a resume first starts the container (Boot), then checks the mount.
    RESUME = "Boot" if f["p3"] else "Resume"
    L = []
    w = L.append
    w(f"/-! {note} -/")
    w(f"veil module {name}")
    w("type client")
    w("type cid")
    if f["projects"]:
        w("type oid                             -- another project's containers")
    w(f"enum PC = {{Idle, Read, Inspect, {'Boot, ' if f['p3'] else ''}Resume, Rm, Run, Write, WTrunc, WFill}}")
    w("enum Opt = {O1, O2}")
    w("enum Eng = {Podman, Docker}")
    w("")
    w("relation named : Eng → cid → Bool     -- the container holding the name, per engine")
    w("function lbl : cid → Opt              -- its label (the whole definition, abstracted)")
    w("relation mounted : cid → Bool         -- /workspace still mounted")
    if f["p3"]:
        w("relation running : cid → Bool         -- the container is running")
    w("relation used : cid → Bool            -- ids ever allocated (A3)")
    w("relation marker : cid → Bool          -- the host marker file")
    w("individual markerEng : Eng            -- the engine it records")
    w("function pc : client → PC")
    w("function opt : client → Opt")
    w("function ceng : client → Eng")
    w("relation fresh : client → Bool")
    w("relation saved : client → cid → Bool")
    w("function savedEng : client → Eng")
    w("relation tmp : client → cid → Bool")
    w("relation session : client → cid → Bool  -- holds the shared session lock")
    w("relation lk : client → Bool              -- holds the start lock")
    w("individual p1bad : Bool                  -- ghost: a session's container was removed (P1)")
    w("individual needless : Bool               -- ghost: a sound, current container was recreated (P4)")
    if f["p3"]:
        w("relation adopted : client → Bool         -- ghost: another session was open when it decided (P3)")
        w("relation disturbed : client → Bool       -- ghost: the engine faulted since its container last started (P3)")
        w("individual p3bad : Bool                  -- ghost: a start returned Ok without P3's postcondition")
    if f["projects"]:
        w("relation other : Eng → oid → Bool        -- another project's containers, from the shared image")
        w("relation image : Eng → Bool              -- the baked image both projects use")
        w("individual p11bad : Bool                 -- ghost: another project's container was removed (P11)")
    w("")
    w("#gen_state")
    w("")
    w("ghost relation others_in_session (c : client) := ∃ d x, d ≠ c ∧ session d x")
    if f["engine_marker"]:
        w("ghost relation marker_mine (c : client) := savedEng c = ceng c ∧ ∃ x, saved c x ∧ named (ceng c) x")
        w("ghost relation marker_other (c : client) := savedEng c ≠ ceng c ∧ ∃ x, saved c x")
    else:
        w("ghost relation marker_mine (c : client) := ∃ x, saved c x ∧ named (ceng c) x")
    w("ghost relation label_ok (c : client) := ∃ x, saved c x ∧ named (ceng c) x ∧ lbl x = opt c")
    w("ghost relation held_by_other (c : client) := ∃ d x, d ≠ c ∧ session d x ∧ named (ceng c) x")
    w("ghost relation taken (e : Eng) := ∃ x, named e x")
    w("ghost relation lock_free := ∀ d, ¬ lk d")
    w("ghost relation saved_mounted (c : client) := ∃ x, saved c x ∧ mounted x")
    w("ghost relation saved_unmounted (c : client) := ∃ x, saved c x ∧ named (ceng c) x ∧ ¬ mounted x")
    w("-- The current marker names this client's live, sound container.")
    w("ghost relation sound_current (c : client) := ∃ x, marker x ∧ markerEng = ceng c ∧ named (ceng c) x ∧ lbl x = opt c ∧ mounted x")
    if f["p3"]:
        w("ghost relation saved_running (c : client) := ∃ x, saved c x ∧ running x")
        w("ghost relation has_saved (c : client) := ∃ x, saved c x")
        w("-- P3, about to return Ok: the container it will mark is the named one, running,")
        w("-- mounted, and labelled with this client's options or adopted.")
        w("ghost relation post_ok (c : client) := ∃ x, tmp c x ∧ named (ceng c) x ∧ running x ∧ mounted x ∧ (lbl x = opt c ∨ adopted c)")
    if f["projects"]:
        w("-- rmi without -f succeeds only when no container uses the image.")
        w("ghost relation image_unused (e : Eng) := (∀ x, ¬ named e x) ∧ (∀ o, ¬ other e o)")
        w("ghost relation other_on (e : Eng) := ∃ o, other e o")
    w("")
    w("after_init {")
    for s in ["named E X := false", "lbl X := O1", "mounted X := false", "used X := false", "marker X := false",
              "markerEng := Podman", "pc C := Idle", "opt C := O1", "ceng C := Podman", "fresh C := false",
              "saved C X := false", "savedEng C := Podman", "tmp C X := false", "session C X := false",
              "lk C := false", "p1bad := false", "needless := false"] + (
              ["running X := false", "adopted C := false", "disturbed C := false", "p3bad := false"] if f["p3"] else []) + (
              ["other E O := false", "image E := false", "p11bad := false"] if f["projects"] else []):
        w(f"  {s}")
    w("}")
    w("")

    # start_or_resume, or ensure once an engine restart has stopped the
    # container: under the start lock the client ends its own session first.
    def start(act, is_fresh):
        w(f"action {act} (c : client) {{")
        w("  require pc c = Idle")
        if f["lock"]:
            w("  require lock_free")
        w("  session c X := false")
        if f["p3"]:
            w("  adopted c := false")
            w("  disturbed c := false")
        w("  lk c := true")
        w(f"  fresh c := {'true' if is_fresh else 'false'}")
        w("  pc c := Read")
        w("}")
        w("")

    start("start", False)
    start("start_fresh", True)
    for act, var, typ in [("set_opt", "opt", "Opt"), ("set_engine", "ceng", "Eng")]:
        w(f"action {act} (c : client) (v : {typ}) {{")
        w("  require pc c = Idle")
        w("  require ∀ x, ¬ session c x")
        w(f"  {var} c := v")
        w("}")
        w("")

    def fail(indent):
        return [f"{indent}pc c := Idle", f"{indent}lk c := false", f"{indent}fresh c := false"]

    w("action read (c : client) {")
    w("  require pc c = Read")
    w("  if fresh c then")
    w("    saved c X := false")
    w("  else")
    w("    saved c X := marker X")
    w("  savedEng c := markerEng")
    w("  pc c := Inspect")
    w("}")
    w("")

    # The decision. Every branch that would remove the container is guarded
    # by "no other session is open" when the guard is on.
    def rm_or_fail(indent, guarded):
        if guarded:
            return ([f"{indent}if others_in_session c then"] + fail(indent + "  ")
                    + [f"{indent}else", f"{indent}  pc c := Rm"])
        return [f"{indent}pc c := Rm"]

    w("action inspect (c : client) {")
    w("  require pc c = Inspect")
    if f["p3"]:
        w("  if others_in_session c then")
        w("    adopted c := true")
    w("  if fresh c then")
    L.extend(rm_or_fail("    ", f["fresh_guard"]))
    w("  else")
    w("    if marker_mine c then")
    w("      if label_ok c then")
    w(f"        pc c := {RESUME}")
    w("      else")
    if f["adopt"]:
        w("        if others_in_session c then")
        w(f"          pc c := {RESUME}")
        w("        else")
        w("          pc c := Rm")
    else:
        w("        pc c := Rm")
    w("    else")
    if f["engine_marker"]:
        w("      if marker_other c ∧ others_in_session c then")
        L.extend(fail("        "))
        w("      else")
        L.extend(rm_or_fail("        ", f["guard"]))
    else:
        L.extend(rm_or_fail("      ", f["guard"]))
    w("}")
    w("")

    if f["p3"]:
        w("-- podman start on the resumed container.")
        w("action boot_ok (c : client) {")
        w("  require pc c = Boot")
        w("  running X := running X ∨ saved c X")
        w("  disturbed c := false")
        w("  pc c := Resume")
        w("}")
        w("")
        w("action boot_fail (c : client) {")
        w("  require pc c = Boot")
        if f["start_checked"]:
            L.extend(fail("  "))
        else:
            w("  pc c := Resume  -- the error is ignored")
        w("}")
        w("")
    w("-- The mount check after start: mounted, really lost, or the exec failed.")
    if f["p3"]:
        w("-- An exec runs only in a running container.")
    w("action mount_ok (c : client) {")
    w("  require pc c = Resume")
    if f["p3"]:
        w("  require saved_running c")
    w("  require saved_mounted c")
    w("  pc c := Write")
    w("}")
    w("")
    w("-- A successful check found the mount lost: removing is P1's exception.")
    w("action mount_lost (c : client) {")
    w("  require pc c = Resume")
    if f["p3"]:
        w("  require saved_running c")
    w("  require saved_unmounted c")
    w("  named (ceng c) X := false")
    w("  pc c := Run")
    w("}")
    w("")
    if f["p3"]:
        w("-- On a running container a failed exec is an engine fault; on a stopped one it always fails.")
    w("action mount_exec_failed (c : client) {")
    w("  require pc c = Resume")
    if f["p3"]:
        w("  if saved_running c then")
        w("    disturbed c := true")
    w(f"  pc c := {'Write' if f['mount_exec'] else 'Rm'}")
    w("}")
    w("")
    w("action rm (c : client) {")
    w("  require pc c = Rm")
    w("  if held_by_other c then")
    w("    p1bad := true")
    w("  if ¬ fresh c ∧ sound_current c then")
    w("    needless := true")
    w("  named (ceng c) X := false")
    w("  pc c := Run")
    w("}")
    w("")
    w("action run_ok (c : client) (x : cid) {")
    w("  require pc c = Run")
    w("  require ¬ taken (ceng c)")
    w("  require ¬ used x")
    w("  named (ceng c) x := true")
    w("  used x := true")
    w("  lbl x := opt c")
    w("  mounted x := true")
    if f["p3"]:
        w("  running x := true")
        w("  disturbed c := false")
    if f["projects"]:
        w("  image (ceng c) := true  -- a cold start builds the image if it's missing")
    w("  pc c := Write")
    w("}")
    w("")
    w("action run_fail (c : client) {")
    w("  require pc c = Run")
    w("  require taken (ceng c)")
    L.extend(fail("  "))
    w("}")
    w("")
    w("action write (c : client) {")
    w("  require pc c = Write")
    w("  if taken (ceng c) then")
    w("    tmp c X := named (ceng c) X")
    w(f"    pc c := {'WFill' if f['atomic'] else 'WTrunc'}")
    w("  else")
    L.extend(fail("    "))
    w("}")
    w("")
    if not f["atomic"]:
        w("action wtrunc (c : client) {")
        w("  require pc c = WTrunc")
        w("  marker X := false")
        w("  pc c := WFill")
        w("}")
        w("")
    w("-- Write the marker, take the shared session lock, release the start lock.")
    w("action wfill (c : client) {")
    w("  require pc c = WFill")
    if f["p3"]:
        w("  if ¬ disturbed c ∧ ¬ post_ok c then")
        w("    p3bad := true")
    w("  marker X := tmp c X")
    w("  markerEng := ceng c")
    w("  session c X := tmp c X")
    w("  pc c := Idle")
    w("  lk c := false")
    w("  fresh c := false")
    w("}")
    w("")
    w("-- A client leaves (remove_if_unused): it ends its session and, under the")
    w("-- start lock, removes the container only if no other session is open.")
    w("action leave (c : client) {")
    w("  require pc c = Idle")
    if f["lock"]:
        w("  require lock_free")
    w("  session c X := false")
    if f["leave_guard"]:
        w("  if ¬ others_in_session c then")
        w("    if held_by_other c then")
        w("      p1bad := true")
        w("    named (ceng c) X := false")
    else:
        w("  if held_by_other c then")
        w("    p1bad := true")
        w("  named (ceng c) X := false")
    w("}")
    w("")
    w("action end_session (c : client) {")
    w("  require pc c = Idle")
    w("  session c X := false")
    w("}")
    w("")
    w("-- A client may crash anywhere (A13); the OS releases its locks.")
    w("action crash (c : client) {")
    w("  pc c := Idle")
    w("  session c X := false")
    w("  saved c X := false")
    w("  tmp c X := false")
    w("  lk c := false")
    w("  fresh c := false")
    w("}")
    w("")
    w("-- An engine restart can drop a container's /workspace mount.")
    w("action lose_mount (x : cid) {")
    w("  mounted x := false")
    if f["p3"]:
        w("  disturbed C := true")
    w("}")
    if f["p3"]:
        w("")
        w("-- An engine restart stops its containers.")
        w("action stop (x : cid) {")
        w("  running x := false")
        w("  disturbed C := true")
        w("}")
    w("")
    if f["projects"]:
        w("-- The other project starts and removes its own containers (by its own name).")
        w("action other_run (e : Eng) (o : oid) {")
        w("  image e := true")
        w("  other e o := true")
        w("}")
        w("")
        w("action other_rm (e : Eng) (o : oid) {")
        w("  other e o := false")
        w("}")
        w("")
        w("-- A hard remove, or a fresh start after its rm, removes the shared image.")
        w("-- (remove(hard) takes no lock, so any time.)")
        if f["rmi_plain"]:
            w("-- Without -f it fails, changing nothing, while any container uses the image.")
            w("action rmi (c : client) {")
            w("  require image_unused (ceng c)")
            w("  image (ceng c) := false")
        else:
            w("action rmi (c : client) {")
            w("  -- rmi -f: Podman first removes every container using the image; Docker only untags it.")
            w("  if ceng c = Podman then")
            w("    if other_on (ceng c) then")
            w("      p11bad := true")
            w("    other (ceng c) O := false")
            w("    named (ceng c) X := false")
            w("  image (ceng c) := false")
        w("}")
        w("")
    for p in props:
        w(PROPS[p])
    if invariants is True:
        for inv in INVARIANTS + (P3_INVARIANTS if f["p3"] else []):
            w(inv if f["p3"] else inv.replace("(pc C = Boot ∨ pc C = Resume)", "pc C = Resume").replace("pc C = Boot ∨ ", ""))
    w("")
    w("#gen_spec")
    w("")
    for expect, size in checks:
        w(f"-- expect: {expect}")
        w(f"#model_check {size} {{ }}")
        w("")
    if witness == "projects":
        w("-- Non-vacuity: both projects' containers on one engine, sharing the image, with a session open.")
        w("sat trace [projects_share_image] {")
        for a in ["other_run", "start", "read", "inspect", "rm", "run_ok", "write", "wfill"]:
            w(f"  {a}")
        w("  assert (∃ c x o, session c x ∧ named (ceng c) x ∧ other (ceng c) o ∧ image (ceng c))")
        w("}")
        w("")
        w("-- Non-vacuity: rmi does remove the image once no container uses it.")
        w("sat trace [rmi_removes_unused] {")
        for a in ["other_run", "other_rm", "rmi"]:
            w(f"  {a}")
        w("  assert (∀ e, ¬ image e)")
        w("}")
        w("")
    elif witness == "p3":
        w("-- Non-vacuity (P3): a stopped container is started again by a resume, undisturbed.")
        w("-- Its rebuild exceeds simp's recursion limit, so cvc5 is trusted here; a")
        w("-- witness only shows the model isn't vacuous, so no invariant rests on it.")
        w("set_option veil.smt.trust true in")
        w("sat trace [resume_restarts] {")
        for a in ["start", "read", "inspect", "rm", "run_ok", "write", "wfill",
                  "stop", "start", "read", "inspect", "boot_ok", "mount_ok", "write", "wfill"]:
            w(f"  {a}")
        w("  assert (∃ c x, session c x ∧ running x ∧ mounted x ∧ ¬ disturbed c)")
        w("}")
        w("")
    elif witness:
        w("-- Non-vacuity: two clients share a container in open sessions.")
        w("sat trace [two_sessions_share] {")
        for a in ["start", "read", "inspect", "rm", "run_ok", "write", "wfill",
                  "start", "read", "inspect", "mount_ok", "write", "wfill"]:
            w(f"  {a}")
        w("  assert (∃ c d x, c ≠ d ∧ session c x ∧ session d x)")
        w("}")
        w("")
        w("-- Non-vacuity: a client with another definition adopts an open session's container.")
        w("sat trace [adopts] {")
        for a in ["start", "read", "inspect", "rm", "run_ok", "write", "wfill",
                  "set_opt", "start", "read", "inspect", "mount_ok", "write", "wfill"]:
            w(f"  {a}")
        w("  assert (∃ c d x, c ≠ d ∧ opt c ≠ opt d ∧ session c x ∧ session d x)")
        w("}")
        w("")
    if invariants is not False:
        w("#check_invariants")
    w(f"end {name}")
    w("")
    return "\n".join(L)


# Model checking is for finding bugs fast in small instances; the
# guarantee for any number of clients is #check_invariants. Every bad trace
# found so far needs two clients and two containers. (3 clients and 4 ids ran
# over 20 minutes without finishing once mounts could be lost at any time.)
SMALL = "{ client := Fin 2, cid := Fin 2 }"
# P11 needs one client of this project; the other project is the environment.
PROJECTS = "{ client := Fin 1, cid := Fin 2, oid := Fin 1 }"
# P3's extra state at 2 clients runs out of 7 GB; 1 client, and invariants for any number.
ONE = "{ client := Fin 1, cid := Fin 2 }"

# One fix off each: must violate the property it protects.
MUTANTS = [
    ("NoLock", {"lock": False}, "P1", "A start lock shared only within one process: a removal check and the removal race another start."),
    ("ExecFailureIsLostMount", {"mount_exec": False}, "P1", "The mount check's failed exec counted as a lost mount."),
    ("FreshUnguarded", {"fresh_guard": False}, "P1", "fresh removes the container while another session is open."),
    ("NoAdopt", {"adopt": False}, "P1", "A client with another definition recreates the container under an open session."),
    ("LeaveUnguarded", {"leave_guard": False}, "P1", "A client leaving removes the container whatever other sessions are open (Syl's old exit)."),
    # The guard is what covers a torn marker and a marker without the engine:
    # without it, each breaks its property again.
    ("NoGuardTornMarker", {"guard": False, "atomic": False}, "P1", "No session guard on a stale marker, and a truncating marker write: a crash mid-write loses a session's container."),
    ("NoGuardNoEngineInMarker", {"guard": False, "engine_marker": False}, "P12", "No session guard on a stale marker, and no engine in the marker: two engines hold sessions at once."),
    ("StartUnchecked", {"p3": True, "start_checked": False}, "P3", "A resume ignores a failed podman start: the mount check can't run, and the start returns Ok with the container stopped (the code before the fix)."),
    ("RmiForce", {"projects": True, "rmi_plain": False}, "P11", "rmi -f on the shared image: on Podman it removes another project's containers (the code before the fix)."),
]

# Fixes the session guard makes optional for the properties: each must show
# no violation with that fix off. They stay in the design as hardening (the
# atomic write means A5 needn't hold; the engine in the marker lets the error
# name it), but no property depends on them.
OPTIONAL = [
    ("GuardCoversTornMarker", {"atomic": False}, "Without the atomic marker write, the session guard still keeps P1, P2, P4 and P12."),
    ("GuardCoversEngines", {"engine_marker": False}, "Without the engine in the marker, the session guard still keeps P1, P2, P4 and P12."),
]


def main():
    head = [
        "module", "public import Veil", "",
        "/-! GENERATED by scripts/gen_protocol_models.py; edit that, not this. -/", "",
        "-- The invariants' SMT proofs are rebuilt for Lean's kernel, so cvc5 isn't",
        "-- trusted for them (scripts/check-veil.sh fails on a trusted goal).",
        "set_option veil.smt.trust false", "",
    ]
    proto = module(
        "Protocol", FIXED, ["P1", "P2", "P4", "P12"],
        [("no violation", SMALL)],
        "The fixed lifecycle design (docs/spec.md section 5): every fix on.",
        invariants=True, witness=True,
    )
    optional = [module(n, dict(FIXED, **off), ["P1", "P2", "P4", "P12"], [("no violation", SMALL)], note) for n, off, note in OPTIONAL]
    # P11's only invariant is the property itself: no action of the fixed
    # design sets p11bad, so #check_invariants proves it for any size.
    projects = module(
        "ProtocolProjects", dict(FIXED, projects=True), ["P11"],
        [("no violation", PROJECTS)],
        "Two projects sharing the baked image (P11): every fix on.",
        invariants=[], witness="projects",
    )
    p3 = module(
        "ProtocolP3", dict(FIXED, p3=True), ["P1", "P2", "P3", "P4", "P12"],
        [("no violation", ONE)],
        "The fixed design with running containers, stops and the container start (P3): every fix on.",
        invariants=True, witness="p3",
    )
    (DIR / "Protocol.lean").write_text("\n".join(head) + proto + "\n".join(optional) + projects + p3)
    size = lambda off: PROJECTS if off.get("projects") else ONE if off.get("p3") else SMALL
    muts = [module(n, dict(FIXED, **off), [prop], [(f"violates {prop}", size(off))], note) for n, off, prop, note in MUTANTS]
    (DIR / "Mutants.lean").write_text("\n".join(head) + "\n".join(muts))
    print(f"wrote Protocol.lean and Mutants.lean ({len(MUTANTS)} mutants)")


if __name__ == "__main__":
    main()
