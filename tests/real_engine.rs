//! Builds and runs Urithiru's images on a real engine. Opt in, since it
//! downloads and builds images and starts a container:
//!
//! ```sh
//! URITHIRU_REAL_ENGINE=podman cargo test --test real_engine -- --ignored --nocapture
//! ```
//!
//! `URITHIRU_REAL_ENGINE` names the engine (`podman` or `docker`). The
//! container is throwaway (its own project directory) and removed at the end;
//! the images are kept, so a second run reuses them. With
//! `URITHIRU_OUT=<dir>`, the image tag and the base's package list are written
//! there, so CI can compare builds across engines and machines.
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use urithiru::{image_plan, Container, ContainerOptions, Engine, Profile, RunAs};

fn engine() -> Option<Engine> {
    let e = std::env::var("URITHIRU_REAL_ENGINE").ok().as_deref().and_then(Engine::parse);
    if e.is_none() {
        eprintln!("skipped: set URITHIRU_REAL_ENGINE=podman or docker");
    }
    e
}

struct Throwaway(Container);

impl Drop for Throwaway {
    fn drop(&mut self) {
        self.0.remove(false);
    }
}

async fn sh(c: &Container, cmd: &str) -> String {
    let out = c.exec(cmd, Duration::from_secs(60), &CancellationToken::new()).await.unwrap();
    assert!(out.success(), "{cmd}: {}", out.error_text());
    out.stdout.trim().to_string()
}

#[tokio::test]
#[ignore]
async fn the_base_builds_runs_and_works_offline() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut profile = Profile::new("urithiru-test", state.path().join("marker"));
    profile.setup = Some("printf 'layer\\n' > /etc/urithiru-test-layer".into());
    let c = Container::new(project.path(), profile).with_engine(engine);
    let arch = c.arch();
    eprintln!("engine {engine}, arch {arch}");

    let t = Throwaway(c.clone());
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    assert_eq!(sh(c, "dpkg --print-architecture").await, arch);
    assert_eq!(sh(c, "cat /etc/urithiru-test-layer").await, "layer");
    assert!(sh(c, "mise --version").await.contains("2026.11.9"));
    for tool in ["gcc", "make", "pkg-config", "git", "curl", "python3", "ssh", "ps", "xz", "unzip"] {
        sh(c, &format!("command -v {tool}")).await;
    }
    // What the lifecycle and cleanup rely on (spec A11).
    sh(c, "mountpoint -q /workspace && command -v timeout setsid && test -r /proc/self/environ").await;
    // Every package came from the snapshot.
    let sources = sh(c, "cat /etc/apt/sources.list.d/*.sources").await;
    assert!(sources.contains("snapshot.debian.org"), "{sources}");
    assert!(!sources.contains("deb.debian.org"), "{sources}");

    if let Ok(out) = std::env::var("URITHIRU_OUT") {
        let base = image_plan(&Profile::new("x", "/m"), &arch).0;
        let pkgs = sh(c, "dpkg-query -W -f '${Package} ${Version} ${Architecture}\\n' | sort").await;
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(format!("{out}/tags.txt"), format!("{base}\n{}\n", c.image())).unwrap();
        std::fs::write(format!("{out}/packages.txt"), pkgs + "\n").unwrap();
    }

    // Whatever user commands run as, what they write in the project is
    // owned by the project's owner on the host.
    assert_owned_by_project_owner(c, project.path()).await;

    // Once the image exists, a container with no network starts from it.
    c.remove(false);
    let offline = c.clone().with_options(ContainerOptions { network: Some("none".into()), ..Default::default() });
    let t2 = Throwaway(offline);
    t2.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    assert_eq!(sh(&t2.0, "cat /etc/urithiru-test-layer").await, "layer");
    let net = t2.0.exec("curl -fsS -m 5 https://deb.debian.org", Duration::from_secs(20), &CancellationToken::new()).await.unwrap();
    assert!(!net.success(), "the offline container reached the network");
}

async fn assert_owned_by_project_owner(c: &Container, project: &std::path::Path) {
    sh(c, "mkdir -p made/by && echo hi > made/by/agent.txt").await;
    let want = std::fs::metadata(project).unwrap();
    for f in ["made", "made/by/agent.txt"] {
        let got = std::fs::metadata(project.join(f)).unwrap();
        assert_eq!((got.uid(), got.gid()), (want.uid(), want.gid()), "{f} has the wrong owner");
    }
}

#[tokio::test]
#[ignore]
async fn the_host_user_mode_works() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let owner = std::fs::metadata(project.path()).unwrap();
    let c = Container::new(project.path(), Profile::new("urithiru-test", state.path().join("marker")))
        .with_engine(engine)
        .with_options(ContainerOptions { run_as: RunAs::HostUser, ..Default::default() });
    assert_eq!(c.host_user(), Some((owner.uid(), owner.gid())));
    let t = Throwaway(c);
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    assert_eq!(sh(c, "id -u").await, owner.uid().to_string());
    assert_eq!(sh(c, "echo $HOME").await, urithiru::HOST_USER_HOME);
    // An account (ssh refuses a uid without one) and a home it can write.
    assert_eq!(sh(c, "getent passwd $(id -u) | cut -d: -f6").await, urithiru::HOST_USER_HOME);
    sh(c, "touch $HOME/ok && git config --global user.name test && git config --global user.name").await;
    sh(c, "ssh -V 2>&1 && mise --version && gcc --version >/dev/null").await;
    // ssh finds ~/.ssh through the passwd entry, not $HOME.
    sh(c, "mkdir -p $HOME/.ssh && printf 'Host probe\\n  Port 2222\\n' > $HOME/.ssh/config").await;
    assert_eq!(sh(c, "ssh -G probe | grep '^port '").await, "port 2222");
    assert_owned_by_project_owner(c, project.path()).await;
    // Resuming readies the account again without complaint.
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    assert_eq!(sh(&t.0, "id -u").await, owner.uid().to_string());
}

/// Phase 2's done condition: a Node, a Python and a Go project get their
/// declared versions with no image rebuild, and a second project asking
/// for the same Node version installs nothing.
#[tokio::test]
#[ignore]
async fn declared_runtimes_are_installed_once_and_shared() {
    let Some(engine) = engine() else { return };
    let state = tempfile::tempdir().unwrap();
    let start = |project: &std::path::Path, marker: &str, options: ContainerOptions| {
        let c = Container::new(project, Profile::new("urithiru-test", state.path().join(marker)))
            .with_engine(engine)
            .with_options(options);
        let msgs = std::sync::Mutex::new(Vec::<String>::new());
        c.start_or_resume(false, &|m| {
            eprintln!("{m}");
            msgs.lock().unwrap().push(m.to_string());
        })
        .unwrap();
        (Throwaway(c), msgs.into_inner().unwrap())
    };

    let a = tempfile::tempdir().unwrap();
    std::fs::write(a.path().join(".nvmrc"), "20\n").unwrap();
    std::fs::write(a.path().join(".python-version"), "3.12\n").unwrap();
    std::fs::write(a.path().join("go.mod"), "module example.com/a\n\ngo 1.22\n").unwrap();
    let (ta, _) = start(a.path(), "a", ContainerOptions::default());
    let c = &ta.0;
    assert!(sh(c, "node --version").await.starts_with("v20."));
    assert!(sh(c, "python --version").await.starts_with("Python 3.12."));
    assert!(sh(c, "go version").await.contains("go1.22."));
    // The agent can't change the shared runtimes.
    let w = c.exec("touch /opt/mise/x", Duration::from_secs(20), &CancellationToken::new()).await.unwrap();
    assert!(!w.success(), "the runtimes volume is writable from an agent container");

    let b = tempfile::tempdir().unwrap();
    std::fs::write(b.path().join(".nvmrc"), "20\n").unwrap();
    let (tb, msgs) = start(b.path(), "b", ContainerOptions::default());
    assert!(!msgs.iter().any(|m| m.contains("Installing")), "the second project installed again: {msgs:?}");
    assert!(sh(&tb.0, "node --version").await.starts_with("v20."));

    // With the network off, what's installed still works.
    tb.0.remove(false);
    let (tb, _) = start(b.path(), "b", ContainerOptions { network: Some("none".into()), ..Default::default() });
    assert!(sh(&tb.0, "node --version").await.starts_with("v20."));

    // Pruning keeps what the projects use.
    let gone = tb.0.prune_runtimes(true).unwrap();
    assert!(!gone.iter().any(|d| d.contains("/node/20.") || d.contains("/go/1.22.") || d.contains("/python/3.12.")), "{gone:?}");
    drop(ta);
}

/// Phase 3's packages half: a project needing libpq-dev and
/// protobuf-compiler builds with one line of config.
#[tokio::test]
#[ignore]
async fn a_package_list_is_one_layer() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut profile = Profile::new("urithiru-test", state.path().join("marker"));
    profile.packages = vec!["libpq-dev".into(), "protobuf-compiler".into()];
    let c = Container::new(project.path(), profile).with_engine(engine);
    let t = Throwaway(c);
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    assert!(sh(c, "protoc --version").await.starts_with("libprotoc "));
    assert!(!sh(c, "pkg-config --modversion libpq").await.is_empty());
    let installed = sh(c, "dpkg-query -W -f '${Package} ${Status}\\n' libpq-dev protobuf-compiler").await;
    assert_eq!(installed, "libpq-dev install ok installed\nprotobuf-compiler install ok installed");
}

/// Phase 3's devcontainer half: a repo with a typical devcontainer.json
/// works without changes, once trusted, and is ignored until then.
#[tokio::test]
#[ignore]
async fn a_typical_devcontainer_json_works_once_trusted() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".devcontainer")).unwrap();
    std::fs::write(
        project.path().join(".devcontainer/devcontainer.json"),
        r#"{
          // As a repo would write it.
          "name": "Node app",
          "image": "mcr.microsoft.com/devcontainers/base:trixie",
          "features": {
            "ghcr.io/devcontainers/features/node:1": { "version": "20" },
            "ghcr.io/devcontainers/features/github-cli:1": {},
          },
          "containerEnv": { "APP_ENV": "dev" },
          "remoteEnv": { "PATH": "${containerEnv:PATH}:/workspace/bin" },
          "postCreateCommand": "node --version > /tmp/created",
          "postStartCommand": "echo start >> /tmp/starts",
          "remoteUser": "vscode",
          "forwardPorts": [3000],
        }"#,
    )
    .unwrap();
    let dc = urithiru::devcontainer::load(project.path()).unwrap().unwrap();
    assert!(dc.needs_trust());

    let mut profile = Profile::new("urithiru-test", state.path().join("marker"));
    profile.devcontainer = Some(dc.clone());
    // Untrusted: Urithiru's own base, and the start says why.
    let untrusted = Container::new(project.path(), profile.clone()).with_engine(engine);
    assert!(untrusted.image().starts_with("urithiru-base:"));

    profile.devcontainer_trusted = true;
    let c = Container::new(project.path(), profile).with_engine(engine);
    let t = Throwaway(c);
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    assert!(sh(c, "node --version").await.starts_with("v20."), "the node Feature");
    sh(c, "gh --version").await;
    assert_eq!(sh(c, "echo $APP_ENV").await, "dev");
    assert!(sh(c, "echo $PATH").await.ends_with(":/workspace/bin"));
    assert!(sh(c, "cat /tmp/created").await.starts_with("v20."), "postCreateCommand ran after the Features");
    assert_eq!(sh(c, "cat /tmp/starts").await, "start");
    // A restart runs postStartCommand again, but not postCreateCommand.
    sh(c, "rm /tmp/created").await;
    c.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    assert_eq!(sh(c, "cat /tmp/starts").await, "start\nstart");
    assert!(c.exec("test -e /tmp/created", Duration::from_secs(10), &CancellationToken::new()).await.unwrap().code == Some(1));
}

/// Phase 4's done condition: an agent that isn't Syl asks for protoc
/// mid-session through `urithiru mcp`, gets it within seconds, and is left
/// with a reviewable change to the spec.
#[tokio::test]
#[ignore]
async fn an_agent_adds_protoc_mid_session_over_mcp() {
    use std::io::{BufRead, BufReader, Write};
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("mise.toml"), "[tools]\nnode = \"20\" # LTS\n").unwrap();
    let bin = env!("CARGO_BIN_EXE_urithiru");
    let cli = |args: &[&str]| {
        let out = std::process::Command::new(bin)
            .env("XDG_STATE_HOME", state.path())
            .args(["--project", project.path().to_str().unwrap(), "--prefix", "urithiru-test", "--engine", &engine.to_string(), "--json"])
            .args(args)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    // Removed at the end whatever happens.
    let _cleanup = Throwaway(Container::new(project.path(), Profile::new("urithiru-test", state.path().join("x"))).with_engine(engine));

    cli(&["start"]);
    // Not usable yet. (Its shim may exist from another project; that's
    // not the same as protoc running here.)
    let missing = cli(&["exec", "--", "sh", "-c", "protoc --version >/dev/null 2>&1 && echo yes || echo no"]);
    assert_eq!(missing["stdout"].as_str().unwrap().trim(), "no");

    let mut mcp = std::process::Command::new(bin)
        .env("XDG_STATE_HOME", state.path())
        .args(["--project", project.path().to_str().unwrap(), "--prefix", "urithiru-test", "--engine", &engine.to_string(), "mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let mut stdout = BufReader::new(mcp.stdout.take().unwrap());
    let mut call = |msg: serde_json::Value| {
        writeln!(stdin, "{msg}").unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    call(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "some-agent", "version": "1"}}}));
    let started = std::time::Instant::now();
    let r = call(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "env_add", "arguments": {"name": "protoc"}}}));
    let took = started.elapsed();
    eprintln!("env_add protoc took {took:?}");
    assert_eq!(r["result"]["isError"], false, "{r}");
    let added: serde_json::Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(added["kind"], "tool");
    let version = added["version"].as_str().unwrap().to_string();
    let diff = added["diff"].as_str().unwrap();
    assert!(diff.contains(&format!("+protoc = \"{version}\"")), "{diff}");
    assert!(diff.contains(" node = \"20\" # LTS"), "the rest of mise.toml is kept: {diff}");
    assert!(took < Duration::from_secs(60), "{took:?}");

    let has = cli(&["exec", "protoc --version"]);
    assert!(has["stdout"].as_str().unwrap().starts_with("libprotoc "), "{has}");
    // The project's files aren't changed: the diff is a proposal.
    assert_eq!(std::fs::read_to_string(project.path().join("mise.toml")).unwrap(), "[tools]\nnode = \"20\" # LTS\n");

    // A Debian package goes through apt, and its change is to urithiru.toml.
    let r = call(serde_json::json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "env_add", "arguments": {"name": "tree", "kind": "package"}}}));
    let added: serde_json::Value = serde_json::from_str(r["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(added["kind"], "package", "{r}");
    assert!(added["diff"].as_str().unwrap().contains("+packages = [\"tree\"]"), "{added}");
    cli(&["exec", "tree --version"]);
    drop(stdin);
    mcp.wait().unwrap();

    // A restart keeps the tool switched on.
    cli(&["stop"]);
    cli(&["start"]);
    assert!(cli(&["exec", "protoc --version"])["stdout"].as_str().unwrap().starts_with("libprotoc "));
    let shown = cli(&["env", "show"]);
    assert!(shown["runtimes"]["added_this_session"].to_string().contains("protoc"), "{shown}");
}

/// Phase 5's check: real compilers' and shells' failures are told apart
/// from the code's own, with the env_add that fixes each; following the
/// suggestion makes the build pass.
#[tokio::test]
#[ignore]
async fn env_check_tells_the_environment_from_the_code() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("tls.c"), "#include <openssl/ssl.h>\nint main(void) { return 0; }\n").unwrap();
    std::fs::write(project.path().join("m.c"), "int main(void) { return 0; }\n").unwrap();
    let c = Container::new(project.path(), Profile::new("urithiru-test", state.path().join("marker"))).with_engine(engine);
    let t = Throwaway(c);
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    let cancel = CancellationToken::new();
    let check = |cmd: &'static str| {
        let c = c.clone();
        let cancel = cancel.clone();
        async move {
            let r = c.env_check(cmd, Duration::from_secs(120), &cancel).await.unwrap();
            eprintln!("{cmd}: {} {}", r["status"], r["findings"]);
            r
        }
    };
    let finding = |r: &serde_json::Value| r["findings"][0].clone();

    let r = check("gcc -c tls.c").await;
    assert_eq!(r["status"], "environment");
    assert_eq!(finding(&r)["kind"], "missing_header");
    assert_eq!(finding(&r)["suggestion"]["env_add"]["name"], "libssl-dev");

    let r = check("gcc m.c -lpq -o m").await;
    assert_eq!((r["status"].as_str(), finding(&r)["kind"].as_str()), (Some("environment"), Some("missing_library")));
    assert_eq!(finding(&r)["suggestion"]["env_add"]["name"], "libpq-dev");

    let r = check("pkg-config --cflags libpq").await;
    assert_eq!((r["status"].as_str(), finding(&r)["kind"].as_str()), (Some("environment"), Some("missing_pkgconfig")));

    // Absent, or (if another project put its shim in the shared volume) not
    // switched on here: either way the environment's, and protoc fixes it.
    let r = check("protoc --version").await;
    assert_eq!(r["status"], "environment");
    assert!(["missing_command", "missing_runtime"].contains(&finding(&r)["kind"].as_str().unwrap()), "{r}");
    assert_eq!(finding(&r)["suggestion"]["env_add"]["name"], "protoc");

    let r = check("echo 'assertion failed: 2 != 3' >&2; exit 1").await;
    assert_eq!(r["status"], "code", "{r}");
    assert_eq!(r["findings"], serde_json::json!([]));

    assert_eq!(check("gcc m.c -o m && ./m").await["status"], "passed");

    // Following the suggestion fixes it.
    c.env_add("libssl-dev", urithiru::env::AddKind::Package, &|m| eprintln!("{m}")).unwrap();
    assert_eq!(check("gcc -c tls.c").await["status"], "passed");

    // The CLI's exit code says which: 3 for the environment, 1 for the code.
    let bin = env!("CARGO_BIN_EXE_urithiru");
    let cli = |args: &[&str]| {
        std::process::Command::new(bin)
            .env("XDG_STATE_HOME", state.path())
            .args(["--project", project.path().to_str().unwrap(), "--prefix", "urithiru-test", "--engine", &engine.to_string()])
            .args(args)
            .output()
            .unwrap()
    };
    // The CLI keeps its own marker, so it starts (resumes) the same container first.
    assert!(cli(&["start"]).status.success());
    let out = cli(&["env", "check", "--", "gcc", "m.c", "-lpq"]);
    assert_eq!(out.status.code(), Some(3), "{}", String::from_utf8_lossy(&out.stdout));
    assert!(String::from_utf8_lossy(&out.stdout).contains("urithiru env add libpq-dev --kind package (high)"));
    assert_eq!(cli(&["env", "check", "--", "sh", "-c", "exit 1"]).status.code(), Some(1));
}

/// Phase 5's bake: a project's image with its runtimes inside, saved to a
/// tarball, loaded back, and run with no network and no runtimes volume.
#[tokio::test]
#[ignore]
async fn a_baked_image_runs_offline_without_the_volume() {
    let Some(engine) = engine() else { return };
    let state = tempfile::tempdir().unwrap();
    let files = |dir: &std::path::Path| {
        std::fs::write(dir.join(".nvmrc"), "20\n").unwrap();
        std::fs::write(dir.join("go.mod"), "module example.com/b\n\ngo 1.22\n").unwrap();
    };
    let a = tempfile::tempdir().unwrap();
    files(a.path());
    let bin = env!("CARGO_BIN_EXE_urithiru");
    let cli = |project: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new(bin)
            .env("XDG_STATE_HOME", state.path())
            .args(["--project", project.to_str().unwrap(), "--prefix", "urithiru-test", "--engine", &engine.to_string(), "--json"])
            .args(args)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stdout));
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let engine_cmd = |args: &[&str]| std::process::Command::new(engine.to_string()).args(args).output().unwrap();
    let _a = Throwaway(Container::new(a.path(), Profile::new("urithiru-test", state.path().join("a"))).with_engine(engine));

    let tarball = state.path().join("baked.tar");
    let baked = cli(a.path(), &["env", "bake", "--save", tarball.to_str().unwrap()]);
    let tag = baked["image"].as_str().unwrap().to_string();
    assert!(tag.starts_with("urithiru-test-ready-baked:"), "{tag}");
    assert!(std::fs::metadata(&tarball).unwrap().len() > 1_000_000);

    // As on another machine: the image is gone, then loaded from the file.
    assert!(engine_cmd(&["rmi", "-f", &tag]).status.success());
    let loaded = engine_cmd(&["load", "-i", tarball.to_str().unwrap()]);
    assert!(loaded.status.success(), "{}", String::from_utf8_lossy(&loaded.stderr));

    let b = tempfile::tempdir().unwrap();
    files(b.path());
    let _b = Throwaway(Container::new(b.path(), Profile::new("urithiru-test", state.path().join("b"))).with_engine(engine));
    cli(b.path(), &["--image", &tag, "--network", "none", "start"]);
    let run = |cmd: &str| cli(b.path(), &["exec", cmd])["stdout"].as_str().unwrap().trim().to_string();
    assert!(run("node --version").starts_with("v20."));
    assert!(run("go version").contains("go1.22."));
    let name = urithiru::name_for("urithiru-test", &b.path().canonicalize().unwrap());
    let mounts = String::from_utf8_lossy(&engine_cmd(&["inspect", "--format", "{{json .Mounts}}", &name]).stdout).to_string();
    assert!(!mounts.contains("urithiru-mise"), "no runtimes volume: {mounts}");

    drop(_b);
    let _ = engine_cmd(&["rmi", "-f", &tag]);
}

/// The fixed lifecycle (spec P1, P2, P12; Model/Protocol.lean): two clients
/// starting one project at once end with the same container and neither
/// removes the other's; while sessions are open, fresh is refused and a
/// client with another definition adopts the container; afterwards fresh
/// replaces it.
#[tokio::test]
#[ignore]
async fn sessions_keep_their_container_from_other_clients() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let client = |memory: &str| {
        Container::new(project.path(), Profile::new("urithiru-test", state.path().join("marker")))
            .with_engine(engine)
            .with_options(ContainerOptions { memory: memory.into(), ..Default::default() })
    };
    let _cleanup = Throwaway(client("1g"));
    let id_of = |c: &Container| {
        let out = std::process::Command::new(engine.to_string()).args(["inspect", "--format", "{{.Id}}", c.name()]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    // Two clients at once, as two processes would be.
    let (a, b) = (client("1g"), client("1g"));
    let (ta, tb) = (a.clone(), b.clone());
    let ja = std::thread::spawn(move || ta.start_or_resume(false, &|m| eprintln!("[a] {m}")));
    let jb = std::thread::spawn(move || tb.start_or_resume(false, &|m| eprintln!("[b] {m}")));
    ja.join().unwrap().unwrap();
    jb.join().unwrap().unwrap();
    let id = id_of(&a);
    assert!(!id.is_empty());
    assert!(a.alive() && b.alive());

    // With sessions open: no fresh, and another definition adopts.
    let err = client("1g").start_or_resume(true, &|m| eprintln!("[c] {m}")).unwrap_err().to_string();
    assert!(err.contains("another session is using"), "{err}");
    let msgs = std::sync::Mutex::new(Vec::new());
    let d = client("2g");
    d.start_or_resume(false, &|m| msgs.lock().unwrap().push(m.to_string())).unwrap();
    assert!(msgs.lock().unwrap().iter().any(|m| m.contains("using it as it is")), "{:?}", msgs.lock().unwrap());
    assert_eq!(id_of(&a), id, "the container is the same one");

    // Sessions end; now fresh replaces it.
    drop((a, b, d));
    let e = client("1g");
    // A session's lock can outlive it by a moment, while the process forks
    // (a child holds a copy of each descriptor until it execs).
    let started = (0..200).any(|_| e.start_or_resume(true, &|m| eprintln!("[e] {m}")).is_ok() || {
        std::thread::sleep(Duration::from_millis(10));
        false
    });
    assert!(started, "fresh was still refused after the sessions ended");
    assert_ne!(id_of(&e), id, "fresh made a new container");
}

/// P7: a cancelled or timed-out command leaves nothing running, whether it
/// keeps forking (some children are forked while the cleanup scans) or the
/// cancel comes as the exec starts (the engine may start it after the
/// cleanup ran).
#[tokio::test]
#[ignore]
async fn a_cancelled_command_leaves_nothing_running() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let c = Container::new(project.path(), Profile::new("urithiru-test", state.path().join("marker"))).with_engine(engine);
    let t = Throwaway(c.clone());
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    // Each case's processes run `sleep <n>`, so they can be counted.
    let running = |n: u32| async move {
        let cmd = format!(
            "for f in /proc/[0-9]*/cmdline; do tr '\\0' ' ' < \"$f\" 2>/dev/null; echo; done | grep -c '^sleep {n} ' || true"
        );
        sh(c, &cmd).await
    };

    // A command that forks all the time, in its own session, times out.
    let forker = "setsid sh -c 'while :; do sleep 3001 & sleep 0.01; done' & wait";
    let err = c.exec(forker, Duration::from_secs(2), &CancellationToken::new()).await.unwrap_err();
    assert!(matches!(err, urithiru::ExecError::TimedOut(_)), "{err}");
    assert_eq!(running(3001).await, "0", "the forking command survived its timeout");

    // Cancelled as it starts, many times over.
    for _ in 0..20 {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let err = c.exec("setsid sleep 3002 & wait", Duration::from_secs(60), &cancel).await.unwrap_err();
        assert!(matches!(err, urithiru::ExecError::Cancelled), "{err}");
    }
    // Give a late start time to happen.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(running(3002).await, "0", "a command cancelled as it started is running");
}

/// P10: an out-of-memory kill is reported to the command that was running
/// when it happened, and to one running alongside it, but not to a command
/// that started afterwards (the old shared counter gave it to whichever
/// command asked first).
#[tokio::test]
#[ignore]
async fn an_oom_kill_goes_only_to_commands_that_were_running() {
    let Some(engine) = engine() else { return };
    let project = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let c = Container::new(project.path(), Profile::new("urithiru-test", state.path().join("marker")))
        .with_engine(engine)
        .with_options(ContainerOptions { memory: "256m".into(), ..Default::default() });
    let t = Throwaway(c.clone());
    t.0.start_or_resume(false, &|m| eprintln!("{m}")).unwrap();
    let c = &t.0;
    let probe = c.exec("grep oom_kill /sys/fs/cgroup/memory.events", Duration::from_secs(30), &CancellationToken::new()).await.unwrap();
    if !probe.success() {
        eprintln!("skipped: this engine's container can't read its OOM count: {}", probe.error_text());
        return;
    }
    let none = CancellationToken::new();
    let run = |cmd: &'static str| c.exec(cmd, Duration::from_secs(60), &none);

    // `alongside` runs throughout; `hog` is killed while it runs.
    let alongside = run("sleep 4; exit 1");
    let hog = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        run("python3 -c 'x = bytearray(1 << 30); print(len(x))'").await
    };
    let (alongside, hog) = tokio::join!(alongside, hog);
    let (alongside, hog) = (alongside.unwrap(), hog.unwrap());
    assert!(!hog.success(), "{}", hog.error_text());
    assert!(hog.oom_kills >= 1, "the killed command reports it: {hog:?}");
    assert!(alongside.oom_kills >= 1, "a command running alongside may report it: {alongside:?}");
    assert!(!hog.stderr.contains("URITHIRU_OOM:"), "the wrapper's line is taken off: {:?}", hog.stderr);

    // Started after the kill: it isn't reported.
    let after = run("exit 1").await.unwrap();
    assert_eq!(after.oom_kills, 0, "{after:?}");
}
