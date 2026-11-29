# Urithiru

Per-project Podman or Docker containers for coding agents.

Urithiru starts, resumes and removes one container per project and runs commands in it, with timeouts, cancellation that really stops what a command started, memory and CPU sizing, and out-of-memory detection. It knows nothing about agents, models or terminals, so any agent harness can use it.

It began as the container layer of [Syl](https://github.com/mcwelling/Sylphrena) and is shared with Bondsmith, a desktop app that hosts many agents. The name is the tower in Brandon Sanderson's *Stormlight Archive* that houses every order of Radiants, which is what this is meant to do for agents.

## Status

Early. The library is what Syl uses in production. The toolchain work (giving each project the right languages and libraries) is planned; see [docs/roadmap.html](docs/roadmap.html).

## Use

```toml
[dependencies]
urithiru = { git = "https://github.com/mcwelling/urithiru" }
```

```rust
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use urithiru::{Container, ContainerOptions, Mount, Profile};

let project = std::path::Path::new("/path/to/project");
let mut profile = Profile::new("my-agent", project.join(".my-agent/container-id"));
profile.setup = Some("apt-get update -qq && apt-get install -y ripgrep".into());
profile.mounts.push(Mount::read_only(project.join(".my-agent"), "/workspace/.my-agent"));

let container = Container::new(project, profile).with_options(ContainerOptions::default());
container.start_or_resume(false, &|msg| eprintln!("{msg}"))?;

let out = container.exec("cargo test", Duration::from_secs(600), &CancellationToken::new()).await?;
println!("{}", out.stdout);
```

## What a profile sets

| Field | Meaning |
|---|---|
| `name_prefix` | Containers are named `<prefix>-<first 10 hex of SHA-256(project path)>`. |
| `base_image` | Image the first start runs from. |
| `setup` | Shell command run once on the base image. The result is committed as `baked_image`, and later first starts use that. |
| `mounts` | Extra bind mounts. The project is always mounted read-write at `/workspace`; a read-only mount inside it (a state directory, say) lays over the project's copy. |
| `env` | `NAME=value` variables for the container. |
| `after_start` | Commands run after every start or resume (copying keys, setting a git identity). Failures are ignored. |
| `options_label` | Label recording the memory, CPU and network options, so a change recreates the container. |
| `marker` | File holding the id of the container last started, so a leftover container with the same name is replaced instead of reused. |
| `legacy_name` | An older container name to remove when it holds this project. |

## How commands run

- Each command gets `URITHIRU_EXEC=<tag>` in its environment. On a timeout or cancel, every process in the container with that tag is killed, including ones that left the command's process group (`setsid`, test harnesses, background servers). Each command also runs under `timeout -s KILL` in the container as a backstop.
- stdout and stderr are drained together, so a chatty command can't deadlock on a full pipe.
- `memory = "auto"` gives the container 75% of what the engine has (its VM's, on macOS), and `CARGO_BUILD_JOBS`, `MAKEFLAGS` and `CMAKE_BUILD_PARALLEL_LEVEL` are set so parallel builds fit in that memory.

## Engines

Urithiru drives Podman or Docker through their command lines. Docker covers OrbStack, Colima and Rancher Desktop too, since they provide a `docker` command. Without a choice, it uses `URITHIRU_ENGINE` (`podman` or `docker`) if set, else whichever of Podman and Docker is running, checked in that order. Callers can pick one with `Container::with_engine`.

Rootless Podman is the best sandbox: root in the container is your own user on the host. Rootless Docker is the same. Docker Desktop and OrbStack run containers in a VM, which is also fine.

Rootful Docker on Linux is not. Files the agent writes in the project end up owned by root, and escaping the container gives root on the host. Urithiru says so when it starts a container there. Running as your own uid instead is planned; see the roadmap.

## Requirements

Podman 4 or later, or Docker 20.10 or later. On macOS and Windows, a running `podman machine` or Docker Desktop (or OrbStack, Colima).

## License

MIT
