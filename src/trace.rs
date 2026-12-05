//! What the driver reports to the deterministic simulation (`tests/sim.rs`):
//! each step it takes around the decisions, so a run's trace can be checked
//! against the model's rules (the ledger's obligations 1–8). Nothing is
//! installed outside the simulation, and then a report costs one load.
#![doc(hidden)]
use std::sync::OnceLock;

use urithiru_core::{Decision, MountCheck, Observation};

use crate::Engine;

/// A step of the driver's, as the simulation sees it.
#[derive(Debug, Clone)]
pub enum Step {
    /// About to wait for the start lock.
    LockWait,
    /// Holds the start lock.
    LockGot,
    /// Is about to release the start lock.
    LockRelease,
    /// Read the marker: its engine (if recorded) and id, or nothing.
    MarkerRead(Option<(Option<Engine>, String)>),
    /// Wrote the marker: this engine and id.
    MarkerWrite(Engine, String),
    /// Ended its own session (if it had one).
    SessionClose,
    /// Holds a session.
    SessionOpen,
    /// Probed for other sessions, and found one open or not.
    Probe(bool),
    /// Decided, from what it observed.
    Decide(Observation, Decision),
    /// Checked the mount after a resume.
    MountCheck(MountCheck),
}

type Hook = Box<dyn Fn(&Step) + Send + Sync>;

static HOOK: OnceLock<Hook> = OnceLock::new();

/// Install the hook every step is reported to; only the first one counts.
pub fn set_hook(hook: Hook) -> bool {
    HOOK.set(hook).is_ok()
}

pub(crate) fn report(step: impl FnOnce() -> Step) {
    if let Some(hook) = HOOK.get() {
        hook(&step());
    }
}
