//! Deterministic simulation of the exec cleanup (`kill_tagged`, P7 and P8):
//! a model of a container's processes, a command that forks, other
//! processes whose pids are freed and reused, and the cleanup's scan as the
//! scripts in `src/lib.rs` do it. Each scan step takes one tick, and in each
//! tick every tagged process that can run forks with a given chance, so a
//! run measures how many passes the scan needs as the command forks faster.
//!
//! Modelled, as the code has them:
//! - the pidfd scan (`PIDFD_SCAN`): list `/proc`, then for each pid open a
//!   pidfd, read the pid's environment (and state), and signal through the
//!   pidfd if it is tagged. First SIGSTOP to each not already stopped,
//!   until a pass finds none running; then SIGKILL, until a pass finds
//!   none. Each phase stops at 1,000 passes;
//! - the shell scan (`shell_scan`): the same phases, reading the start
//!   time, the environment, the start time again, and signalling the pid
//!   if the two agree;
//! - for comparison, the pidfd scan as it was before it stopped first:
//!   SIGKILL at once;
//! - the tombstone: a command whose wrapper starts after the cleanup gives
//!   up without running.
//!
//! `cargo test --test proc_sim -- --nocapture` prints the table.
use std::collections::{BTreeMap, BTreeSet, HashMap};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    /// True with chance `p`.
    fn chance(&mut self, p: f64) -> bool {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 <= p
    }
    /// How many of `n` independent trials of chance `p` succeed, roughly:
    /// exact for small `n`, the mean with a random rounding otherwise.
    fn binomial(&mut self, n: usize, p: f64) -> usize {
        if n <= 64 {
            (0..n).filter(|_| self.chance(p)).count()
        } else {
            let m = n as f64 * p;
            m.floor() as usize + usize::from(self.chance(m.fract()))
        }
    }
}

const TAG: u32 = 1;
const OTHER_TAG: u32 = 2;

#[derive(Clone, Copy)]
struct Proc {
    /// Distinct for every process ever made: what a pidfd and a start time
    /// pin.
    serial: u64,
    tag: Option<u32>,
    stopped: bool,
    /// Whether it forks: the command's first process, and in a fork bomb
    /// every process it starts.
    forks: bool,
}

struct Ns {
    rng: Rng,
    procs: BTreeMap<u32, Proc>,
    by_serial: HashMap<u64, u32>,
    free: BTreeSet<u32>,
    next_pid: u32,
    pid_max: u32,
    /// Untagged processes other than PID 1: the ones that come and go.
    others: Vec<u32>,
    tagged: usize,
    /// Tagged processes that fork and aren't stopped.
    running_forkers: usize,
    /// Every process the command starts forks too.
    bomb: bool,
    /// Chance per tick that one of the command's processes exits by itself.
    exit: f64,
    /// The container's pids limit (cgroup `pids.max`).
    limit: usize,
    serial: u64,
    /// Chance per tick that each running tagged process forks.
    fork: f64,
    /// Chance per tick that an untagged process exits and another starts:
    /// pid reuse.
    churn: f64,
    ticks: u64,
    /// Processes the cleanup killed or stopped that weren't its command's
    /// (P8).
    wrong_kills: u64,
}

impl Ns {
    fn new(seed: u64, pid_max: u32, limit: usize, fork: f64, churn: f64) -> Ns {
        let mut ns = Ns {
            rng: Rng(seed),
            procs: BTreeMap::new(),
            by_serial: HashMap::new(),
            free: (2..=pid_max).collect(),
            next_pid: 2,
            pid_max,
            others: Vec::new(),
            tagged: 0,
            running_forkers: 0,
            bomb: false,
            exit: 0.0,
            limit,
            serial: 0,
            fork,
            churn,
            ticks: 0,
            wrong_kills: 0,
        };
        ns.procs.insert(1, Proc { serial: 0, tag: None, stopped: false, forks: false });
        ns.by_serial.insert(0, 1);
        for _ in 0..20 {
            ns.spawn(None);
        }
        for _ in 0..5 {
            ns.spawn(Some(OTHER_TAG));
        }
        ns
    }

    fn spawn(&mut self, tag: Option<u32>) -> Option<u32> {
        self.spawn_as(tag, false)
    }

    /// The command's first process: it forks.
    fn command(&mut self) -> Option<u32> {
        self.spawn_as(Some(TAG), true)
    }

    fn spawn_as(&mut self, tag: Option<u32>, forks: bool) -> Option<u32> {
        if self.procs.len() >= self.limit {
            return None;
        }
        // Pids are handed out in order, wrapping round, as Linux does.
        let pid = *self.free.range(self.next_pid..).next().or_else(|| self.free.iter().next())?;
        self.free.remove(&pid);
        self.next_pid = pid + 1;
        self.serial += 1;
        self.procs.insert(pid, Proc { serial: self.serial, tag, stopped: false, forks });
        self.by_serial.insert(self.serial, pid);
        match tag {
            Some(TAG) => {
                self.tagged += 1;
                self.running_forkers += usize::from(forks);
            }
            None => self.others.push(pid),
            _ => {}
        }
        Some(pid)
    }

    fn remove(&mut self, pid: u32) {
        let Some(p) = self.procs.remove(&pid) else { return };
        self.by_serial.remove(&p.serial);
        self.free.insert(pid);
        if p.tag == Some(TAG) {
            self.tagged -= 1;
            if p.forks && !p.stopped {
                self.running_forkers -= 1;
            }
        }
        if p.tag.is_none() {
            self.others.retain(|&x| x != pid);
        }
    }

    /// One step of the cleanup, and what the rest of the container does
    /// meanwhile.
    fn tick(&mut self) {
        self.ticks += 1;
        let bomb = self.bomb;
        for _ in 0..self.rng.binomial(self.running_forkers, self.fork) {
            if self.spawn_as(Some(TAG), bomb).is_none() {
                break;
            }
        }
        if self.exit > 0.0 && self.rng.chance(self.exit) {
            let at = (self.rng.next() % u64::from(self.pid_max)) as u32 + 1;
            let pick = self.procs.range(at..).next().or_else(|| self.procs.iter().next()).map(|(&pid, p)| (pid, *p));
            if let Some((pid, p)) = pick {
                if p.tag == Some(TAG) && !p.stopped {
                    self.remove(pid);
                }
            }
        }
        if !self.others.is_empty() && self.rng.chance(self.churn) {
            let pid = self.others[(self.rng.next() % self.others.len() as u64) as usize];
            self.remove(pid);
            self.spawn(None);
        }
    }

    fn check_target(&mut self, pid: u32) {
        if self.procs.get(&pid).is_some_and(|p| p.tag != Some(TAG)) {
            self.wrong_kills += 1;
        }
    }

    fn kill_serial(&mut self, serial: u64) {
        if let Some(&pid) = self.by_serial.get(&serial) {
            self.check_target(pid);
            self.remove(pid);
        }
    }

    fn kill_pid(&mut self, pid: u32) {
        self.check_target(pid);
        self.remove(pid);
    }

    fn stop_pid(&mut self, pid: u32) {
        if let Some(serial) = self.procs.get(&pid).map(|p| p.serial) {
            self.stop_serial(serial);
        }
    }

    fn stop_serial(&mut self, serial: u64) {
        let Some(&pid) = self.by_serial.get(&serial) else { return };
        self.check_target(pid);
        let p = self.procs.get_mut(&pid).unwrap();
        if p.tag == Some(TAG) && p.forks && !p.stopped {
            self.running_forkers -= 1;
        }
        p.stopped = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scan {
    /// `PIDFD_SCAN`, as the code has it: through a pidfd, SIGSTOP to each
    /// tagged process not already stopped until a pass finds none running,
    /// then SIGKILL to each until a pass finds none.
    Pidfd,
    /// `shell_scan`, as the code has it: the same two phases, by pid, with
    /// the start time read before the environment and again before the
    /// signal.
    Shell,
    /// The pidfd scan before it stopped first: SIGKILL at once, until a
    /// pass finds nothing.
    KillOnly,
}

#[derive(Clone, Copy, PartialEq)]
enum Sig {
    Stop,
    Kill,
}

const PASSES: u32 = 1000;

/// Run the cleanup; returns the passes it took (both phases).
fn cleanup(ns: &mut Ns, scan: Scan) -> u32 {
    match scan {
        Scan::KillOnly => phase(ns, scan, Sig::Kill),
        _ => {
            let stop = phase(ns, scan, Sig::Stop);
            if stop >= PASSES {
                return PASSES;
            }
            stop + phase(ns, scan, Sig::Kill)
        }
    }
}

/// One phase: repeat passes until one finds no tagged process to signal
/// (when stopping, none running). A storm that hasn't shrunk over 50
/// passes is given up on early (reported as 1,000 passes, not cleared), so
/// a run stays short.
fn phase(ns: &mut Ns, scan: Scan, sig: Sig) -> u32 {
    let mut passes = 0;
    let mut seen = Vec::new();
    while passes < PASSES {
        passes += 1;
        seen.push(ns.tagged);
        if passes > 50 && ns.tagged > 100 && ns.tagged * 10 >= seen[seen.len() - 51] * 9 {
            return PASSES;
        }
        let mut found = false;
        let pids: Vec<u32> = ns.procs.keys().copied().collect();
        ns.tick();
        for pid in pids {
            if scan == Scan::Shell {
                // The start time, then the environment and state.
                let Some(a) = ns.procs.get(&pid).map(|p| p.serial) else { continue };
                let stopped = ns.procs[&pid].stopped;
                ns.tick();
                let env = ns.procs.get(&pid).and_then(|p| p.tag);
                ns.tick();
                if env != Some(TAG) || (sig == Sig::Stop && stopped) {
                    continue;
                }
                found = true;
                // The start time again, then the signal, by pid.
                let b = ns.procs.get(&pid).map(|p| p.serial);
                ns.tick();
                if b == Some(a) {
                    match sig {
                        Sig::Stop => ns.stop_pid(pid),
                        Sig::Kill => ns.kill_pid(pid),
                    }
                }
                ns.tick();
            } else {
                // pidfd_open: pins whichever process has the pid now.
                let Some(pinned) = ns.procs.get(&pid).map(|p| p.serial) else { continue };
                ns.tick();
                // /proc/<pid>/environ and stat: whichever process has it now.
                let env = ns.procs.get(&pid).map(|p| (p.tag, p.stopped));
                ns.tick();
                let Some((Some(TAG), stopped)) = env else { continue };
                if sig == Sig::Stop && stopped {
                    continue;
                }
                found = true;
                match sig {
                    Sig::Stop => ns.stop_serial(pinned),
                    Sig::Kill => ns.kill_serial(pinned),
                }
                ns.tick();
            }
        }
        if !found {
            break;
        }
    }
    passes
}

struct Outcome {
    passes: u32,
    ticks: u64,
    left: usize,
    wrong_kills: u64,
}

/// A command with `start` processes when it's cancelled, then the
/// cleanup. In a bomb every one of them forks; otherwise only the first.
fn run(seed: u64, scan: Scan, fork: f64, limit: usize, bomb: bool, start: usize) -> Outcome {
    let mut ns = Ns::new(seed, 8192, limit, fork, 0.1);
    ns.bomb = bomb;
    ns.command();
    for _ in 1..start {
        ns.spawn_as(Some(TAG), bomb);
    }
    let passes = cleanup(&mut ns, scan);
    Outcome { passes, ticks: ns.ticks, left: ns.tagged, wrong_kills: ns.wrong_kills }
}

/// A process forked during a pass is found by a later one. The command is
/// a loop that keeps forking (`while :; do sleep 30 & done`, as the Linux
/// unit test runs): even forking at every tick, it is gone in a few passes.
#[test]
fn forks_during_the_scan_are_found_by_a_later_pass() {
    for seed in 1..=200 {
        for scan in [Scan::Pidfd, Scan::Shell, Scan::KillOnly] {
            let o = run(seed, scan, 1.0, usize::MAX, false, 50);
            assert_eq!(o.left, 0, "seed {seed}, {scan:?}: {} left after {} passes", o.left, o.passes);
            assert!(o.passes >= 2);
        }
        let o = run(seed, Scan::Pidfd, 1.0, usize::MAX, false, 50);
        assert_eq!(o.left, 0, "seed {seed}: {} left after {} passes", o.left, o.passes);
        assert!(o.passes >= 2);
    }
    // A single pass misses them.
    let mut missed = 0;
    for seed in 1..=200 {
        let mut ns = Ns::new(seed, 32_768, usize::MAX, 1.0, 0.0);
        ns.command();
        for _ in 1..50 {
            ns.spawn(Some(TAG));
        }
        let pids: Vec<u32> = ns.procs.keys().copied().collect();
        for pid in pids {
            ns.tick();
            if let Some(p) = ns.procs.get(&pid).copied() {
                if p.tag == Some(TAG) {
                    ns.kill_serial(p.serial);
                }
            }
        }
        missed += usize::from(ns.tagged > 0);
    }
    assert!(missed > 100, "one pass should usually miss a fork; missed in {missed} of 200");
}

/// The pidfd scan never kills a process that isn't its command's, however
/// fast pids are reused (P8); the shell scan can (A10).
#[test]
fn pid_reuse_hits_only_the_shell_scan() {
    let mut shell_wrong = 0;
    for seed in 1..=1000 {
        // A small pid space, so pids come round again quickly.
        let mut ns = Ns::new(seed, 40, usize::MAX, 0.5, 0.9);
        ns.exit = 0.9;
        ns.command();
        for _ in 1..20 {
            ns.spawn(Some(TAG));
        }
        cleanup(&mut ns, Scan::Pidfd);
        assert_eq!(ns.wrong_kills, 0, "seed {seed}: the pidfd scan killed another process");
        let mut ns = Ns::new(seed, 40, usize::MAX, 0.5, 0.9);
        ns.exit = 0.9;
        ns.command();
        for _ in 1..20 {
            ns.spawn(Some(TAG));
        }
        cleanup(&mut ns, Scan::Shell);
        shell_wrong += ns.wrong_kills;
    }
    println!("the shell scan hit another process {shell_wrong} times in 1000 runs");
    assert!(shell_wrong > 0, "the shell scan's window should show under heavy reuse");
}

/// The tombstone: a wrapper that starts after the cleanup gives up, and
/// one that started before it is a process the cleanup finds.
#[test]
fn a_command_that_starts_after_the_cleanup_never_runs() {
    for seed in 1..=200 {
        let mut ns = Ns::new(seed, 32_768, usize::MAX, 0.0, 0.0);
        let mut rng = Rng(seed);
        let tombstone_at = 5;
        // The engine starts the wrapper at some tick, before or after the
        // cleanup leaves its tombstone.
        let wrapper_at = rng.next() % 10;
        let mut tombstone = false;
        let mut ran = false;
        for t in 0..10 {
            if t == tombstone_at {
                tombstone = true;
                cleanup(&mut ns, Scan::Pidfd);
            }
            if t == wrapper_at {
                // The wrapper's first act: `test -e <tombstone> && exit 137`.
                if !tombstone {
                    ns.command();
                    ran = true;
                }
            }
        }
        assert_eq!(ns.tagged, 0, "seed {seed}: the command survived (started at {wrapper_at}, ran {ran})");
    }
}

/// The fork bomb: every process the command starts forks too. How many
/// passes the scan needs as they fork faster, with and without a pids limit (pid_max 8192, so a storm without a
/// limit fills the pid space; a limit of 1024), and with a stop-first scan.
/// This records what holds; the table is printed with `--nocapture`.
#[test]
fn a_fork_storm_against_the_pass_limit() {
    // Fewer seeds in a debug build, which runs it about ten times slower.
    const SEEDS: u64 = if cfg!(debug_assertions) { 2 } else { 5 };
    let forks = [0.001, 0.01, 0.05, 0.1, 0.2, 0.3, 0.5];
    println!("fork chance per tick | scan | pids limit | passes (max over the seeds; 1000 = not cleared) | ticks (max) | runs with survivors");
    let mut table = BTreeMap::new();
    for &fork in &forks {
        for scan in [Scan::KillOnly, Scan::Pidfd, Scan::Shell] {
            for limit in [usize::MAX, 1024] {
                let (mut passes, mut ticks, mut survived) = (0, 0, 0);
                for seed in 1..=SEEDS {
                    let o = run(seed, scan, fork, limit, true, 20);
                    assert_eq!(o.wrong_kills, 0);
                    passes = passes.max(o.passes);
                    ticks = ticks.max(o.ticks);
                    survived += usize::from(o.left > 0);
                }
                let l = if limit == usize::MAX { "none".to_string() } else { limit.to_string() };
                println!("{fork:>5} | {scan:?} | {l} | {passes} | {ticks} | {survived}/{SEEDS}");
                table.insert((fork.to_bits(), format!("{scan:?}"), limit), (passes, survived));
            }
        }
    }
    // Forking slower than a pass: either scan wins in a few passes.
    assert_eq!(table[&(0.001f64.to_bits(), "KillOnly".into(), usize::MAX)].1, 0);
    // Forking faster: a scan that kills at once loses, limit or not.
    assert_eq!(table[&(0.2f64.to_bits(), "KillOnly".into(), usize::MAX)].1, SEEDS as usize);
    assert_eq!(table[&(0.2f64.to_bits(), "KillOnly".into(), 1024)].1, SEEDS as usize);
    // The scans as the code has them stop first, and always win under a
    // pids limit: stopped processes keep their pids, so the command runs
    // out of pids to fork into.
    for &fork in &forks {
        for scan in ["Pidfd", "Shell"] {
            let (passes, survived) = table[&(fork.to_bits(), scan.into(), 1024)];
            assert_eq!(survived, 0, "{scan} under a limit left survivors at fork chance {fork}");
            assert!(passes < PASSES);
        }
    }
}
