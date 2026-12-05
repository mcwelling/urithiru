//! Deterministic simulation of the driver (spec section 4, "Simulation").
//!
//! Several clients of one project run `start_or_resume`, `ensure`,
//! `remove_if_unused` and restarts against an in-memory engine, each on its
//! own thread with its own `Container`, sharing one marker and its locks on
//! a real filesystem. Every engine call goes to a scheduler: this binary is
//! also the engine (run under the name `engine-<client>`), and it forwards
//! its arguments over a socket and prints the scheduler's reply.
//!
//! The scheduler lets one thing happen at a time. It waits until every
//! client is either waiting at the engine, waiting to begin its next
//! operation, waiting for the start lock another holds, or done; then a
//! seeded choice picks the next engine reply or operation, or an engine
//! fault: a restart (every container stops; mounts may be lost), a stopped
//! container, a lost mount, or a failed exec. So a seed gives one
//! interleaving, and a failure names the seed that reproduces it.
//!
//! A client can also crash in the middle of an operation: at one of its
//! steps, or at an engine call (before or after the engine acts). Its thread
//! then unwinds, which closes its lock files as a process's death would, and
//! its process is replaced by a new one, which goes on with the script. A
//! crashed client's later engine calls (while it unwinds) fail and do
//! nothing.
//!
//! The driver reports its steps (`urithiru::trace`). Each run's trace is
//! checked as it happens, against the engine's true state:
//! - the ledger's obligations 1–5, 7 and 8 (locks, sessions, the marker,
//!   removals, the observation);
//! - P1, P2, P3, P4 and P12, as section 1 states them.
//!
//! `SIM_SEEDS=<n>` runs more seeds (default 300); `SIM_SEED=<s>` runs one
//! and prints its trace.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use urithiru::trace::Step;
use urithiru::{Container, ContainerOptions, Engine, Profile, RunAs};
use urithiru_core::{Decision, Marker, MountCheck, Observation};

fn main() {
    let argv0 = std::env::args().next().unwrap_or_default();
    let me = Path::new(&argv0).file_name().and_then(|n| n.to_str()).unwrap_or("");
    if let Some(client) = me.strip_prefix("engine-") {
        std::process::exit(engine_main(Path::new(&argv0).parent().unwrap(), client));
    }
    if let Ok(seed) = std::env::var("SIM_SEED") {
        // One seed, in this process alone: a fork by another seed's thread
        // would briefly hold this seed's session lock (the ledger's flock
        // finding), so seeds don't share a process.
        urithiru::trace::set_hook(Box::new(on_step));
        let run = simulate(seed.parse().expect("SIM_SEED"));
        if std::env::var_os("SIM_CHILD").is_none() {
            for line in &run.trace {
                println!("{line}");
            }
            println!("{}", run.stats);
            for v in &run.violations {
                eprintln!("{v}");
            }
        }
        println!("SIMRESULT {}", serde_json::json!({ "violations": run.violations, "stats": run.stats.to_json() }));
        std::process::exit(if run.violations.is_empty() { 0 } else { 1 });
    }
    let n: u64 = std::env::var("SIM_SEEDS").ok().and_then(|n| n.parse().ok()).unwrap_or(300);
    let parallel = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8);
    let next = Arc::new(Mutex::new(1..=n));
    let failures = Arc::new(Mutex::new(Vec::new()));
    let stats = Arc::new(Mutex::new(Stats::default()));
    let exe = std::env::current_exe().unwrap();
    let workers: Vec<_> = (0..parallel)
        .map(|_| {
            let (next, failures, stats, exe) = (next.clone(), failures.clone(), stats.clone(), exe.clone());
            std::thread::spawn(move || loop {
                let Some(seed) = next.lock().unwrap().next() else { break };
                let out = std::process::Command::new(&exe)
                    .env("SIM_SEED", seed.to_string())
                    .env("SIM_CHILD", "1")
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stdout);
                let Some(line) = text.lines().find_map(|l| l.strip_prefix("SIMRESULT ")) else {
                    let err = String::from_utf8_lossy(&out.stderr);
                    failures.lock().unwrap().push((seed, vec![format!("no result: {}", err.trim())]));
                    continue;
                };
                let v: serde_json::Value = serde_json::from_str(line).unwrap();
                stats.lock().unwrap().add_json(&v["stats"]);
                let violations: Vec<String> =
                    v["violations"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
                if !violations.is_empty() {
                    failures.lock().unwrap().push((seed, violations));
                }
            })
        })
        .collect();
    for w in workers {
        w.join().unwrap();
    }
    let stats = stats.lock().unwrap();
    println!("{stats}");
    let mut failures = failures.lock().unwrap();
    failures.sort();
    if failures.is_empty() {
        println!("sim: ok");
        return;
    }
    for (seed, v) in failures.iter().take(10) {
        eprintln!("seed {seed}: {}", v.join("\n    "));
    }
    eprintln!("sim: {} seeds failed; rerun one with SIM_SEED=<seed> to see its trace", failures.len());
    std::process::exit(1);
}

// ---------------------------------------------------------------------------
// The engine process: forward the call, print the reply.
// ---------------------------------------------------------------------------

fn engine_main(dir: &Path, client: &str) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Ok(mut s) = UnixStream::connect(dir.join("sock")) else { return 125 };
    let req = serde_json::json!({ "client": client.parse::<usize>().unwrap_or(0), "args": args });
    if writeln!(s, "{req}").is_err() {
        return 125;
    }
    let mut line = String::new();
    if BufReader::new(&s).read_line(&mut line).is_err() {
        return 125;
    }
    let Ok(rep) = serde_json::from_str::<serde_json::Value>(&line) else { return 125 };
    print!("{}", rep["out"].as_str().unwrap_or(""));
    eprint!("{}", rep["err"].as_str().unwrap_or(""));
    rep["code"].as_i64().unwrap_or(125) as i32
}

// ---------------------------------------------------------------------------
// A seeded generator (splitmix64).
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, per_mille: u64) -> bool {
        self.next() % 1000 < per_mille
    }
}

// ---------------------------------------------------------------------------
// The world: the engines' true state, the marker, and each client.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Start { fresh: bool },
    Ensure,
    Leave,
    /// The client's process ends (its session with it) and a new one starts.
    Restart,
    /// The client's process ends, for good.
    End,
}

#[derive(Debug, Clone)]
struct Ctr {
    id: String,
    running: bool,
    mounted: bool,
    /// Its options label, as the client that created it gave it.
    label: String,
    /// The memory in that label: the only option clients differ in here.
    memory: String,
}

#[derive(Default)]
struct EngineState {
    ctrs: BTreeMap<String, Ctr>,
}

enum Status {
    Running,
    AtEngine(UnixStream, Vec<String>),
    AtOp,
    WaitLock,
    Done,
}

#[derive(Clone)]
struct Client {
    engine: Engine,
    memory: String,
    /// Within an operation: what it has done so far.
    op: Option<Op>,
    holds_lock: bool,
    session_open: bool,
    /// The id this client's open session uses.
    session_id: Option<String>,
    /// Its session's container was removed under the lost-mount exception.
    session_lost: bool,
    decision: Option<Decision>,
    observation: Option<Observation>,
    mount_check: Option<MountCheck>,
    /// The mount check as the engine answered it.
    mount_truth: Option<MountCheck>,
    probe: Option<bool>,
    started: bool,
    /// An engine fault touched the container since this operation last
    /// started it.
    disturbed: bool,
    wrote_marker: bool,
    /// The client has crashed, and its thread is unwinding.
    crashed: bool,
}

/// What a crashing client's thread unwinds with.
struct Crash;

struct World {
    rng: Rng,
    /// The container's name, shown as `<name>` in the trace.
    name: String,
    status: Vec<Status>,
    clients: Vec<Client>,
    engines: BTreeMap<&'static str, EngineState>,
    marker: Option<(Engine, String)>,
    lock_holder: Option<usize>,
    /// Operations granted, by client.
    granted: Vec<bool>,
    next_id: u64,
    faults_left: u32,
    /// Failed engine calls (exec, run, start) still to inject.
    fails_left: u32,
    /// Client crashes still to inject.
    crashes_left: u32,
    /// A crashed client whose thread hasn't yet closed all its files.
    dying: Option<usize>,
    trace: Vec<String>,
    violations: Vec<String>,
    counts: Stats,
}

fn ekey(e: Engine) -> &'static str {
    match e {
        Engine::Podman => "podman",
        Engine::Docker => "docker",
    }
}

impl World {
    fn note(&mut self, line: String) {
        self.trace.push(line);
    }

    fn violation(&mut self, what: String) {
        let at = self.trace.len();
        self.trace.push(format!("!! {what}"));
        if self.violations.len() < 20 {
            self.violations.push(format!("{what} (trace line {at})"));
        }
    }

    fn ctr(&self, e: Engine) -> Option<&Ctr> {
        self.engines.get(ekey(e)).and_then(|s| s.ctrs.values().next())
    }

    fn other_session_open(&self, k: usize) -> bool {
        self.clients.iter().enumerate().any(|(j, c)| j != k && c.session_open)
    }

    fn quiescent(&self) -> bool {
        self.status.iter().enumerate().all(|(k, s)| match s {
            Status::Running => false,
            Status::WaitLock => self.lock_holder.is_some_and(|h| h != k),
            _ => true,
        })
    }

    fn all_done(&self) -> bool {
        self.status.iter().all(|s| matches!(s, Status::Done))
    }

    /// An engine fault touches every client whose operation has started
    /// the container on that engine.
    fn disturb(&mut self, e: Engine) {
        for c in self.clients.iter_mut().filter(|c| c.engine == e && c.op.is_some()) {
            c.disturbed = true;
        }
    }

    fn fault(&mut self) {
        let e = if self.rng.chance(500) { Engine::Podman } else { Engine::Docker };
        let kind = self.rng.below(3);
        let lose = self.rng.chance(500);
        let st = self.engines.get_mut(ekey(e)).unwrap();
        let Some(c) = st.ctrs.values_mut().next() else { return };
        let what = match kind {
            0 => {
                c.running = false;
                if lose {
                    c.mounted = false;
                }
                format!("engine {} restarts{}", ekey(e), if lose { ", losing the mount" } else { "" })
            }
            1 => {
                c.running = false;
                format!("engine {} stops the container", ekey(e))
            }
            _ => {
                c.mounted = false;
                format!("engine {} loses the mount", ekey(e))
            }
        };
        self.counts.faults += 1;
        self.note(format!("-- fault: {what}"));
        self.disturb(e);
    }

    // -----------------------------------------------------------------------
    // The engine's calls, and the obligations on them.
    // -----------------------------------------------------------------------

    fn engine_call(&mut self, k: usize, args: &[String], fail: bool) -> (i32, String, String) {
        let e = self.clients[k].engine;
        let a: Vec<&str> = args.iter().map(String::as_str).collect();
        let lifecycle = matches!(a.first(), Some(&"rm") | Some(&"start"))
            || (a.first() == Some(&"run") && a.get(1) != Some(&"--rm"))
            || (a.first() == Some(&"inspect") && a.get(2).is_some_and(|f| *f == "{{.Id}}" || f.contains("Labels")))
            || (a.first() == Some(&"exec") && a.contains(&"mountpoint"));
        if lifecycle && !self.clients[k].holds_lock {
            self.violation(format!("O1: client {k} runs `{}` without the start lock", a.join(" ")));
        }
        let reply = match a.as_slice() {
            ["info", "--format", f] => (0, info(f).to_string(), String::new()),
            ["image", "inspect", "--format", f, _] if f.contains("Env") => (0, "[]\n".into(), String::new()),
            ["image", ..] | ["build", ..] | ["rmi", ..] => (0, "sha256:1\n".into(), String::new()),
            ["run", "--rm", ..] => (0, String::new(), String::new()),
            ["run", ..] | ["start", _] if fail => {
                self.counts.failed_runs += 1;
                (125, String::new(), "Error: injected failure\n".into())
            }
            ["run", ..] => self.run(k, &a),
            ["start", name] => self.start(k, name),
            ["rm", "-f", name] => self.rm(k, name),
            ["inspect", _, f, name] => match self.engines[ekey(e)].ctrs.get(*name) {
                None => (125, String::new(), format!("Error: no such container {name}\n")),
                Some(c) if *f == "{{.Id}}" => (0, format!("{}\n", c.id), String::new()),
                Some(c) if f.contains("Running") => (0, format!("{}\n", c.running), String::new()),
                Some(c) if f.contains("Labels") => (0, format!("{}\n", c.label), String::new()),
                Some(_) => (0, "\n".into(), String::new()),
            },
            ["exec", rest @ ..] => self.exec(k, rest, fail),
            ["stats", ..] => (0, "{\"CPUPerc\":\"1.00%\",\"MemUsage\":\"10MiB / 6GiB\"}\n".into(), String::new()),
            _ => (0, String::new(), String::new()),
        };
        let call = short(&a).replace(&self.name, "<name>");
        self.note(format!("c{k} {} {call}: {}", ekey(e), reply.0));
        reply
    }

    fn run(&mut self, k: usize, a: &[&str]) -> (i32, String, String) {
        let e = self.clients[k].engine;
        let name = arg_after(a, "--name").unwrap_or("").to_string();
        let memory = a.iter().find_map(|x| x.strip_prefix("--memory=")).unwrap_or("").trim_end_matches('m').to_string();
        let label = arg_after(a, "--label").and_then(|l| l.split_once('=')).map(|(_, v)| v.to_string()).unwrap_or_default();
        let c = self.clients[k].clone();
        if c.decision != Some(Decision::Recreate) && c.mount_check != Some(MountCheck::Unmounted) {
            self.violation(format!("O5/P4: client {k} runs a container without a Recreate decision or a lost mount"));
        }
        if self.engines[ekey(e)].ctrs.contains_key(&name) {
            return (125, String::new(), format!("Error: the container name \"{name}\" is already in use\n"));
        }
        self.next_id += 1;
        let id = format!("{:064x}", self.next_id);
        self.engines.get_mut(ekey(e)).unwrap().ctrs.insert(name, Ctr { id, running: true, mounted: true, label, memory });
        self.counts.runs += 1;
        let c = &mut self.clients[k];
        c.started = true;
        c.disturbed = false;
        (0, String::new(), String::new())
    }

    fn start(&mut self, k: usize, name: &str) -> (i32, String, String) {
        let e = self.clients[k].engine;
        match self.engines.get_mut(ekey(e)).unwrap().ctrs.get_mut(name) {
            None => (125, String::new(), format!("Error: no such container {name}\n")),
            Some(c) => {
                c.running = true;
                self.counts.resumes += 1;
                let c = &mut self.clients[k];
                c.started = true;
                c.disturbed = false;
                (0, String::new(), String::new())
            }
        }
    }

    fn rm(&mut self, k: usize, name: &str) -> (i32, String, String) {
        let e = self.clients[k].engine;
        if !self.engines[ekey(e)].ctrs.contains_key(name) {
            return (0, String::new(), String::new());
        }
        let c = self.clients[k].clone();
        let exception = c.mount_check == Some(MountCheck::Unmounted);
        match c.op {
            Some(Op::Leave) => {
                if c.probe != Some(false) {
                    self.violation(format!("O7: client {k} leaves and removes without probing no other session"));
                }
            }
            _ => {
                if c.decision != Some(Decision::Recreate) && !exception {
                    self.violation(format!("O5: client {k} removes without a Recreate decision or a lost mount"));
                }
            }
        }
        // P1: no other client's open session loses its container, but for
        // a mount check that ran and found the mount lost.
        let victims: Vec<usize> = (0..self.clients.len())
            .filter(|&j| j != k && self.clients[j].session_open && self.clients[j].engine == e && !self.clients[j].session_lost)
            .collect();
        for &j in &victims {
            if exception {
                self.clients[j].session_lost = true;
            } else {
                self.violation(format!("P1: client {k} removes the container client {j}'s session uses"));
            }
        }
        self.engines.get_mut(ekey(e)).unwrap().ctrs.remove(name);
        self.counts.removals += 1;
        (0, String::new(), String::new())
    }

    fn exec(&mut self, k: usize, rest: &[&str], fail: bool) -> (i32, String, String) {
        let e = self.clients[k].engine;
        let mut i = 0;
        while i < rest.len() && rest[i].starts_with('-') {
            i += if matches!(rest[i], "--user" | "--workdir" | "--env" | "-e" | "-w" | "-u") { 2 } else { 1 };
        }
        let (Some(name), cmd) = (rest.get(i), rest.get(i + 1..).unwrap_or(&[])) else {
            return (125, String::new(), "Error: no container\n".into());
        };
        let mountpoint = cmd.first() == Some(&"mountpoint");
        let state = self.engines[ekey(e)].ctrs.get(*name).map(|c| (c.running, c.mounted));
        let reply = match state {
            Some((true, _)) if fail => (125, String::new(), "Error: exec failed\n".into()),
            Some((true, mounted)) if mountpoint => (if mounted { 0 } else { 32 }, String::new(), String::new()),
            Some((true, _)) if cmd.iter().any(|c| c.contains("memory.events")) => (0, "oom_kill 0\n".into(), String::new()),
            Some((true, _)) => (0, String::new(), String::new()),
            _ => (125, String::new(), "Error: container is not running\n".into()),
        };
        if mountpoint {
            let truth = match reply.0 {
                0 => MountCheck::Mounted,
                32 => MountCheck::Unmounted,
                _ => MountCheck::ExecFailed,
            };
            self.clients[k].mount_truth = Some(truth);
            if truth == MountCheck::ExecFailed && state.is_some_and(|s| s.0) {
                // P3's excuse: the engine failed to run the check in a
                // running container.
                self.clients[k].disturbed = true;
            }
        }
        if fail {
            self.counts.failed_execs += 1;
        }
        reply
    }

    // -----------------------------------------------------------------------
    // The driver's steps, and the obligations on them.
    // -----------------------------------------------------------------------

    fn step(&mut self, k: usize, step: &Step) {
        self.note(format!("c{k} {step:?}"));
        let in_lock = self.clients[k].holds_lock;
        match step {
            Step::LockWait => self.status[k] = Status::WaitLock,
            Step::LockGot => {
                if let Some(h) = self.lock_holder {
                    self.violation(format!("start lock taken by client {k} while client {h} holds it"));
                }
                self.lock_holder = Some(k);
                self.clients[k].holds_lock = true;
                self.status[k] = Status::Running;
            }
            Step::LockRelease => {
                self.lock_holder = None;
                self.clients[k].holds_lock = false;
            }
            Step::MarkerRead(saved) => {
                if !in_lock {
                    self.violation(format!("O1: client {k} reads the marker without the start lock"));
                }
                let truth = self.marker.clone().map(|(e, id)| (Some(e), id));
                if *saved != truth {
                    self.violation(format!("client {k} read the marker as {saved:?}, but it holds {truth:?}"));
                }
            }
            Step::SessionClose => {
                if self.clients[k].session_open && !in_lock {
                    self.violation(format!("O2: client {k} ends its session outside the start lock"));
                }
                let c = &mut self.clients[k];
                c.session_open = false;
                c.session_id = None;
                c.session_lost = false;
            }
            Step::Probe(found) => {
                if !in_lock {
                    self.violation(format!("O1/O7: client {k} probes for sessions without the start lock"));
                }
                if self.clients[k].session_open {
                    self.violation(format!("O2: client {k} probes with its own session open"));
                }
                let truth = self.other_session_open(k);
                if *found != truth {
                    self.violation(format!("O3: client {k}'s probe found {found}, but another session open is {truth}"));
                }
                self.clients[k].probe = Some(*found);
            }
            Step::Decide(obs, decision) => {
                if !in_lock {
                    self.violation(format!("O1: client {k} decides without the start lock"));
                }
                let truth = self.observe(k, obs.fresh);
                if *obs != truth {
                    self.violation(format!("O8: client {k} observed {obs:?}, but the truth is {truth:?}"));
                }
                // The decisions themselves are proved (Aeneas); here only
                // that the driver acts on them.
                if *decision != urithiru_core::decide(*obs) {
                    self.violation(format!("client {k} decided {decision:?} from {obs:?}"));
                }
                self.counts.decisions.entry(format!("{decision:?}")).and_modify(|n| *n += 1).or_insert(1);
                let c = &mut self.clients[k];
                c.decision = Some(*decision);
                c.observation = Some(*obs);
            }
            Step::MountCheck(m) => {
                let c = &mut self.clients[k];
                c.mount_check = Some(*m);
                if c.mount_truth != Some(*m) {
                    let t = c.mount_truth;
                    self.violation(format!("O8: client {k} read the mount check as {m:?}, but the engine answered {t:?}"));
                }
            }
            Step::MarkerWrite(e, id) => {
                if !in_lock {
                    self.violation(format!("O1/O4: client {k} writes the marker without the start lock"));
                }
                let c = self.clients[k].clone();
                if !c.started {
                    self.violation(format!("O4: client {k} writes the marker before starting the container"));
                }
                if *e != c.engine {
                    self.violation(format!("client {k} records engine {e}, but runs on {}", c.engine));
                }
                let live = self.ctr(c.engine).map(|x| x.id.clone());
                if live.as_deref() != Some(id.as_str()) {
                    self.violation(format!("O4: client {k} records id {id:.12}, but the live one is {live:?}"));
                }
                self.marker = Some((*e, id.clone()));
                let c = &mut self.clients[k];
                c.wrote_marker = true;
                c.session_id = Some(id.clone());
            }
            Step::SessionOpen => {
                if !in_lock {
                    self.violation(format!("O4: client {k} opens its session without the start lock"));
                }
                if !self.clients[k].wrote_marker {
                    self.violation(format!("O4: client {k} opens its session before writing the marker"));
                }
                // P12, engines: no two engines' containers in use at once.
                let e = self.clients[k].engine;
                if let Some(j) = (0..self.clients.len()).find(|&j| j != k && self.clients[j].session_open && self.clients[j].engine != e) {
                    self.violation(format!("P12: client {k} opens a session on {e} while client {j}'s is open on the other engine"));
                }
                self.clients[k].session_open = true;
            }
        }
    }

    /// The observation as the refinement's `observe` defines it, from the
    /// true marker and engine.
    fn observe(&self, k: usize, fresh: bool) -> Observation {
        let c = &self.clients[k];
        let live = self.ctr(c.engine);
        let marker = match &self.marker {
            _ if fresh => Marker::Absent,
            None => Marker::Absent,
            Some((e, _)) if *e != c.engine => Marker::OtherEngine,
            Some((_, id)) if live.is_some_and(|l| &l.id == id) => Marker::Mine,
            Some(_) => Marker::Stale,
        };
        let label_ok = marker == Marker::Mine && live.is_some_and(|l| l.memory == c.memory);
        Observation { fresh, marker, label_ok, others_in_session: self.other_session_open(k) }
    }

    fn begin(&mut self, k: usize, op: Op) {
        self.note(format!("c{k} begins {op:?}"));
        let c = &mut self.clients[k];
        c.op = Some(op);
        c.decision = None;
        c.observation = None;
        c.mount_check = None;
        c.mount_truth = None;
        c.probe = None;
        c.started = false;
        c.disturbed = false;
        c.wrote_marker = false;
    }

    fn end(&mut self, k: usize, op: Op, result: &Result<(), String>) {
        if self.clients[k].crashed {
            return self.crashed(k);
        }
        let shown = format!("{result:?}").replace(&self.name, "<name>");
        self.note(format!("c{k} ends {op:?}: {shown}"));
        let c = self.clients[k].clone();
        match result {
            Ok(()) => *self.counts.oks.entry(format!("{op:?}")).or_insert(0) += 1,
            Err(_) => *self.counts.errs.entry(format!("{op:?}")).or_insert(0) += 1,
        }
        // P2 and P3 apply to a start that returns Ok.
        if result.is_ok() && c.decision.is_some() && matches!(op, Op::Start { .. } | Op::Ensure) {
            let id = c.session_id.clone().unwrap_or_default();
            if !c.disturbed {
                match self.ctr(c.engine) {
                    None => self.violation(format!("P3: client {k}'s start returned Ok with no container")),
                    Some(x) => {
                        let x = x.clone();
                        if x.id != id {
                            self.violation(format!("P3: client {k} returned Ok naming {id:.12}, but the live one is {:.12}", x.id));
                        }
                        if !x.running || !x.mounted {
                            self.violation(format!("P3: client {k} returned Ok with the container running={} mounted={}", x.running, x.mounted));
                        }
                        let adopted = c.observation.is_some_and(|o| o.others_in_session) || c.decision == Some(Decision::Adopt);
                        if x.memory != c.memory && !adopted {
                            self.violation(format!("P3: client {k} returned Ok with another client's label, no session open"));
                        }
                    }
                }
                if self.marker != Some((c.engine, id.clone())) {
                    self.violation(format!("P3: client {k} returned Ok, but the marker holds {:?}", self.marker));
                }
            }
            // P2: every other open session on the project names the same
            // container (but for one lost to the lost-mount exception).
            for j in 0..self.clients.len() {
                let o = &self.clients[j];
                if j != k && o.session_open && !o.session_lost && o.session_id.as_deref() != Some(id.as_str()) {
                    let other = o.session_id.clone();
                    self.violation(format!("P2: client {k} returned Ok naming {id:.12}, client {j}'s session names {other:?}"));
                }
            }
        }
        self.clients[k].op = None;
    }

    /// Marks client `k` as crashing: it does nothing more, and its thread
    /// unwinds at its next step or when its operation returns.
    fn crash(&mut self, k: usize, at: &str) {
        self.crashes_left -= 1;
        self.counts.crashes += 1;
        self.clients[k].crashed = true;
        self.dying = Some(k);
        self.note(format!("-- c{k} crashes {at}"));
        // The process is dead from here, its start lock with it. (The real
        // lock frees as its thread unwinds, and a client waiting for it may
        // take it then; if it didn't free, that client would block and the
        // run stick.)
        if self.clients[k].holds_lock {
            self.clients[k].holds_lock = false;
            self.lock_holder = None;
        }
    }

    /// A crashed client's thread has unwound and its `Container` is gone, so
    /// its lock files are closed: its process is dead. A new one takes over.
    fn crashed(&mut self, k: usize) {
        self.dropped(k);
        self.dying = None;
        let c = &mut self.clients[k];
        c.crashed = false;
        c.op = None;
    }

    fn dropped(&mut self, k: usize) {
        self.note(format!("c{k} ends its process"));
        let c = &mut self.clients[k];
        c.session_open = false;
        c.session_id = None;
        c.session_lost = false;
    }
}

fn info(f: &str) -> &'static str {
    match f {
        "{{.MemTotal}} {{.NCPU}}" => "8589934592 4\n",
        "{{.Host.MemTotal}} {{.Host.CPUs}}" => "4294967296 2\n",
        "{{.SecurityOptions}}" => "[name=seccomp,profile=builtin]\n",
        "{{.Architecture}}" => "aarch64\n",
        "{{.Host.Arch}}" => "arm64\n",
        _ => "\n",
    }
}

fn arg_after<'a>(a: &[&'a str], flag: &str) -> Option<&'a str> {
    a.iter().position(|x| *x == flag).and_then(|i| a.get(i + 1)).copied()
}

/// An engine call, shortened for the trace.
fn short(a: &[&str]) -> String {
    let s = a.iter().take(5).map(|x| if x.len() > 24 { &x[..24] } else { x }).collect::<Vec<_>>().join(" ");
    if a.len() > 5 { format!("{s} …") } else { s }
}

// ---------------------------------------------------------------------------
// One seed's run.
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Stats {
    seeds: u64,
    faults: u64,
    failed_execs: u64,
    failed_runs: u64,
    runs: u64,
    resumes: u64,
    removals: u64,
    crashes: u64,
    decisions: BTreeMap<String, u64>,
    oks: BTreeMap<String, u64>,
    errs: BTreeMap<String, u64>,
}

impl Stats {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "seeds": 1, "faults": self.faults, "failed_execs": self.failed_execs, "failed_runs": self.failed_runs, "runs": self.runs,
            "resumes": self.resumes, "removals": self.removals, "crashes": self.crashes,
            "decisions": self.decisions, "oks": self.oks, "errs": self.errs,
        })
    }

    fn add_json(&mut self, v: &serde_json::Value) {
        let n = |k: &str| v[k].as_u64().unwrap_or(0);
        self.seeds += n("seeds");
        self.faults += n("faults");
        self.failed_execs += n("failed_execs");
        self.failed_runs += n("failed_runs");
        self.runs += n("runs");
        self.resumes += n("resumes");
        self.removals += n("removals");
        self.crashes += n("crashes");
        for (m, key) in [(&mut self.decisions, "decisions"), (&mut self.oks, "oks"), (&mut self.errs, "errs")] {
            for (k, x) in v[key].as_object().into_iter().flatten() {
                *m.entry(k.clone()).or_insert(0) += x.as_u64().unwrap_or(0);
            }
        }
    }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "sim: {} seeds; {} faults, {} failed execs, {} failed runs or starts; {} runs, {} resumes, {} removals; {} crashes", self.seeds, self.faults, self.failed_execs, self.failed_runs, self.runs, self.resumes, self.removals, self.crashes)?;
        writeln!(f, "sim: decisions {:?}", self.decisions)?;
        write!(f, "sim: ok {:?}; errors {:?}", self.oks, self.errs)
    }
}

struct RunResult {
    trace: Vec<String>,
    violations: Vec<String>,
    stats: Stats,
}

struct Shared {
    world: Mutex<World>,
    cv: Condvar,
}

thread_local! {
    static CURRENT: std::cell::RefCell<Option<(Arc<Shared>, usize)>> = const { std::cell::RefCell::new(None) };
}

fn on_step(step: &Step) {
    let crash = CURRENT.with(|c| {
        let c = c.borrow();
        let Some((sh, k)) = c.as_ref() else { return false };
        let mut w = sh.world.lock().unwrap();
        if w.clients[*k].crashed {
            // Already dead, but its thread runs on to its next step (a crash
            // at an engine call) or unwinds. Its later engine calls fail. A
            // marker it wrote is on disk, so the world records it; its lock
            // and session files close as it unwinds, before anyone else acts.
            if let Step::MarkerWrite(e, id) = step {
                w.note(format!("c{k} (dead) {step:?}"));
                w.marker = Some((*e, id.clone()));
            }
            return !std::thread::panicking();
        }
        // A process's death frees its start lock and its session together,
        // but a crashed thread frees the start lock as it unwinds and its
        // session after. So a client that gets the start lock waits here,
        // before it can probe, until the dying one is gone.
        if matches!(step, Step::LockGot) {
            while w.dying.is_some() {
                w = sh.cv.wait(w).unwrap();
            }
        }
        // The step has happened (each is reported after its effect); a
        // crash comes just after it. Not in the release, which runs as a
        // crash unwinds.
        w.step(*k, step);
        let crash = !std::thread::panicking()
            && !matches!(step, Step::LockRelease | Step::LockWait)
            && w.crashes_left > 0
            && w.rng.chance(40);
        if crash {
            w.crash(*k, &format!("after {step:?}"));
        }
        sh.cv.notify_all();
        crash
    });
    if crash {
        std::panic::resume_unwind(Box::new(Crash));
    }
}

fn simulate(seed: u64) -> RunResult {
    let mut rng = Rng(seed);
    let n = 2 + rng.below(2);
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let marker = dir.path().join("state").join("container");
    let exe = std::env::current_exe().unwrap();

    let mut clients = Vec::new();
    let mut scripts = Vec::new();
    for k in 0..n {
        std::os::unix::fs::symlink(&exe, dir.path().join(format!("engine-{k}"))).unwrap();
        let engine = if rng.chance(200) { Engine::Docker } else { Engine::Podman };
        let memory = if rng.chance(300) { "3072" } else { "2048" }.to_string();
        clients.push(Client {
            engine,
            memory,
            op: None,
            holds_lock: false,
            session_open: false,
            session_id: None,
            session_lost: false,
            decision: None,
            observation: None,
            mount_check: None,
            mount_truth: None,
            probe: None,
            started: false,
            disturbed: false,
            wrote_marker: false,
            crashed: false,
        });
        let len = 2 + rng.below(4);
        let mut script: Vec<Op> = (0..len)
            .map(|_| match rng.below(20) {
                0..=8 => Op::Start { fresh: false },
                9..=10 => Op::Start { fresh: true },
                11..=14 => Op::Ensure,
                15..=17 => Op::Leave,
                _ => Op::Restart,
            })
            .collect();
        script.push(Op::End);
        scripts.push(script);
    }
    let listener = UnixListener::bind(dir.path().join("sock")).unwrap();
    let mut world = World {
        rng,
        name: urithiru::name_for("sim", &project.canonicalize().unwrap()),
        status: (0..n).map(|_| Status::Running).collect(),
        clients,
        engines: [("podman", EngineState::default()), ("docker", EngineState::default())].into_iter().collect(),
        marker: None,
        lock_holder: None,
        granted: vec![false; n],
        next_id: 0,
        faults_left: 4,
        fails_left: 3,
        crashes_left: 2,
        dying: None,
        trace: Vec::new(),
        violations: Vec::new(),
        counts: Stats::default(),
    };
    for (k, c) in world.clients.clone().iter().enumerate() {
        world.note(format!("c{k}: {} memory={} script={:?}", c.engine, c.memory, scripts[k]));
    }
    let sh = Arc::new(Shared { world: Mutex::new(world), cv: Condvar::new() });

    // Engine calls arrive here.
    let acceptor = {
        let sh = sh.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let Ok(s) = s else { break };
                let mut line = String::new();
                if BufReader::new(&s).read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                let v: serde_json::Value = serde_json::from_str(&line).unwrap();
                if v["stop"].as_bool() == Some(true) {
                    break;
                }
                let k = v["client"].as_u64().unwrap() as usize;
                let args = v["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
                let mut w = sh.world.lock().unwrap();
                if w.clients[k].crashed {
                    // A dead process's call: it never reaches the engine.
                    drop(w);
                    let mut s = s;
                    let _ = writeln!(s, "{}", serde_json::json!({ "code": 125, "out": "", "err": "crashed\n" }));
                    continue;
                }
                w.status[k] = Status::AtEngine(s, args);
                sh.cv.notify_all();
            }
        })
    };

    let threads: Vec<_> = (0..n)
        .map(|k| {
            let sh = sh.clone();
            let script = scripts[k].clone();
            let (engine, memory) = {
                let w = sh.world.lock().unwrap();
                (w.clients[k].engine, w.clients[k].memory.clone())
            };
            let bin = dir.path().join(format!("engine-{k}"));
            let (project, marker) = (project.clone(), marker.clone());
            std::thread::spawn(move || {
                CURRENT.with(|c| *c.borrow_mut() = Some((sh.clone(), k)));
                let make = || {
                    let mut profile = Profile::new("sim", &marker);
                    profile.runtimes = false;
                    Container::new(&project, profile)
                        .with_engine_binary(engine, &bin)
                        .with_selinux(false)
                        .with_options(ContainerOptions { memory: format!("{memory}m"), run_as: RunAs::Root, ..Default::default() })
                };
                let mut c = Some(make());
                for op in script {
                    // Wait for the scheduler's turn.
                    {
                        let mut w = sh.world.lock().unwrap();
                        w.status[k] = Status::AtOp;
                        sh.cv.notify_all();
                        while !w.granted[k] {
                            w = sh.cv.wait(w).unwrap();
                        }
                        w.granted[k] = false;
                    }
                    sh.world.lock().unwrap().begin(k, op);
                    let quiet = |_: &str| {};
                    let ctr = c.as_ref();
                    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match op {
                        Op::Start { fresh } => ctr.unwrap().start_or_resume(fresh, &quiet),
                        Op::Ensure => ctr.unwrap().ensure(&quiet).map(|_| ()),
                        Op::Leave => ctr.unwrap().remove_if_unused().map(|_| ()),
                        Op::Restart | Op::End => Ok(()),
                    }));
                    let result = match run {
                        Ok(r) => r.map_err(|e| e.to_string()),
                        Err(p) if p.is::<Crash>() => Err("crashed".into()),
                        Err(p) => std::panic::resume_unwind(p),
                    };
                    if sh.world.lock().unwrap().clients[k].crashed {
                        // The process dies, closing its lock files, and a
                        // new one takes its place.
                        drop(c.take());
                        sh.world.lock().unwrap().end(k, op, &result);
                        c = Some(make());
                        continue;
                    }
                    if matches!(op, Op::Restart | Op::End) {
                        c = None;
                        sh.world.lock().unwrap().dropped(k);
                        if op == Op::Restart {
                            c = Some(make());
                        }
                    }
                    sh.world.lock().unwrap().end(k, op, &result);
                }
                let mut w = sh.world.lock().unwrap();
                w.status[k] = Status::Done;
                sh.cv.notify_all();
            })
        })
        .collect();

    // The scheduler.
    let mut steps = 0;
    loop {
        let mut w = sh.world.lock().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut stuck = false;
        while !w.quiescent() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                w.violation("stuck: no client reached a waiting point in 30 s".into());
                stuck = true;
                break;
            }
            w = sh.cv.wait_timeout(w, left).unwrap().0;
        }
        if w.all_done() || stuck {
            break;
        }
        steps += 1;
        if steps > 5000 {
            w.violation("more than 5000 steps".into());
            break;
        }
        if w.faults_left > 0 && w.rng.chance(60) {
            w.faults_left -= 1;
            w.fault();
            continue;
        }
        let ready: Vec<usize> = (0..n).filter(|&k| matches!(w.status[k], Status::AtEngine(..) | Status::AtOp)).collect();
        if ready.is_empty() {
            w.violation("deadlock: every client waits for the start lock".into());
            break;
        }
        let k = ready[w.rng.below(ready.len())];
        match std::mem::replace(&mut w.status[k], Status::Running) {
            Status::AtEngine(mut s, args) => {
                let a: Vec<&str> = args.iter().map(String::as_str).collect();
                let can_fail = matches!(a.as_slice(), ["exec", ..] | ["start", ..]) || (a.first() == Some(&"run") && a.get(1) != Some(&"--rm"));
                let per_mille = if a.first() == Some(&"exec") { 60 } else { 150 };
                let fail = can_fail && w.fails_left > 0 && w.rng.chance(per_mille);
                if fail {
                    w.fails_left -= 1;
                }
                // A crash at the call: before the engine acts, or after.
                let crash = if w.crashes_left > 0 && w.rng.chance(15) { Some(w.rng.chance(500)) } else { None };
                let (code, out, err) = match crash {
                    Some(false) => {
                        let call = short(&a).replace(&w.name, "<name>");
                        w.crash(k, &format!("before `{call}`"));
                        (125, String::new(), "crashed\n".to_string())
                    }
                    Some(true) => {
                        let r = w.engine_call(k, &args, fail);
                        w.crash(k, "after that call");
                        r
                    }
                    None => w.engine_call(k, &args, fail),
                };
                drop(w);
                let rep = serde_json::json!({ "code": code, "out": out, "err": err });
                let _ = writeln!(s, "{rep}");
            }
            Status::AtOp => {
                w.granted[k] = true;
                sh.cv.notify_all();
            }
            _ => unreachable!(),
        }
    }
    let stuck = !sh.world.lock().unwrap().all_done();
    if !stuck {
        for t in threads {
            let _ = t.join();
        }
    }
    if let Ok(mut s) = UnixStream::connect(dir.path().join("sock")) {
        let _ = writeln!(s, "{}", serde_json::json!({ "stop": true }));
    }
    let _ = acceptor.join();
    let mut w = sh.world.lock().unwrap();
    let stats = std::mem::take(&mut w.counts);
    let r = RunResult { trace: std::mem::take(&mut w.trace), violations: std::mem::take(&mut w.violations), stats };
    if stuck {
        // Leave the threads; the process exits after reporting.
        std::mem::forget(dir);
    }
    r
}
