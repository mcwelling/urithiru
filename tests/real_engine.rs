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
