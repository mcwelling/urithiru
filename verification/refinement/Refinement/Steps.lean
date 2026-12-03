import Core.Generated
import Model.Protocol
/-! Refinement: the code's decisions are the model's steps.

`Core.Generated` is urithiru-core as Charon and Aeneas extracted it (checked
against the Rust by `scripts/extract-lean.sh`); `Model.Protocol` is the Veil
model whose invariants give P1, P2, P4 and P12 for any number of clients.
Until now the two were connected by review. Each theorem here says that one
of the model's decision steps, as Veil defines its transition, is exactly
what the extracted code decides:

- `inspect_is_decide`: the model's `inspect` step from state `s` is the step
  the driver takes on `Core.decide (observe s c)`, and nothing else.
- `mount_check_is_after_resume`: each of the model's three mount-check steps
  is the driver's step on `Core.after_resume` of that check's result.
- `leave_is_leave_removes`: the model's `leave` step is the driver's step on
  `Core.leave_removes`.

Each is an `↔`, so the code takes no step the model lacks, and the model
takes no decision step the code doesn't. The model's states are Veil's
abstract (functional) representation, the one its invariants are proved for.

What stays review: `observe`, which mirrors how `start_or_resume_locked`
(src/lib.rs) builds the `Observation` from its I/O, and the driver's
sequence of the model's other steps (read, rm, run, write) under the locks. -/
set_option pp.proofs false
open Protocol Classical

variable {client cid PC Opt Eng : Type} [DecidableEq client] [Inhabited client] [DecidableEq cid] [Inhabited cid]
  [DecidableEq PC] [Inhabited PC] [PC_EnumClass PC] [DecidableEq Opt] [Inhabited Opt] [Opt_EnumClass Opt]
  [DecidableEq Eng] [Inhabited Eng] [Eng_EnumClass Eng]

/-- The model's states, in the representation its invariants are proved for. -/
abbrev AState (client cid PC Opt Eng : Type) := Protocol.State (Protocol.FieldAbstractType client cid PC Opt Eng)

namespace Refinement

/-- `f` with `c` set to `v`, in the form Veil's updates take. -/
def set1 {α β : Type} [DecidableEq α] (f : α → β) (c : α) (v : β) : α → β :=
  fun x => if (decide (c = x) && true) = true then v else f x

theorem set1_eq_update {α β : Type} [DecidableEq α] (f : α → β) (c : α) (v : β) :
    set1 f c v = Function.update f c v := by
  funext x
  by_cases h : c = x
  · subst h; simp [set1]
  · simp [set1, Function.update, h, Ne.symm h]

/-- What client `c`'s start observes, as `start_or_resume_locked` computes
it: the marker it read (none if `fresh`) compared with the live container on
its engine, the live container's label, and whether another session is open.
In the model, `saved` and `savedEng` are the marker `c` read and `named` the
engine's containers. -/
noncomputable def observe (s : AState client cid PC Opt Eng) (c : client) : Core.Observation :=
  let others := ∃ d x, d ≠ c ∧ s.session d x = true
  let mine := s.savedEng c = s.ceng c ∧ ∃ x, s.saved c x = true ∧ s.named (s.ceng c) x = true
  let other := s.savedEng c ≠ s.ceng c ∧ ∃ x, s.saved c x = true
  let labelOk := ∃ x, s.saved c x = true ∧ s.named (s.ceng c) x = true ∧ s.lbl x = s.opt c
  { fresh := s.fresh c
    marker := if s.fresh c then .Absent else if mine then .Mine else if other then .OtherEngine
      else if ∃ x, s.saved c x = true then .Stale else .Absent
    label_ok := decide (mine ∧ labelOk)
    others_in_session := decide others }

/-- The driver's step on a decision: resume or adopt go on to the mount
check, recreate to removing the container, and a refusal ends the start,
releasing the start lock. -/
def drive (s : AState client cid PC Opt Eng) (c : client) : Core.Decision → AState client cid PC Opt Eng
  | .Resume | .Adopt => { s with pc := set1 s.pc c PC_EnumClass.Resume }
  | .Recreate => { s with pc := set1 s.pc c PC_EnumClass.Rm }
  | .RefuseFresh | .RefuseOtherEngine | .RefuseBusy =>
    { s with pc := set1 s.pc c PC_EnumClass.Idle, fresh := set1 s.fresh c false, lk := set1 s.lk c false }

theorem exists_ok {o : Core.Observation} {d₀ : Core.Decision} (h : Core.decide o = .ok d₀) (P : Core.Decision → Prop) :
    (∃ d, Core.decide o = .ok d ∧ P d) ↔ P d₀ := by
  simp [h]

/-- The model's `inspect` step is the extracted `decide`, driven. -/
theorem inspect_is_decide (c : client) (r : Theory client cid PC Opt Eng) (s s' : AState client cid PC Opt Eng) :
    Protocol.inspect.ext.tr (Theory client cid PC Opt Eng) (AState client cid PC Opt Eng) client cid PC Opt Eng
      (FieldAbstractType client cid PC Opt Eng) c r s s' ↔
    s.pc c = PC_EnumClass.Inspect ∧ ∃ d, Core.decide (observe s c) = .ok d ∧ s' = drive s c d := by
  unfold Protocol.inspect.ext.tr
  simp only [getFrom, setIn, Veil.FieldRepresentation.get, Veil.FieldRepresentation.setSingle, Veil.CanonicalField.set,
    Veil.FieldUpdatePat.match, id, Veil.IteratedArrow.curry, Veil.IteratedArrow.uncurry, Veil.IteratedProd.patCmp,
    Option.elim, others_in_session, marker_mine, marker_other, label_ok]
  refine and_congr_right fun _ => ?_
  split_ifs
  all_goals first
    | (have hd : Core.decide (observe s c) = .ok .Resume := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)
    | (have hd : Core.decide (observe s c) = .ok .Adopt := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)
    | (have hd : Core.decide (observe s c) = .ok .Recreate := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)
    | (have hd : Core.decide (observe s c) = .ok .RefuseFresh := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)
    | (have hd : Core.decide (observe s c) = .ok .RefuseOtherEngine := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)
    | (have hd : Core.decide (observe s c) = .ok .RefuseBusy := by
         simp only [observe, Core.decide]; split_ifs <;> (try dsimp only) <;> grind
       rw [exists_ok hd]; exact eq_comm)

/-- `f` with every entry under `k` set to `v`, in the form Veil's updates take. -/
def set2 {α β γ : Type} [DecidableEq α] (f : α → β → γ) (k : α) (v : γ) : α → β → γ :=
  fun x y => if (decide (k = x) && (true && true)) = true then v else f x y

/-- What the mount check's result says about the state: a check that ran
reports the saved container's mount as it is (section 4). -/
def mountSaw (s : AState client cid PC Opt Eng) (c : client) : Core.MountCheck → Prop
  | .Mounted => ∃ x, s.saved c x = true ∧ s.mounted x = true
  | .Unmounted => ∃ x, s.saved c x = true ∧ s.named (s.ceng c) x = true ∧ ¬s.mounted x = true
  | .ExecFailed => True

/-- The driver's step on the mount check's outcome: keep the container and
go on to writing the marker, or remove it and cold-start (P1's exception). -/
def driveMount (s : AState client cid PC Opt Eng) (c : client) : Core.AfterResume → AState client cid PC Opt Eng
  | .Keep | .KeepUnchecked => { s with pc := set1 s.pc c PC_EnumClass.Write }
  | .Recreate => { s with named := set2 s.named (s.ceng c) false, pc := set1 s.pc c PC_EnumClass.Run }

theorem exists_ok' {α : Type} {x : Aeneas.Std.Result α} {a₀ : α} (h : x = .ok a₀) (P : α → Prop) :
    (∃ a, x = .ok a ∧ P a) ↔ P a₀ := by
  simp [h]

/-- The model's mount-check steps (`mount_ok`, `mount_lost`,
`mount_exec_failed`) are the extracted `after_resume`, driven, given the
check reported what the state holds (`mountSaw`). -/
theorem mount_check_is_after_resume (c : client) (r : Theory client cid PC Opt Eng) (s s' : AState client cid PC Opt Eng)
    (m : Core.MountCheck) :
    (match m with
      | .Mounted => Protocol.mount_ok.ext.tr (Theory client cid PC Opt Eng) (AState client cid PC Opt Eng) client cid
          PC Opt Eng (FieldAbstractType client cid PC Opt Eng) c r s s'
      | .Unmounted => Protocol.mount_lost.ext.tr (Theory client cid PC Opt Eng) (AState client cid PC Opt Eng) client
          cid PC Opt Eng (FieldAbstractType client cid PC Opt Eng) c r s s'
      | .ExecFailed => Protocol.mount_exec_failed.ext.tr (Theory client cid PC Opt Eng) (AState client cid PC Opt Eng)
          client cid PC Opt Eng (FieldAbstractType client cid PC Opt Eng) c r s s') ↔
    s.pc c = PC_EnumClass.Resume ∧ mountSaw s c m ∧
      ∃ a, Core.after_resume m = .ok a ∧ s' = driveMount s c a := by
  cases m <;>
  · unfold Protocol.mount_ok.ext.tr Protocol.mount_lost.ext.tr Protocol.mount_exec_failed.ext.tr
    simp only [getFrom, setIn, Veil.FieldRepresentation.get, Veil.FieldRepresentation.setSingle,
      Veil.CanonicalField.set, Veil.FieldUpdatePat.match, id, Veil.IteratedArrow.curry, Veil.IteratedArrow.uncurry,
      Veil.IteratedProd.patCmp, Option.elim, saved_mounted, saved_unmounted]
    first
      | (rw [exists_ok' (a₀ := .Keep) (by simp [Core.after_resume])]
         simp only [mountSaw]; exact and_congr_right fun _ => and_congr_right fun _ => eq_comm)
      | (rw [exists_ok' (a₀ := .Recreate) (by simp [Core.after_resume])]
         simp only [mountSaw]; exact and_congr_right fun _ => and_congr_right fun _ => eq_comm)
      | (rw [exists_ok' (a₀ := .KeepUnchecked) (by simp [Core.after_resume])]
         simp only [mountSaw, true_and]; exact and_congr_right fun _ => eq_comm)

/-- The driver's step on `leave_removes`: end this client's session and, if
it said so, remove the container. -/
def driveLeave (s : AState client cid PC Opt Eng) (c : client) : Bool → AState client cid PC Opt Eng
  | true => { s with named := set2 s.named (s.ceng c) false, session := set2 s.session c false }
  | false => { s with session := set2 s.session c false }

/-- The model's `leave` step is the extracted `leave_removes`, driven. -/
theorem leave_is_leave_removes (c : client) (r : Theory client cid PC Opt Eng) (s s' : AState client cid PC Opt Eng) :
    Protocol.leave.ext.tr (Theory client cid PC Opt Eng) (AState client cid PC Opt Eng) client cid PC Opt Eng
      (FieldAbstractType client cid PC Opt Eng) c r s s' ↔
    s.pc c = PC_EnumClass.Idle ∧ (∀ d, ¬s.lk d = true) ∧
      ∃ b, Core.leave_removes (decide (∃ d x, d ≠ c ∧ s.session d x = true)) = .ok b ∧ s' = driveLeave s c b := by
  unfold Protocol.leave.ext.tr
  simp only [getFrom, setIn, Veil.FieldRepresentation.get, Veil.FieldRepresentation.setSingle, Veil.CanonicalField.set,
    Veil.FieldUpdatePat.match, id, Veil.IteratedArrow.curry, Veil.IteratedArrow.uncurry, Veil.IteratedProd.patCmp,
    Option.elim, others_in_session, held_by_other, lock_free]
  refine and_congr_right fun _ => and_congr_right fun _ => ?_
  split_ifs
  -- The ghost branch (`held_by_other` with no other session) can't happen.
  all_goals first
    | (exfalso; grind)
    | (have hb : Core.leave_removes (decide (∃ d x, d ≠ c ∧ s.session d x = true)) = .ok true := by
         simp only [Core.leave_removes]; simp_all; all_goals grind
       rw [exists_ok' hb]; exact eq_comm)
    | (have hb : Core.leave_removes (decide (∃ d x, d ≠ c ∧ s.session d x = true)) = .ok false := by
         simp only [Core.leave_removes]; simp_all; all_goals grind
       rw [exists_ok' hb]; exact eq_comm)

end Refinement
