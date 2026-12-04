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

/-- The ASCII code of a nibble's lowercase hex digit. -/
def hexChar (n : Nat) : Nat := if n < 10 then 48 + n else 87 + n

/-! P6: naming. `name_for` in the driver is `<prefix>-` followed by
`hex10` of the first 5 bytes of SHA-256 of the path's bytes. -/

@[step]
theorem hex_digit_spec (n : Std.U8) (h : n.val < 16) :
    hex_digit n ⦃ r => r.val = hexChar n.val ⦄ := by
  unfold hex_digit hexChar
  split
  · step as ⟨r, hr⟩
    simp_all
  · step as ⟨i, hi⟩
    step as ⟨r, hr⟩
    simp_all
    split_ifs <;> omega

/-- P5: the legacy container is removed only when `inspect` succeeded and its
`/workspace` source is non-empty and is this project's path, byte for byte;
and then it is. -/
theorem legacy_removes_only_this_project (i : Bool) (s p : Slice Std.U8) :
    legacy_removes i s p ⦃ b => (b = true ↔ i = true ∧ s.length ≠ 0 ∧ s = p) ⦄ := by
  unfold legacy_removes
  cases i
  · simp
  · simp only [↓reduceIte]
    step as ⟨e, he⟩
    split
    · simp_all
    · apply WP.spec_mono (core.slice.cmp.PartialEqSlice.eq_homo_spec _ s p (by intro x y; simp))
      intro b hb
      simp_all
@[step]
theorem hi_nibble (b : Std.U8) : b >>> 4#i32 ⦃ r => r.val = b.val / 16 ⦄ := by
  step as ⟨r, hr, _⟩
  simp [hr, Nat.shiftRight_eq_div_pow]

@[step]
theorem lo_nibble (b : Std.U8) : lift (b &&& 15#u8) ⦃ r => r.val = b.val % 16 ⦄ := by
  simp only [lift, WP.spec_ok, UScalar.val_and]
  exact Nat.and_two_pow_sub_one_eq_mod b.val 4

/-- `hex10` never panics, and gives each byte's two nibbles as hex digits. -/
theorem hex10_spec (d : Array Std.U8 5#usize) :
    hex10 d ⦃ r => r.val.map (·.val) = d.val.flatMap (fun b => [hexChar (b.val / 16), hexChar (b.val % 16)]) ⦄ := by
  have hl := d.property
  unfold hex10
  step*
  have hd : d.val = [i, i5, i10, i15, i20] := by
    apply List.ext_getElem
    · simp [hl]
    · intro n h1 h2
      have : n < 5 := by simpa [hl] using h1
      rcases n with _ | _ | _ | _ | _ | n
      all_goals first | omega | simp_all
  rw [hd]
  clear i_post i5_post i10_post i15_post i20_post hd hl
  simp_all [Array.make]

theorem hexChar_injective {m n : Nat} (hm : m < 16) (hn : n < 16) (h : hexChar m = hexChar n) : m = n := by
  unfold hexChar at h
  split_ifs at h <;> omega

theorem flatMap_two_injective {α β} (f : α → List β) (hf : ∀ a, (f a).length = 2)
    (inj : ∀ a b, f a = f b → a = b) : ∀ l1 l2 : List α, l1.flatMap f = l2.flatMap f → l1 = l2 := by
  intro l1
  induction l1 with
  | nil =>
    intro l2 h
    cases l2 with
    | nil => rfl
    | cons b u =>
      have := congrArg List.length h
      simp [hf] at this
  | cons a t ih =>
    intro l2 h
    cases l2 with
    | nil =>
      have := congrArg List.length h
      simp [hf] at this
    | cons b u =>
      simp only [List.flatMap_cons] at h
      have ⟨hab, htu⟩ := List.append_inj h (by simp [hf])
      rw [inj a b hab, ih u htu]

/-- P6: the hash part of a name is lowercase hex: every byte is `0`–`9` or
`a`–`f`. -/
theorem hex10_is_hex (d : Array Std.U8 5#usize) :
    hex10 d ⦃ r => ∀ c ∈ r.val, (48 ≤ c.val ∧ c.val ≤ 57) ∨ (97 ≤ c.val ∧ c.val ≤ 102) ⦄ := by
  apply WP.spec_mono (hex10_spec d)
  intro r hr c hc
  have : c.val ∈ r.val.map (·.val) := List.mem_map_of_mem hc
  rw [hr] at this
  simp only [List.mem_flatMap, List.mem_cons, List.not_mem_nil, or_false] at this
  obtain ⟨b, _, hb⟩ := this
  have : b.val < 256 := by scalar_tac
  rcases hb with hb | hb <;> rw [hb] <;> unfold hexChar <;> split_ifs <;> omega

/-- P6: different digests give different names: `hex10` is injective, so
projects whose path hashes differ in their first 5 bytes (A7) get
different container names. -/
theorem hex10_injective (d1 d2 : Array Std.U8 5#usize) (r : Array Std.U8 10#usize)
    (h1 : hex10 d1 = ok r) (h2 : hex10 d2 = ok r) : d1 = d2 := by
  have s1 := hex10_spec d1
  have s2 := hex10_spec d2
  rw [h1] at s1
  rw [h2] at s2
  simp only [WP.spec_ok] at s1 s2
  apply Aeneas.Std.Array.ext
  apply flatMap_two_injective (fun b : Std.U8 => [hexChar (b.val / 16), hexChar (b.val % 16)]) (by simp)
  · intro a b hab
    simp only [List.cons.injEq, and_true] at hab
    have ha : a.val < 256 := by scalar_tac
    have hb : b.val < 256 := by scalar_tac
    have hi := hexChar_injective (by omega) (by omega) hab.1
    have hl := hexChar_injective (by omega) (by omega) hab.2
    apply UScalar.eq_of_val_eq
    omega
  · rw [← s1, ← s2]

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
#print axioms legacy_removes_only_this_project
#print axioms hex10_spec
#print axioms hex10_is_hex
#print axioms hex10_injective

end Core
