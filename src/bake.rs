//! Baking: the project's image with its runtimes built in, for CI,
//! teammates and working offline.
//!
//! A baked image is the image the project's container runs from, plus the
//! runtimes it declares installed into the image's own `/opt/mise` (the
//! same core and aqua tools the shared volume would hold), and its `go.mod`
//! version switched on. It runs without the runtimes volume and without the
//! network: `urithiru start --image TAG`, or `Profile::image_override`.
//! Baking only builds and exports; a baked image is never used unless asked
//! for.
use std::path::Path;

use crate::{input_hash, runtimes, shell_quote, Container, ImageStep, StepBuild};

/// The Containerfile baking `specs` (and the `go.mod` version `go`) into
/// `base`. The install runs with mise online, as the installer container
/// does, and with nothing of the project in the build.
pub fn containerfile(base: &str, specs: &[String], go: Option<&str>) -> String {
    let mut run: Vec<String> = ["env", "MISE_OFFLINE=0", "MISE_YES=1", "MISE_TRUSTED_CONFIG_PATHS=", "URITHIRU_PROJECT=baked", "/bin/bash", "-c"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    run.push(runtimes::INSTALL_SCRIPT.to_string());
    run.push("installer".into());
    run.extend(specs.iter().cloned());
    let config = vec!["/bin/sh".to_string(), "-c".to_string(), runtimes::system_config_script(go)];
    format!(
        "FROM {base}\nUSER root\nRUN {}\nRUN {}\n",
        serde_json::Value::from(run),
        serde_json::Value::from(config)
    )
}

impl Container {
    /// Bake the project's image with its runtimes, and return the tag
    /// (`<image_repo>-baked:<hash>`). The container must be running, since
    /// the runtimes are read in it. A runtime that couldn't be baked in is
    /// reported through `progress`.
    pub fn bake(&self, progress: &dyn Fn(&str)) -> anyhow::Result<String> {
        if !self.alive() {
            anyhow::bail!("the container {} isn't running; start it first", self.name);
        }
        let base = self.image();
        let specs = if self.runtimes_enabled() { self.declared_runtimes() } else { Vec::new() };
        let go = std::fs::read_to_string(self.project_dir.join("go.mod")).ok();
        let go = go.as_deref().and_then(runtimes::go_mod_version);
        let arch = self.arch();
        let mut parts = vec!["baked", base.as_str(), arch.as_str(), go.as_deref().unwrap_or("")];
        parts.extend(specs.iter().map(String::as_str));
        let tag = format!("{}-baked:{}", self.profile.image_repo, input_hash(&parts));
        if self.image_exists(&tag) {
            progress(&format!("{tag} is already baked."));
            return Ok(tag);
        }
        if specs.is_empty() {
            progress("The project declares no runtimes; the baked image is its image as it is.");
        } else {
            progress(&format!("Baking {} into {tag}...", specs.join(", ")));
        }
        let step = ImageStep { tag: tag.clone(), containerfile: containerfile(&base, &specs, go.as_deref()), build: StepBuild::Text };
        self.build_one(&step, progress)?;
        // What didn't make it (a refused backend, a failed download) is
        // missing from the image: say so.
        if !specs.is_empty() {
            let check = format!("bash -c {} check {}", shell_quote(runtimes::CHECK_SCRIPT), specs.iter().map(|s| shell_quote(s)).collect::<Vec<_>>().join(" "));
            let out = self
                .cmd()
                .args(["run", "--rm", "--network=none", &tag, "/bin/sh", "-c", &check])
                .output()?;
            let missing = runtimes::parse_missing(&String::from_utf8_lossy(&out.stdout));
            if !missing.is_empty() {
                progress(&format!("Not in the baked image: {} (not allowed, or the install failed).", missing.join(", ")));
            }
        }
        Ok(tag)
    }

    /// Save an image to a tarball (`docker load` or `podman load` reads it).
    pub fn save_image(&self, tag: &str, file: &Path) -> anyhow::Result<()> {
        let file = file.to_string_lossy();
        self.run_engine(&["save", "-o", &file, tag])
    }

    /// Push an image to a registry as `reference`. Logging in is the
    /// engine's business (`docker login`, `podman login`).
    pub fn push_image(&self, tag: &str, reference: &str) -> anyhow::Result<()> {
        self.run_engine(&["tag", tag, reference])?;
        self.run_engine(&["push", reference])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContainerOptions, Engine, Profile, RunAs};

    #[test]
    fn the_bake_installs_the_specs_and_switches_on_go() {
        let cf = containerfile("demo-ready:abc", &["go@1.22".into(), "node@20".into()], Some("1.22"));
        let mut lines = cf.lines();
        assert_eq!(lines.next(), Some("FROM demo-ready:abc"));
        assert_eq!(lines.next(), Some("USER root"));
        let run: Vec<String> = serde_json::from_str(lines.next().unwrap().strip_prefix("RUN ").unwrap()).unwrap();
        assert_eq!(&run[..5], ["env", "MISE_OFFLINE=0", "MISE_YES=1", "MISE_TRUSTED_CONFIG_PATHS=", "URITHIRU_PROJECT=baked"]);
        assert_eq!(&run[run.len() - 3..], ["installer", "go@1.22", "node@20"]);
        assert!(run.contains(&runtimes::INSTALL_SCRIPT.to_string()), "the same allow-listed installer as the volume");
        assert!(lines.next().unwrap().contains("go = \\\"1.22\\\""));
    }

    #[test]
    fn an_image_override_runs_as_it_is() {
        let mut p = Profile::new("demo", "/m");
        p.packages = vec!["jq".into()];
        p.image_override = Some("demo-ready-baked:123".into());
        assert_eq!(crate::image_plan(&p, "arm64"), ("demo-ready-baked:123".to_string(), vec![]));
        let c = Container::new(Path::new("/nonexistent/proj"), p)
            .with_engine_binary(Engine::Podman, "/nonexistent")
            .with_options(ContainerOptions { run_as: RunAs::Root, ..Default::default() });
        let args = c.run_args("demo-ready-baked:123");
        assert!(!args.iter().any(|a| a.contains("urithiru-mise")), "no runtimes volume: {args:?}");
    }
}
