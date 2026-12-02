module
public import Core.Generated
/-! Proofs about `urithiru-core`, as Charon and Aeneas extracted it
(`Core/Generated.lean`, checked against the Rust by `scripts/extract-lean.sh`).

Every theorem is an Aeneas triple `f x ⦃ r => P r ⦄`: `f x` returns `ok r`
(no panic, overflow or divergence) and `P r` holds. Each cites the spec
property (docs/spec.md) it carries from the Veil model
(`verification/veil/Model/Protocol.lean`) into the code: `decide` is the
model's `inspect` step, `after_resume` and `mount_check` its mount check. -/
open Aeneas Aeneas.Std Result
namespace Core

/-- P1's guard, in the code: whatever the marker says and whatever the
label, a start never decides to remove the container while another session
is open. The model showed this guard is the essential fix. -/
theorem decide_never_removes_under_a_session (o : Observation) (h : o.others_in_session = true) :
    decide o ⦃ d => d ≠ Decision.Recreate ⦄ := by
  obtain ⟨fresh, marker, label_ok, others⟩ := o
  simp only at h
  subst h
  cases fresh <;> cases marker <;> cases label_ok <;> simp [decide]

/-- P4: a start that isn't fresh resumes a container the marker names, on
this engine, whose definition matches. -/
theorem decide_resumes_a_sound_container (o : Observation)
    (hf : o.fresh = false) (hm : o.marker = Marker.Mine) (hl : o.label_ok = true) :
    decide o ⦃ d => d = Decision.Resume ⦄ := by
  obtain ⟨fresh, marker, label_ok, others⟩ := o
  simp only at hf hm hl
  subst hf hm hl
  simp [decide]

/-- P12: a project whose container is on the other engine and in use is
refused, not taken over. -/
theorem decide_refuses_the_other_engine_in_use (o : Observation)
    (hf : o.fresh = false) (hm : o.marker = Marker.OtherEngine) (hs : o.others_in_session = true) :
    decide o ⦃ d => d = Decision.RefuseOtherEngine ⦄ := by
  obtain ⟨fresh, marker, label_ok, others⟩ := o
  simp only at hf hm hs
  subst hf hm hs
  simp [decide]

/-- P1: fresh is refused while another session is open. -/
theorem decide_refuses_fresh_under_a_session (o : Observation)
    (hf : o.fresh = true) (hs : o.others_in_session = true) :
    decide o ⦃ d => d = Decision.RefuseFresh ⦄ := by
  obtain ⟨fresh, marker, label_ok, others⟩ := o
  simp only at hf hs
  subst hf hs
  simp [decide]

/-- P1, for a client leaving: it removes the container only when no other
session is open. -/
theorem leave_removes_only_unused (others : Bool) :
    leave_removes others ⦃ b => (b = true ↔ others = false) ⦄ := by
  cases others <;> simp [leave_removes]

/-- `removes` names exactly the decision that removes the container. -/
theorem removes_spec (d : Decision) :
    removes d ⦃ b => (b = true ↔ d = Decision.Recreate) ⦄ := by
  cases d <;> simp [removes]

/-- P1's one exception, and nothing else: after a resume, only a mount check
that ran and found the mount lost recreates the container. A check that
didn't run keeps it. -/
theorem after_resume_recreates_only_on_a_lost_mount (m : MountCheck) :
    after_resume m ⦃ r => (r = AfterResume.Recreate ↔ m = MountCheck.Unmounted) ⦄ := by
  cases m <;> simp [after_resume]

/-- `mountpoint -q`'s exit codes: 0 is mounted, 32 (and only 32) is not a
mountpoint; every other code is a check that didn't run. -/
theorem mount_check_spec (c : Std.I32) :
    mount_check c ⦃ m => (m = MountCheck.Mounted ↔ c = 0#i32) ∧ (m = MountCheck.Unmounted ↔ c = 32#i32) ⦄ := by
  unfold mount_check
  split
  · rename_i h
    simp [h]
  · split
    · rename_i h0 h32
      simp [h32]
    · rename_i h0 h32
      simp [h0, h32]

/-- P10: a command reports the kills counted while it ran and since the
client's latest start: the count at its end less the later of the count at
its start and at the client's start, never below 0. The subtraction can't
underflow. -/
theorem oom_kills_during_counts_only_while_running (s e b : Std.U64) :
    oom_kills_during (some s) (some e) (some b) ⦃ r => r.val = e.val - max s.val b.val ⦄ := by
  unfold oom_kills_during
  dsimp only
  split_ifs with hsb <;> simp only [bind_tc_ok, bind_ok] <;> split_ifs with hef
  · progress as ⟨r, hr⟩
    scalar_tac
  · simp only [WP.spec_ok]
    scalar_tac
  · progress as ⟨r, hr⟩
    scalar_tac
  · simp only [WP.spec_ok]
    scalar_tac

/-- P10: a count that couldn't be read reports nothing. -/
theorem oom_kills_during_unknown_is_zero (s e b : Option Std.U64) (h : s = none ∨ e = none ∨ b = none) :
    oom_kills_during s e b ⦃ r => r = 0#u64 ⦄ := by
  rcases h with h | h | h <;> subst h <;> unfold oom_kills_during
  · simp
  · cases s <;> simp
  · cases s <;> cases e <;> simp

/-! The axioms each theorem rests on, printed at every build;
`scripts/verify-aeneas.sh` fails on any beyond `propext`, `Classical.choice`
and `Quot.sound`. -/
#print axioms decide_never_removes_under_a_session
#print axioms decide_resumes_a_sound_container
#print axioms decide_refuses_the_other_engine_in_use
#print axioms decide_refuses_fresh_under_a_session
#print axioms removes_spec
#print axioms after_resume_recreates_only_on_a_lost_mount
#print axioms mount_check_spec
#print axioms leave_removes_only_unused
#print axioms oom_kills_during_counts_only_while_running
#print axioms oom_kills_during_unknown_is_zero

end Core
