#!/bin/zsh
# Non-vacuity for the driver simulation (tests/sim.rs): each mutant puts
# back a driver bug the simulation is meant to catch, and the simulation
# must fail on it with the violation named. Runs in place on src/lib.rs and
# restores it on exit.
set -euo pipefail
ROOT=${0:A:h:h}
cd $ROOT
SRC=$ROOT/src/lib.rs
mkdir -p target
cp $SRC target/lib.rs.orig
trap 'cp $ROOT/target/lib.rs.orig $SRC' EXIT
# name | text | replacement | the violation it must cause
mutants=(
  'no start lock|let _start = self.start_lock()?;
        // This client|// This client|O1:'
  'the own session stays open at the probe|        self.close_session();

        let saved|
        let saved|O2:'
  'the probe is ignored|let others_in_session = self.others_in_session()?;|let others_in_session = { let _ = self.others_in_session()?; false };|P1:'
  'a stale marker reads as mine|Some((_, id)) if live.as_deref() == Some(id.as_str()) => Marker::Mine,|Some((_, _)) => Marker::Mine,|O8:'
  'a failed podman start is ignored|self.run_engine(&["start", &self.name])?;|let _ = self.run_engine(\&["start", \&self.name]);|O4:|P3:'
  'a failed mount check reads as lost|Ok(o) => urithiru_core::mount_check(o.status.code().unwrap_or(-1)),|Ok(o) => if o.status.success() { urithiru_core::MountCheck::Mounted } else { urithiru_core::MountCheck::Unmounted },|O8:|P1:'
  'leaving removes without probing|urithiru_core::leave_removes(self.others_in_session()?)|urithiru_core::leave_removes(false)|P1:'
  'the session opens before the marker is written|        write_marker_atomically(&self.profile.marker, self.engine(), &id)?;|        self.open_session()?;
        write_marker_atomically(\&self.profile.marker, self.engine(), \&id)?;|O4:'
)
for m in $mutants; do
  name=${m%%|*}; rest=${m#*|}; from=${rest%%|*}; rest=${rest#*|}; to=${rest%%|*}; want=${rest#*|}  # want: an -E pattern
  cp target/lib.rs.orig $SRC
  python3 -c 'import sys; p,f,t=sys.argv[1:]; s=open(p).read(); assert f in s, f; open(p,"w").write(s.replace(f,t.replace("\\&","&"),1))' $SRC "$from" "$to"
  if SIM_SEEDS=${SIM_SEEDS:-300} cargo test -q --test sim > target/sim-mutant.log 2>&1; then
    print -u2 "mutant survived: $name"; exit 1
  fi
  grep -q 'seeds failed' target/sim-mutant.log ||
    { print -u2 "mutant broke the build, not a check: $name; see target/sim-mutant.log"; exit 1; }
  grep -qE "$want" target/sim-mutant.log ||
    { print -u2 "mutant $name failed, but not with $want; see target/sim-mutant.log"; exit 1; }
  print "mutant killed: $name ($(grep -oE '[0-9]+ seeds failed' target/sim-mutant.log))"
done
