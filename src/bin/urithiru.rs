//! `urithiru`: one project's container from the command line, for any
//! harness. Every command takes `--json` for machine-readable output;
//! progress goes to stderr.
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use urithiru::env::AddKind;
use urithiru::{devcontainer, Container, ContainerOptions, Engine, Profile, RunAs};

const USAGE: &str = "\
urithiru: per-project containers for coding agents

Usage: urithiru [options] <command>

Commands:
  start [--fresh]        Start or resume the project's container
  stop                   Stop it, keeping it for the next start
  exec [--timeout S] -- CMD...
                         Run a command in it (one argument is a shell string)
  env show               What the container has: image, packages, runtimes
  env build              Build the project's image without starting anything
  env check [--timeout S] -- CMD...
                         Run a build or test command and say whether a failure
                         is the environment's or the code's (exit 0 passed,
                         1 code, 3 environment, 4 timed out)
  env add NAME [--kind auto|tool|package]
                         Install a tool or Debian package now; prints the
                         spec change (diff) that would keep it
  env prune [--dry-run]  Remove runtimes no project has used in 90 days
  env bake [--save FILE] [--push REF]
                         Build the project's image with its runtimes inside
                         (starting the container if needed), and save it to
                         a tarball or push it. Run it with --image.
  mcp                    Serve env_show and env_add over MCP (stdio)

Options:
  --project DIR          The project (default: the current directory)
  --prefix NAME          Container name prefix (default: urithiru)
  --engine podman|docker Engine (default: URITHIRU_ENGINE, else whichever runs)
  --memory SIZE          Memory limit, or auto (default)
  --cpus N               CPU limit
  --network none         No network
  --run-as auto|root|host
  --trust-devcontainer   Run the project's devcontainer.json scripts
  --image REF            Run this image as it is (a baked one): no build, no
                         runtimes volume
  --json                 Machine-readable output
";

#[derive(Debug)]
struct Args {
    project: PathBuf,
    prefix: String,
    engine: Option<Engine>,
    options: ContainerOptions,
    trust_devcontainer: bool,
    image: Option<String>,
    json: bool,
    command: Vec<String>,
}

fn parse(argv: Vec<String>) -> Result<Args, String> {
    let mut a = Args {
        project: std::env::current_dir().map_err(|e| e.to_string())?,
        prefix: "urithiru".into(),
        engine: None,
        options: ContainerOptions::default(),
        trust_devcontainer: false,
        image: None,
        json: false,
        command: Vec::new(),
    };
    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--project" => a.project = PathBuf::from(value("--project")?),
            "--prefix" => a.prefix = value("--prefix")?,
            "--engine" => {
                let v = value("--engine")?;
                a.engine = Some(Engine::parse(&v).ok_or(format!("unknown engine {v}"))?);
            }
            "--memory" => a.options.memory = value("--memory")?,
            "--cpus" => a.options.cpus = Some(value("--cpus")?),
            "--network" => a.options.network = Some(value("--network")?),
            "--run-as" => {
                let v = value("--run-as")?;
                a.options.run_as = RunAs::parse(&v).ok_or(format!("unknown --run-as {v}"))?;
            }
            "--trust-devcontainer" => a.trust_devcontainer = true,
            "--image" => a.image = Some(value("--image")?),
            "--json" => a.json = true,
            "-h" | "--help" => return Err(String::new()),
            _ if a.command.is_empty() && arg.starts_with('-') => return Err(format!("unknown option {arg}")),
            _ => {
                // The command and everything after it.
                a.command.push(arg);
                a.command.extend(it.by_ref());
            }
        }
    }
    if a.command.is_empty() {
        return Err(String::new());
    }
    Ok(a)
}

/// Where Urithiru keeps host-side state for the CLI: outside the project, so
/// nothing in the container can change it (spec A14).
fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir)
        .join("urithiru")
}

fn container(a: &Args) -> Result<Container, String> {
    let project = a.project.canonicalize().map_err(|e| format!("{}: {e}", a.project.display()))?;
    let name = urithiru::name_for(&a.prefix, &project);
    let mut profile = Profile::new(&a.prefix, state_dir().join(format!("{name}.id")));
    match devcontainer::load(&project) {
        Ok(dc) => profile.devcontainer = dc,
        Err(e) => eprintln!("[urithiru] {e}; using Urithiru's own base"),
    }
    profile.devcontainer_trusted = a.trust_devcontainer;
    profile.image_override = a.image.clone();
    let c = Container::new(&project, profile).with_options(a.options.clone());
    Ok(match a.engine {
        Some(e) => c.with_engine(e),
        None => c,
    })
}

fn progress(m: &str) {
    eprintln!("[urithiru] {m}");
}

/// Print `v` as JSON, or `human` otherwise.
fn emit(json: bool, v: &Value, human: &str) {
    if json {
        println!("{v}");
    } else if !human.is_empty() {
        println!("{human}");
    }
}

fn run(a: Args) -> Result<ExitCode, String> {
    let c = container(&a)?;
    let cmd: Vec<&str> = a.command.iter().map(String::as_str).collect();
    let err = |e: anyhow::Error| e.to_string();
    match cmd.as_slice() {
        ["start", rest @ ..] => {
            let fresh = rest.contains(&"--fresh");
            c.start_or_resume(fresh, &progress).map_err(err)?;
            emit(a.json, &json!({"container": c.name(), "image": c.image(), "running": true}), &format!("{} is running", c.name()));
        }
        ["stop"] => {
            c.stop().map_err(err)?;
            emit(a.json, &json!({"container": c.name(), "running": false}), &format!("{} stopped", c.name()));
        }
        ["exec", rest @ ..] => return exec(&c, rest, a.json),
        ["env", "check", rest @ ..] => return check(&c, rest, a.json),
        ["env", "show"] => {
            let v = c.env_show();
            emit(a.json, &v, &serde_json::to_string_pretty(&v).unwrap_or_default());
        }
        ["env", "build"] => {
            let image = c.build_image(&progress).map_err(err)?;
            emit(a.json, &json!({"image": image}), &image);
        }
        ["env", "add", name, rest @ ..] => {
            let kind = match rest {
                [] => AddKind::Auto,
                ["--kind", k] => AddKind::parse(k).ok_or(format!("--kind must be auto, tool or package, not {k}"))?,
                _ => return Err(format!("unexpected: {}", rest.join(" "))),
            };
            let added = c.env_add(name, kind, &progress).map_err(err)?;
            let human = format!(
                "Installed {} {}{} in {}.\nTo keep it, apply this to {}:\n\n{}",
                added.kind,
                added.name,
                added.version.as_deref().map(|v| format!(" {v}")).unwrap_or_default(),
                c.name(),
                added.file.display(),
                added.diff
            );
            emit(a.json, &added.to_json(), &human);
        }
        ["env", "bake", rest @ ..] => {
            let (mut save, mut push) = (None, None);
            let mut it = rest.iter();
            while let Some(arg) = it.next() {
                match *arg {
                    "--save" => save = Some(it.next().ok_or("--save needs a file")?.to_string()),
                    "--push" => push = Some(it.next().ok_or("--push needs a reference")?.to_string()),
                    other => return Err(format!("unexpected: {other}")),
                }
            }
            if a.image.is_some() {
                return Err("env bake builds from the project, not from --image".into());
            }
            if !c.alive() {
                c.start_or_resume(false, &progress).map_err(err)?;
            }
            let tag = c.bake(&progress).map_err(err)?;
            if let Some(file) = &save {
                progress(&format!("Saving {tag} to {file}..."));
                c.save_image(&tag, std::path::Path::new(file)).map_err(err)?;
            }
            if let Some(reference) = &push {
                progress(&format!("Pushing {tag} as {reference}..."));
                c.push_image(&tag, reference).map_err(err)?;
            }
            let human = format!("{tag}\nRun it with: urithiru --image {tag} start");
            emit(a.json, &json!({"image": tag, "saved": save, "pushed": push}), &human);
        }
        ["env", "prune", rest @ ..] => {
            let dry = rest.contains(&"--dry-run");
            let gone = c.prune_runtimes(dry).map_err(err)?;
            let verb = if dry { "Would remove" } else { "Removed" };
            let human = if gone.is_empty() { "Nothing to remove.".to_string() } else { format!("{verb}:\n  {}", gone.join("\n  ")) };
            emit(a.json, &json!({"dry_run": dry, "removed": gone}), &human);
        }
        ["mcp"] => {
            let stdin = std::io::stdin();
            urithiru::mcp::serve(&c, stdin.lock(), std::io::stdout()).map_err(|e| e.to_string())?;
        }
        _ => return Err(format!("unknown command: {}\n\n{USAGE}", a.command.join(" "))),
    }
    Ok(ExitCode::SUCCESS)
}

fn check(c: &Container, rest: &[&str], json: bool) -> Result<ExitCode, String> {
    let (timeout, rest) = match rest {
        ["--timeout", s, rest @ ..] => (s.parse::<u64>().map_err(|_| format!("--timeout {s}: not a number of seconds"))?, rest),
        _ => (600, rest),
    };
    let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
    let script = match rest {
        [] => return Err("env check needs a command".into()),
        [one] => one.to_string(),
        many => many.iter().map(|a| urithiru::shell_quote(a)).collect::<Vec<_>>().join(" "),
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let r = rt
        .block_on(c.env_check(&script, Duration::from_secs(timeout), &CancellationToken::new()))
        .map_err(|e| e.to_string())?;
    let status = r["status"].as_str().unwrap_or("").to_string();
    if json {
        println!("{r}");
    } else {
        let mut out = status.clone();
        if let Some(code) = r["exit_code"].as_i64() {
            out.push_str(&format!(" (exit {code})"));
        }
        for f in r["findings"].as_array().into_iter().flatten() {
            out.push_str(&format!("\n  {}: {}", f["kind"].as_str().unwrap_or(""), f["what"].as_str().unwrap_or("")));
            if let Some(s) = f["suggestion"].as_object() {
                out.push_str(&format!(
                    "  → urithiru env add {} --kind {} ({})",
                    s["env_add"]["name"].as_str().unwrap_or(""),
                    s["env_add"]["kind"].as_str().unwrap_or("auto"),
                    s["confidence"].as_str().unwrap_or("")
                ));
            }
        }
        if let Some(note) = r["note"].as_str() {
            out.push_str(&format!("\n  {note}"));
        }
        println!("{out}");
    }
    Ok(ExitCode::from(match status.as_str() {
        "passed" => 0,
        "code" => 1,
        "environment" => 3,
        "timed_out" => 4,
        _ => 2,
    }))
}

fn exec(c: &Container, rest: &[&str], json: bool) -> Result<ExitCode, String> {
    let (timeout, rest) = match rest {
        ["--timeout", s, rest @ ..] => (s.parse::<u64>().map_err(|_| format!("--timeout {s}: not a number of seconds"))?, rest),
        _ => (600, rest),
    };
    let rest = rest.strip_prefix(&["--"]).unwrap_or(rest);
    let script = match rest {
        [] => return Err("exec needs a command".into()),
        [one] => one.to_string(),
        many => many.iter().map(|a| urithiru::shell_quote(a)).collect::<Vec<_>>().join(" "),
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
    let out = rt
        .block_on(c.exec(&script, Duration::from_secs(timeout), &CancellationToken::new()))
        .map_err(|e| e.to_string())?;
    if json {
        println!("{}", json!({"stdout": out.stdout, "stderr": out.stderr, "code": out.code}));
    } else {
        print!("{}", out.stdout);
        eprint!("{}", out.stderr);
    }
    Ok(ExitCode::from(out.code.map_or(1, |c| c.clamp(0, 255) as u8)))
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse(argv) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("urithiru: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let json = a.json;
    match run(a) {
        Ok(code) => code,
        Err(e) => {
            if json {
                println!("{}", json!({"error": e}));
            } else {
                eprintln!("urithiru: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn args(s: &str) -> Result<Args, String> {
        parse(s.split_whitespace().map(String::from).collect())
    }

    #[test]
    fn options_come_before_the_command_and_everything_after_is_its() {
        let a = args("--project /tmp --engine docker --json --network none env add protoc --kind tool").unwrap();
        assert_eq!(a.project, Path::new("/tmp"));
        assert_eq!(a.engine, Some(Engine::Docker));
        assert!(a.json);
        assert_eq!(a.options.network.as_deref(), Some("none"));
        assert_eq!(a.command, ["env", "add", "protoc", "--kind", "tool"]);
        let a = args("exec -- ls --json").unwrap();
        assert!(!a.json, "flags after the command are the command's");
        assert_eq!(a.command, ["exec", "--", "ls", "--json"]);
        assert!(args("--engine lxc start").unwrap_err().contains("lxc"));
        assert!(args("--bogus start").unwrap_err().contains("--bogus"));
        assert_eq!(args("").err().as_deref(), Some(""), "no command prints the usage");
    }

    #[test]
    fn state_lives_outside_the_project() {
        assert!(state_dir().ends_with("urithiru"));
    }
}
