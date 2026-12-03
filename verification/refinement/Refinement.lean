import Refinement.Steps
/-! The axioms each refinement theorem rests on, printed at every build;
`scripts/verify-refinement.sh` fails on any beyond `propext`,
`Classical.choice` and `Quot.sound`. -/
#print axioms Refinement.inspect_is_decide
#print axioms Refinement.mount_check_is_after_resume
#print axioms Refinement.leave_is_leave_removes
