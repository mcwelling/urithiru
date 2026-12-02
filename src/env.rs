//! A project's environment, as data: what `env show` reports and what
//! `env add` changes. Shared by the CLI and the MCP server.
//!
//! The spec lives in the repo:
//!
//! - **Runtimes** in `mise.toml` (and the files mise reads), which mise
//!   owns.
//! - **System packages** in `urithiru.toml` at the project root, read for
//!   every caller and added to the profile's own list:
//!
//!   ```toml
//!   packages = ["libpq-dev", "protobuf-compiler"]
//!   ```
//!
//! `env add` installs into the running container straight away (a tool
//! through the shared runtimes volume, a Debian package with apt) and
//! returns the change to the spec that would make it permanent, as a diff
//! for the caller to show its user. Until that change is accepted, a
//! recreated container won't have it.
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use toml_edit::{value, Array, DocumentMut, Item, Table};

use crate::{check_packages, runtimes, shell_quote, Container};

/// The project's spec file for system packages.
pub const SPEC_FILE: &str = "urithiru.toml";

/// The packages `urithiru.toml` lists. `Ok(empty)` when there is no file.
pub fn read_spec(project_dir: &Path) -> Result<Vec<String>, String> {
    let path = project_dir.join(SPEC_FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(Vec::new());
    };
    let doc: DocumentMut = text.parse().map_err(|e| format!("{SPEC_FILE}: {e}"))?;
    let Some(item) = doc.get("packages") else {
        return Ok(Vec::new());
    };
    let arr = item.as_array().ok_or_else(|| format!("{SPEC_FILE}: packages must be a list of names"))?;
    let mut out = Vec::new();
    for v in arr {
        out.push(v.as_str().ok_or_else(|| format!("{SPEC_FILE}: packages must be strings"))?.to_string());
    }
    check_packages(&out).map_err(|e| format!("{SPEC_FILE}: {e}"))?;
    Ok(out)
}

/// `urithiru.toml` with `package` added to `packages`, keeping the rest of
/// the file as written.
pub fn spec_with_package(text: Option<&str>, package: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.unwrap_or("").parse().map_err(|e| format!("{SPEC_FILE}: {e}"))?;
    let arr = doc.entry("packages").or_insert(Item::Value(Array::new().into()));
    let arr = arr.as_array_mut().ok_or_else(|| format!("{SPEC_FILE}: packages must be a list"))?;
    if !arr.iter().any(|v| v.as_str() == Some(package)) {
        arr.push(package);
    }
    Ok(doc.to_string())
}

/// `mise.toml` with `tool = "version"` under `[tools]`, keeping the rest of
/// the file as written.
pub fn mise_toml_with_tool(text: Option<&str>, tool: &str, version: &str) -> Result<String, String> {
    let mut doc: DocumentMut = text.unwrap_or("").parse().map_err(|e| format!("mise.toml: {e}"))?;
    let tools = doc.entry("tools").or_insert(Item::Table(Table::new()));
    let tools = tools.as_table_like_mut().ok_or_else(|| "mise.toml: [tools] must be a table".to_string())?;
    tools.insert(tool, value(version));
    Ok(doc.to_string())
}

/// A unified diff of `old` to `new` for `name`, enough for a reviewer: the
/// whole file as context, which for a small spec file is the clearest.
pub fn diff(name: &str, old: Option<&str>, new: &str) -> String {
    let old_lines: Vec<&str> = old.map(|o| o.lines().collect()).unwrap_or_default();
    let new_lines: Vec<&str> = new.lines().collect();
    // Longest common subsequence, fine for files of a few dozen lines.
    let (n, m) = (old_lines.len(), new_lines.len());
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old_lines[i] == new_lines[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let from = if old.is_some() { format!("a/{name}") } else { "/dev/null".to_string() };
    let mut out = format!("--- {from}\n+++ b/{name}\n@@ -{},{} +{},{} @@\n", usize::from(n > 0), n, usize::from(m > 0), m);
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && old_lines[i] == new_lines[j] {
            out.push_str(&format!(" {}\n", old_lines[i]));
            i += 1;
            j += 1;
        } else if j < m && (i == n || lcs[i][j + 1] >= lcs[i + 1][j]) {
            out.push_str(&format!("+{}\n", new_lines[j]));
            j += 1;
        } else {
            out.push_str(&format!("-{}\n", old_lines[i]));
            i += 1;
        }
    }
    out
}

/// What `env add` was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    /// A tool from mise's registry if it has one (core or aqua), else a
    /// Debian package.
    Auto,
    Tool,
    Package,
}

impl AddKind {
    pub fn parse(s: &str) -> Option<AddKind> {
        match s {
            "auto" => Some(AddKind::Auto),
            "tool" => Some(AddKind::Tool),
            "package" => Some(AddKind::Package),
            _ => None,
        }
    }
}

/// What `env add` did, and the spec change that would keep it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// `"tool"` or `"package"`.
    pub kind: &'static str,
    pub name: String,
    /// The installed version, for a tool.
    pub version: Option<String>,
    /// The spec file the change is for.
    pub file: PathBuf,
    /// Its contents with the change.
    pub new_text: String,
    /// The change, as a unified diff.
    pub diff: String,
}

impl Added {
    pub fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "name": self.name,
            "version": self.version,
            "file": self.file,
            "diff": self.diff,
            "note": "Installed in this container now. Apply the diff to keep it: until then a recreated container won't have it.",
        })
    }
}

impl Container {
    /// The project's environment: images, packages, runtimes (declared, and
    /// which are installed, when the container is running), the
    /// devcontainer, and whether the container is running.
    pub fn env_show(&self) -> Value {
        let alive = self.alive();
        let (runtimes, missing) = if alive && self.runtimes_enabled() {
            let specs = self.declared_runtimes();
            let missing = self.missing_runtimes(&specs);
            (specs, missing)
        } else {
            (Vec::new(), Vec::new())
        };
        let added: Vec<String> = if alive {
            self.exec_sync(&format!("cat {} 2>/dev/null", runtimes::ADDED))
                .map(|o| o.stdout.lines().map(str::to_string).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let dc = self.profile.devcontainer.as_ref().map(|d| {
            json!({
                "file": d.file,
                "in_use": self.profile.active_devcontainer().is_some(),
                "needs_trust": d.needs_trust(),
                "ignored": d.ignored,
            })
        });
        json!({
            "project": self.project_dir,
            "container": self.name,
            "engine": self.engine().to_string(),
            "running": alive,
            "image": self.image(),
            "packages": crate::normalized_packages(&self.profile.packages),
            "spec_error": self.spec_error,
            "runtimes": {
                "enabled": self.runtimes_enabled(),
                "declared": runtimes,
                "missing": missing,
                "added_this_session": added,
            },
            "devcontainer": dc,
        })
    }

    /// Install `name` into the running container now, and propose the spec
    /// change that keeps it. With [`AddKind::Auto`], a tool from mise's
    /// registry (core or aqua backends) is preferred to a Debian package:
    /// it arrives in seconds, checksummed, without apt.
    pub fn env_add(&self, name: &str, kind: AddKind, progress: &dyn Fn(&str)) -> anyhow::Result<Added> {
        if !self.alive() {
            anyhow::bail!("the container {} isn't running; start it first", self.name);
        }
        let as_tool = match kind {
            AddKind::Package => None,
            _ => self.allowed_tool_backend(name),
        };
        match (kind, as_tool) {
            (AddKind::Tool, None) => anyhow::bail!("{name} isn't a tool Urithiru installs (mise core or aqua)"),
            (_, Some(_)) => self.add_tool(name, progress),
            (_, None) => self.add_package(name, progress),
        }
    }

    /// The tool's backend when it's one the installer allows.
    fn allowed_tool_backend(&self, name: &str) -> Option<String> {
        if !self.runtimes_enabled() || !runtimes::is_tool_name(name) {
            return None;
        }
        let out = self.exec_sync(&format!("mise tool {} --backend 2>/dev/null | head -n 1", shell_quote(name))).ok()?;
        let backend = out.stdout.trim().to_string();
        let allowed = (backend.starts_with("core:") || backend.starts_with("aqua:")) && backend != "core:rust";
        allowed.then_some(backend)
    }

    fn add_tool(&self, name: &str, progress: &dyn Fn(&str)) -> anyhow::Result<Added> {
        let spec = runtimes::spec(name, "latest");
        let mut specs = self.declared_runtimes();
        specs.push(spec.clone());
        specs.sort();
        specs.dedup();
        progress(&format!("Installing {spec} into the shared runtimes..."));
        let report = runtimes::parse_install(&self.run_installer(&specs, false)?);
        if let Some((_, why)) = report.failed.iter().chain(&report.skipped).find(|(s, _)| *s == spec) {
            anyhow::bail!("installing {spec} failed: {why}");
        }
        let out = self.exec_sync(&format!("mise latest --installed {}", shell_quote(name)))?;
        let version = out.stdout.trim().to_string();
        if !runtimes::is_tool_version(&version) {
            anyhow::bail!("{name} installed, but mise reports no version for it ({})", out.error_text());
        }
        // Switch it on in this container: a line kept beside mise's system
        // config, which every start rewrites with it included.
        let line = format!("\"{name}\" = \"{version}\"");
        let script = format!(
            "mkdir -p /etc/mise && (grep -qxF {l} {f} 2>/dev/null || echo {l} >> {f})",
            l = shell_quote(&line),
            f = runtimes::ADDED
        );
        let _ = self.cmd().args(["exec", "--user", "0", &self.name, "/bin/sh", "-c", &script]).output();
        self.apply_go_mod();

        let file = self.project_dir.join("mise.toml");
        let old = std::fs::read_to_string(&file).ok();
        let new_text = mise_toml_with_tool(old.as_deref(), name, &version).map_err(anyhow::Error::msg)?;
        Ok(Added {
            kind: "tool",
            name: name.to_string(),
            version: Some(version),
            diff: diff("mise.toml", old.as_deref(), &new_text),
            file,
            new_text,
        })
    }

    fn add_package(&self, name: &str, progress: &dyn Fn(&str)) -> anyhow::Result<Added> {
        check_packages(&[name.to_string()]).map_err(anyhow::Error::msg)?;
        progress(&format!("Installing the Debian package {name}..."));
        let script = format!(
            "export DEBIAN_FRONTEND=noninteractive; apt-get update -qq && apt-get install -y -qq --no-install-recommends -- {} ; s=$?; rm -rf /var/lib/apt/lists/*; exit $s",
            shell_quote(name)
        );
        let out = self.cmd().args(["exec", "--user", "0", &self.name, "/bin/sh", "-c", &script]).stdin(std::process::Stdio::null()).output()?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_string();
            anyhow::bail!("apt couldn't install {name}: {last}");
        }
        let file = self.project_dir.join(SPEC_FILE);
        let old = std::fs::read_to_string(&file).ok();
        let new_text = spec_with_package(old.as_deref(), name).map_err(anyhow::Error::msg)?;
        Ok(Added {
            kind: "package",
            name: name.to_string(),
            version: None,
            diff: diff(SPEC_FILE, old.as_deref(), &new_text),
            file,
            new_text,
        })
    }

    /// Stop the container, keeping it (and everything in it) for the next
    /// start.
    pub fn stop(&self) -> anyhow::Result<()> {
        self.run_engine(&["stop", "-t", "5", &self.name])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_spec_file_is_read_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_spec(dir.path()), Ok(vec![]));
        std::fs::write(dir.path().join(SPEC_FILE), "# deps\npackages = [\"libpq-dev\", \"protobuf-compiler\"]\n").unwrap();
        assert_eq!(read_spec(dir.path()).unwrap(), ["libpq-dev", "protobuf-compiler"]);
        std::fs::write(dir.path().join(SPEC_FILE), "packages = [\"-oAPT::x=1\"]\n").unwrap();
        assert!(read_spec(dir.path()).unwrap_err().contains("not Debian package names"));
        std::fs::write(dir.path().join(SPEC_FILE), "packages = \"jq\"\n").unwrap();
        assert!(read_spec(dir.path()).is_err());
    }

    #[test]
    fn adding_keeps_the_rest_of_the_file() {
        let spec = "# System packages for this repo\npackages = [\"libpq-dev\"] # needed by psycopg\n";
        let new = spec_with_package(Some(spec), "protobuf-compiler").unwrap();
        assert!(new.starts_with("# System packages for this repo\n"), "{new}");
        assert!(new.contains("\"libpq-dev\", \"protobuf-compiler\"]"), "{new}");
        assert!(new.contains("# needed by psycopg"), "{new}");
        assert_eq!(spec_with_package(Some(&new), "protobuf-compiler").unwrap(), new, "no repeats");
        assert_eq!(spec_with_package(None, "jq").unwrap(), "packages = [\"jq\"]\n");

        let mise = "[env]\nA = \"1\"\n\n[tools]\nnode = \"20\" # LTS\n";
        let new = mise_toml_with_tool(Some(mise), "protoc", "29.3").unwrap();
        assert!(new.contains("node = \"20\" # LTS\nprotoc = \"29.3\"\n"), "{new}");
        assert!(new.starts_with("[env]\nA = \"1\"\n"), "{new}");
        assert_eq!(mise_toml_with_tool(None, "protoc", "29.3").unwrap(), "[tools]\nprotoc = \"29.3\"\n");
    }

    #[test]
    fn diffs_show_the_added_line() {
        let d = diff("mise.toml", Some("[tools]\nnode = \"20\"\n"), "[tools]\nnode = \"20\"\nprotoc = \"29.3\"\n");
        assert_eq!(d, "--- a/mise.toml\n+++ b/mise.toml\n@@ -1,2 +1,3 @@\n [tools]\n node = \"20\"\n+protoc = \"29.3\"\n");
        let d = diff(SPEC_FILE, None, "packages = [\"jq\"]\n");
        assert_eq!(d, "--- /dev/null\n+++ b/urithiru.toml\n@@ -0,0 +1,1 @@\n+packages = [\"jq\"]\n");
    }

    #[test]
    fn kinds_parse() {
        assert_eq!(AddKind::parse("tool"), Some(AddKind::Tool));
        assert_eq!(AddKind::parse("apt"), None);
    }
}
