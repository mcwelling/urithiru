#!/usr/bin/env python3
"""Generate verification/veil/Model/Current.lean: Veil models of Urithiru's
container lifecycle as it is at 2d881db (spec section 3), one module per
variant, so each violation found is pinned to one cause.

Each variant module checks ONE safety property, because a model check stops at
the first violation and reports only the properties broken in that state.

Run from anywhere; rewrites the .lean file. scripts/check-veil.sh runs the
build and the expect gate.
"""
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "verification/veil/Model/Current.lean"

# Flags:
#   lock     -- True: one lock across the whole start, shared by every process
#               (the per-value mutex today excludes nothing across processes).
#   torn     -- True: the marker write truncates, then fills (std::fs::write).
#   spurious -- True: the mount check may fail when the exec fails, which the
#               code treats as a lost mount (rm + cold start).
#   fresh    -- True: clients may start with fresh = true.
#   options  -- True: clients may hold different options.
#   engines  -- True: clients may be on Podman or Docker; one marker for both.
CURRENT = dict(lock=False, torn=True, spurious=True, fresh=True, options=True, engines=True)
BASE_FIXED = dict(lock=True, torn=False, spurious=False, fresh=False, options=False, engines=False)

# (module name, flags, property, expectation, note)
VARIANTS = [
    ("CurrentP1", CURRENT, "P1", "violates P1", "The code as it is."),
    ("CurrentP2", CURRENT, "P2", "violates P2", "The code as it is."),
    ("CurrentP12", CURRENT, "P12", "violates P12", "The code as it is."),
    ("NoLockP1", dict(BASE_FIXED, lock=False), "P1", "violates P1",
     "Only the missing cross-process lock: atomic marker, checked mount, one engine, same options."),
    ("NoLockP2", dict(BASE_FIXED, lock=False), "P2", "violates P2",
     "Only the missing cross-process lock."),
    ("TornUnderLockP1", dict(BASE_FIXED, torn=True), "P1", "violates P1",
     "The lock does not make a torn write harmless: a client that crashes between the truncate and "
     "the fill leaves the marker empty for good, and the next start removes a container a session holds. "
     "(The first draft of this file expected no violation; the model corrected it.)"),
    ("SpuriousMountP1", dict(BASE_FIXED, spurious=True), "P1", "violates P1",
     "Only the mount check that treats a failed exec as a lost mount."),
    ("FreshP1", dict(BASE_FIXED, fresh=True), "P1", "violates P1",
     "Only fresh = true removing a container another session holds."),
    ("OptionsP1", dict(BASE_FIXED, options=True), "P1", "violates P1",
     "Only clients with different options (the withdrawn A4)."),
    ("EnginesP12", dict(BASE_FIXED, engines=True), "P12", "violates P12",
     "Only two engines sharing one marker."),
    ("LockedP1", BASE_FIXED, "P1", "no violation",
     "Lock across start, atomic marker, checked mount, no fresh, one engine, same options."),
    ("LockedP2", BASE_FIXED, "P2", "no violation", "As LockedP1."),
]

PROPS = {
    "P1": "safety [P1] ¬ p1bad",
    "P2": "safety [P2] session C X ∧ session D Y ∧ ceng C = ceng D → X = Y",
    "P12": "safety [P12] (∃ x, session C x) ∧ (∃ y, session D y) → ceng C = ceng D",
}


def module(name, f, prop, expect, note):
    L = []
    w = L.append
    w(f"/-! {note} -/")
    w(f"veil module {name}")
    w("type client")
    w("type cid")
    w("enum PC = {Idle, Read, Inspect, Resume, Rm, Run, WInspect, WTrunc, WFill}")
    w("enum Opt = {O1, O2}")
    w("enum Eng = {Podman, Docker}")
    w("")
    w("-- engine state, per engine: the container holding the name, and its label")
    w("relation named : Eng → cid → Bool")
    w("function lbl : cid → Opt")
    w("relation used : cid → Bool          -- ids ever allocated (A3: never reused)")
    w("relation marker : cid → Bool        -- the host marker file, shared by both engines")
    w("-- per client")
    w("function pc : client → PC")
    w("function opt : client → Opt")
    w("function ceng : client → Eng")
    w("relation fresh : client → Bool")
    w("relation saved : client → cid → Bool")
    w("relation tmp : client → cid → Bool")
    w("relation session : client → cid → Bool")
    w("relation lk : client → Bool         -- holds the cross-process start lock")
    w("individual p1bad : Bool             -- ghost: a session's container was lost to another client")
    w("")
    w("#gen_state")
    w("")
    w("ghost relation resumable (c : client) := ∃ x, saved c x ∧ named (ceng c) x ∧ lbl x = opt c")
    w("ghost relation taken (e : Eng) := ∃ x, named e x")
    w("ghost relation held_by_other (c : client) := ∃ d x, d ≠ c ∧ session d x ∧ named (ceng c) x")
    w("ghost relation lock_free := ∀ d, ¬ lk d")
    w("")
    w("after_init {")
    for s in ["named E X := false", "lbl X := O1", "used X := false", "marker X := false",
              "pc C := Idle", "opt C := O1", "ceng C := Podman", "fresh C := false",
              "saved C X := false", "tmp C X := false", "session C X := false",
              "lk C := false", "p1bad := false"]:
        w(f"  {s}")
    w("}")
    w("")

    def start(act, is_fresh):
        w(f"action {act} (c : client) {{")
        w("  require pc c = Idle")
        w("  require ∀ x, ¬ session c x")
        if f["lock"]:
            w("  require lock_free")
            w("  lk c := true")
        w(f"  fresh c := {'true' if is_fresh else 'false'}")
        w("  pc c := Read")
        w("}")
        w("")

    start("start", False)
    if f["fresh"]:
        start("start_fresh", True)
    if f["options"]:
        w("action set_opt (c : client) (o : Opt) {")
        w("  require pc c = Idle")
        w("  require ∀ x, ¬ session c x")
        w("  opt c := o")
        w("}")
        w("")
    if f["engines"]:
        w("action set_engine (c : client) (e : Eng) {")
        w("  require pc c = Idle")
        w("  require ∀ x, ¬ session c x")
        w("  ceng c := e")
        w("}")
        w("")

    w("-- step 1: saved <- fresh ? none : read(marker)")
    w("action read (c : client) {")
    w("  require pc c = Read")
    w("  if fresh c then")
    w("    saved c X := false")
    w("  else")
    w("    saved c X := marker X")
    w("  pc c := Inspect")
    w("}")
    w("")
    w("-- steps 2-3: resume when the marker names the live container and its label matches")
    w("action inspect (c : client) {")
    w("  require pc c = Inspect")
    w("  if resumable c then")
    w("    pc c := Resume")
    w("  else")
    w("    pc c := Rm")
    w("}")
    w("")
    w("-- step 4.3: the mount check after start")
    w("action mount_ok (c : client) {")
    w("  require pc c = Resume")
    w("  pc c := WInspect")
    w("}")
    w("")
    if f["spurious"]:
        w("-- the check's exec failed: treated as a lost mount")
        w("action mount_exec_failed (c : client) {")
        w("  require pc c = Resume")
        w("  pc c := Rm")
        w("}")
        w("")
    w("-- step 5.2 / 4.3: rm -f name, on this client's engine")
    w("action rm (c : client) {")
    w("  require pc c = Rm")
    w("  if held_by_other c then")
    w("    p1bad := true")
    w("  named (ceng c) X := false")
    w("  pc c := Run")
    w("}")
    w("")
    w("-- cold start: run --name (A1: fails if the name is taken); setup follows")
    w("action run_ok (c : client) (x : cid) {")
    w("  require pc c = Run")
    w("  require ¬ taken (ceng c)")
    w("  require ¬ used x")
    w("  named (ceng c) x := true")
    w("  used x := true")
    w("  lbl x := opt c")
    w("  pc c := WInspect")
    w("}")
    w("")
    w("action run_fail (c : client) {")
    w("  require pc c = Run")
    w("  require taken (ceng c)")
    w("  pc c := Idle")
    w("  lk c := false")
    w("}")
    w("")
    w("-- step 7: write(marker, inspect(name).id)")
    w("action winspect (c : client) {")
    w("  require pc c = WInspect")
    w("  if taken (ceng c) then")
    w("    tmp c X := named (ceng c) X")
    w(f"    pc c := {'WTrunc' if f['torn'] else 'WFill'}")
    w("  else")
    w("    pc c := Idle")
    w("    lk c := false")
    w("}")
    w("")
    if f["torn"]:
        w("-- std::fs::write truncates first: a reader now sees an empty marker")
        w("action wtrunc (c : client) {")
        w("  require pc c = WTrunc")
        w("  marker X := false")
        w("  pc c := WFill")
        w("}")
        w("")
    w("action wfill (c : client) {")
    w("  require pc c = WFill")
    w("  marker X := tmp c X")
    w("  session c X := tmp c X")
    w("  pc c := Idle")
    w("  lk c := false")
    w("}")
    w("")
    w("action end_session (c : client) {")
    w("  require pc c = Idle")
    w("  session c X := false")
    w("}")
    w("")
    w("-- A13: a client may crash anywhere; the OS releases its lock")
    w("action crash (c : client) {")
    w("  pc c := Idle")
    w("  session c X := false")
    w("  saved c X := false")
    w("  tmp c X := false")
    w("  lk c := false")
    w("}")
    w("")
    w(PROPS[prop])
    w("")
    w("#gen_spec")
    w("")
    w(f"-- expect: {expect}")
    w("#model_check { client := Fin 2, cid := Fin 3 } { }")
    if expect == "no violation":
        w("")
        w(f"-- expect: {expect}")
        w("#model_check { client := Fin 3, cid := Fin 4 } { }")
        w("")
        w("-- Non-vacuity: two clients share one container in open sessions.")
        w("sat trace [two_sessions_share] {")
        w("  start")
        w("  read")
        w("  inspect")
        w("  rm")
        w("  run_ok")
        w("  winspect")
        w("  wfill")
        w("  start")
        w("  read")
        w("  inspect")
        w("  mount_ok")
        w("  winspect")
        w("  wfill")
        w("  assert (∃ c d x, c ≠ d ∧ session c x ∧ session d x)")
        w("}")
    w(f"end {name}")
    w("")
    return "\n".join(L)


def main():
    head = [
        "module",
        "public import Veil",
        "",
        "/-! GENERATED by scripts/gen_lifecycle_models.py; edit that, not this.",
        "",
        "Models of Urithiru's lifecycle as it is at 2d881db (docs/spec.md section 3).",
        "Each module turns one cause on or off and checks one property, so every",
        "violation is pinned to its cause. These are findings about the current code,",
        "not the fixed design; that goes in Model/Protocol.lean in phase 3. -/",
        "",
    ]
    body = [module(*v) for v in VARIANTS]
    OUT.write_text("\n".join(head) + "\n".join(body))
    print(f"wrote {OUT} ({len(VARIANTS)} modules)")


if __name__ == "__main__":
    main()
