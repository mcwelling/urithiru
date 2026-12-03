//! Urithiru's lifecycle decisions, as pure functions: no I/O, no async, no
//! traits. Charon and Aeneas extract this crate to Lean
//! (`verification/aeneas/Core/Generated.lean`), where `Core/Proofs.lean`
//! proves what the spec needs of it. It is the `inspect` and mount-check
//! steps of the Veil model (`verification/veil/Model/Protocol.lean`), whose
//! invariants were proved for any number of clients.
//!
//! The rules Aeneas needs: `Copy` data and enums, no `==` on `Option`, no
//! traits, derives behind `cfg_attr(not(charon), ...)`.
#![forbid(unsafe_code)]

/// What the marker file says, compared with the container on this client's
/// engine.
#[cfg_attr(not(charon), derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum Marker {
    /// No marker (or `fresh`, which ignores it).
    Absent,
    /// It names this engine and the live container.
    Mine,
    /// It names the other engine.
    OtherEngine,
    /// It names this engine, but not the live container (a leftover).
    Stale,
}

/// What a start knows when it decides, holding the start lock.
#[cfg_attr(not(charon), derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub struct Observation {
    /// The caller asked to throw the container away.
    pub fresh: bool,
    pub marker: Marker,
    /// The live container's label matches this client's definition.
    pub label_ok: bool,
    /// Another client holds the session lock: some session is open.
    pub others_in_session: bool,
}

/// What a start does.
#[cfg_attr(not(charon), derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum Decision {
    /// Start the existing container.
    Resume,
    /// Start the existing container although its definition differs from
    /// this client's: an open session is using it (P12).
    Adopt,
    /// Remove whatever holds the name and create the container again.
    Recreate,
    /// `fresh` while another session is open (P1).
    RefuseFresh,
    /// The project's container is on the other engine and in use (P12).
    RefuseOtherEngine,
    /// The marker names no live container, but a session is open: some other
    /// client's start is in a state this one can't account for. Unreachable
    /// with the start lock; refused rather than risked (P1).
    RefuseBusy,
}

/// The decision. Every branch that would remove the container first checks
/// that no other session is open: that guard is what the model showed is
/// essential.
pub fn decide(o: Observation) -> Decision {
    if o.fresh {
        if o.others_in_session {
            return Decision::RefuseFresh;
        }
        return Decision::Recreate;
    }
    match o.marker {
        Marker::Mine => {
            if o.label_ok {
                Decision::Resume
            } else if o.others_in_session {
                Decision::Adopt
            } else {
                Decision::Recreate
            }
        }
        Marker::OtherEngine => {
            if o.others_in_session {
                Decision::RefuseOtherEngine
            } else {
                Decision::Recreate
            }
        }
        Marker::Absent | Marker::Stale => {
            if o.others_in_session {
                Decision::RefuseBusy
            } else {
                Decision::Recreate
            }
        }
    }
}

/// Whether a decision removes the container.
pub fn removes(d: Decision) -> bool {
    match d {
        Decision::Recreate => true,
        Decision::Resume | Decision::Adopt | Decision::RefuseFresh | Decision::RefuseOtherEngine | Decision::RefuseBusy => false,
    }
}

/// Whether a client leaving (`remove_if_unused`) removes the container:
/// only if no other session is open. Its own session has ended first, and
/// the start lock is held, so no start can open one in between.
pub fn leave_removes(others_in_session: bool) -> bool {
    !others_in_session
}

/// The mount check after a start.
#[cfg_attr(not(charon), derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum MountCheck {
    /// `mountpoint -q /workspace` said yes.
    Mounted,
    /// It ran and said no: the mount is really lost.
    Unmounted,
    /// It didn't run (the engine failed, the container stopped): this says
    /// nothing about the mount.
    ExecFailed,
}

/// What a resumed start does after its mount check.
#[cfg_attr(not(charon), derive(Debug, PartialEq, Eq))]
#[derive(Clone, Copy)]
pub enum AfterResume {
    Keep,
    /// The mount is really lost: P1's one exception, even with sessions open.
    Recreate,
    /// Keep it, and say the check couldn't run.
    KeepUnchecked,
}

pub fn after_resume(m: MountCheck) -> AfterResume {
    match m {
        MountCheck::Mounted => AfterResume::Keep,
        MountCheck::Unmounted => AfterResume::Recreate,
        MountCheck::ExecFailed => AfterResume::KeepUnchecked,
    }
}

/// `mountpoint -q`'s exit code, as a check result: 0 is mounted, 32 is
/// util-linux's "not a mountpoint", anything else (125–127 from the engine,
/// 1 for a failure) is a check that didn't run.
pub fn mount_check(exit_code: i32) -> MountCheck {
    if exit_code == 0 {
        MountCheck::Mounted
    } else if exit_code == 32 {
        MountCheck::Unmounted
    } else {
        MountCheck::ExecFailed
    }
}

/// The out-of-memory kills to report for one command (P10), from the
/// container's kill count read just before the command ran (`start`), just
/// after it ended (`end`), and after the client's latest start (`baseline`).
/// Only kills counted while the command ran, and after that start, are its
/// own; several commands running at once may all report the same kill. Any
/// count that couldn't be read makes it 0, and a count that went down (the
/// container restarted) gives 0, not an underflow.
pub fn oom_kills_during(start: Option<u64>, end: Option<u64>, baseline: Option<u64>) -> u64 {
    match start {
        None => 0,
        Some(s) => match end {
            None => 0,
            Some(e) => match baseline {
                None => 0,
                Some(b) => {
                    let from = if s > b { s } else { b };
                    // Not `saturating_sub`: the proof shows this
                    // subtraction never underflows, and Aeneas's
                    // `saturating_sub` can't be unfolded in proofs.
                    #[allow(clippy::implicit_saturating_sub)]
                    if e > from { e - from } else { 0 }
                }
            },
        },
    }
}

/// One lowercase hex digit for a nibble (`n < 16`).
fn hex_digit(n: u8) -> u8 {
    if n < 10 { b'0' + n } else { b'a' + (n - 10) }
}

/// The hash part of a project's container name (P6): the first 5 bytes of
/// SHA-256 of the project path, as 10 lowercase hex digits. Every output
/// byte is a hex digit, and different inputs give different outputs, so
/// projects whose hashes differ in those 5 bytes (A7) get different names.
pub fn hex10(d: &[u8; 5]) -> [u8; 10] {
    [
        hex_digit(d[0] >> 4), hex_digit(d[0] & 15),
        hex_digit(d[1] >> 4), hex_digit(d[1] & 15),
        hex_digit(d[2] >> 4), hex_digit(d[2] & 15),
        hex_digit(d[3] >> 4), hex_digit(d[3] & 15),
        hex_digit(d[4] >> 4), hex_digit(d[4] & 15),
    ]
}

/// Whether to remove the container under the profile's legacy name (P5):
/// only when `inspect` succeeded and its `/workspace` mount source is this
/// project's path, byte for byte.
pub fn legacy_removes(inspected: bool, source: &[u8], project: &[u8]) -> bool {
    inspected && !source.is_empty() && source == project
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKERS: [Marker; 4] = [Marker::Absent, Marker::Mine, Marker::OtherEngine, Marker::Stale];

    fn all() -> Vec<Observation> {
        let mut v = Vec::new();
        for fresh in [false, true] {
            for marker in MARKERS {
                for label_ok in [false, true] {
                    for others_in_session in [false, true] {
                        v.push(Observation { fresh, marker, label_ok, others_in_session });
                    }
                }
            }
        }
        v
    }

    #[test]
    fn nothing_is_removed_while_another_session_is_open() {
        for o in all() {
            if o.others_in_session {
                assert!(!removes(decide(o)), "{o:?} → {:?}", decide(o));
            }
        }
    }

    #[test]
    fn a_sound_marked_container_is_resumed() {
        for o in all() {
            if !o.fresh && o.marker == Marker::Mine && o.label_ok {
                assert_eq!(decide(o), Decision::Resume, "{o:?}");
            }
        }
    }

    #[test]
    fn the_table() {
        let o = |fresh, marker, label_ok, others_in_session| decide(Observation { fresh, marker, label_ok, others_in_session });
        assert_eq!(o(true, Marker::Mine, true, true), Decision::RefuseFresh);
        assert_eq!(o(true, Marker::Mine, true, false), Decision::Recreate);
        assert_eq!(o(false, Marker::Mine, false, true), Decision::Adopt);
        assert_eq!(o(false, Marker::Mine, false, false), Decision::Recreate);
        assert_eq!(o(false, Marker::OtherEngine, true, true), Decision::RefuseOtherEngine);
        assert_eq!(o(false, Marker::OtherEngine, true, false), Decision::Recreate);
        assert_eq!(o(false, Marker::Stale, true, true), Decision::RefuseBusy);
        assert_eq!(o(false, Marker::Absent, false, false), Decision::Recreate);
    }

    #[test]
    fn leaving_removes_only_an_unused_container() {
        assert!(leave_removes(false));
        assert!(!leave_removes(true));
    }

    #[test]
    fn a_command_reports_only_kills_while_it_ran_and_since_the_start() {
        assert_eq!(oom_kills_during(Some(3), Some(5), Some(0)), 2);
        assert_eq!(oom_kills_during(Some(3), Some(5), Some(4)), 1, "a kill before the start isn't reported");
        assert_eq!(oom_kills_during(Some(3), Some(3), Some(0)), 0);
        assert_eq!(oom_kills_during(Some(5), Some(1), Some(0)), 0, "a restart resets the count");
        assert_eq!(oom_kills_during(None, Some(5), Some(0)), 0);
        assert_eq!(oom_kills_during(Some(0), None, Some(0)), 0);
        assert_eq!(oom_kills_during(Some(0), Some(5), None), 0);
        assert_eq!(oom_kills_during(Some(0), Some(u64::MAX), Some(0)), u64::MAX);
    }

    #[test]
    fn hex10_is_lowercase_hex() {
        for d in [[0, 1, 2, 3, 4], [0xff, 0xfe, 0xa0, 0x0a, 0x9f], [0x12, 0x34, 0x56, 0x78, 0x9a]] {
            let expected: String = d.iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(hex10(&d).to_vec(), expected.into_bytes());
        }
    }

    #[test]
    fn the_legacy_container_is_removed_only_for_this_project() {
        assert!(legacy_removes(true, b"/p", b"/p"));
        assert!(!legacy_removes(false, b"/p", b"/p"));
        assert!(!legacy_removes(true, b"", b""));
        assert!(!legacy_removes(true, b"/p ", b"/p"));
        assert!(!legacy_removes(true, b"/q", b"/p"));
    }

    #[test]
    fn only_a_mount_really_lost_recreates() {
        assert_eq!(after_resume(mount_check(0)), AfterResume::Keep);
        assert_eq!(after_resume(mount_check(32)), AfterResume::Recreate);
        for code in [1, 125, 126, 127, 137, -1] {
            assert_eq!(after_resume(mount_check(code)), AfterResume::KeepUnchecked, "{code}");
        }
    }
}
