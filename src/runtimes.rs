//! Runtimes through mise: what a project declares, and the scripts the
//! installer container runs.
//!
//! The split keeps project code away from the shared volume:
//!
//! - **The agent container** (where the project's code runs anyway) asks mise
//!   what the project declares, offline: `mise ls --current --json`, plus
//!   `go.mod`, which this mise doesn't read and Urithiru reads on the host.
//! - **The installer container** gets only plain specs (`node@20`), never
//!   the project's files. It installs through mise's core tools and the
//!   aqua registry (which checks checksums) only, and records which install
//!   directories the project uses, for pruning.
//! - **The volume** is mounted read-only into agent containers.

/// Named volume holding every installed runtime.
pub const MISE_VOLUME: &str = "urithiru-mise";
/// Where it is mounted, in agent containers (read-only) and the installer.
pub const MISE_DIR: &str = "/opt/mise";
/// Usage records older than this many days don't keep a runtime from
/// being pruned.
pub const USAGE_DAYS: u32 = 90;
/// How often a project's usage record is refreshed even when nothing new
/// needs installing.
pub const REFRESH_SECS: u64 = 7 * 24 * 3600;

/// One tool a project declares, as a mise spec: `node@20`, `jq@latest`.
pub fn spec(tool: &str, version: &str) -> String {
    format!("{tool}@{version}")
}

/// Specs from `mise ls --current --json` run offline in the project's
/// container. Rust is left out: rustup manages it (it reads
/// `rust-toolchain.toml` itself), and mise would install it outside the
/// volume.
pub fn parse_current(json: &str) -> Vec<String> {
    let Ok(serde_json::Value::Object(tools)) = serde_json::from_str::<serde_json::Value>(json.trim()) else {
        return Vec::new();
    };
    let mut specs = Vec::new();
    for (tool, entries) in tools {
        if tool == "rust" || tool == "core:rust" {
            continue;
        }
        for e in entries.as_array().into_iter().flatten() {
            let requested = e["requested_version"].as_str().or_else(|| e["version"].as_str());
            if let Some(v) = requested.filter(|v| !v.is_empty() && *v != "system") {
                specs.push(spec(&tool, v));
            }
        }
    }
    specs
}

/// The Go version a `go.mod` asks for: its `toolchain go1.22.3` line if
/// present, else its `go 1.22` line.
pub fn go_mod_version(text: &str) -> Option<String> {
    let mut go = None;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        if let Some(v) = line.strip_prefix("toolchain ") {
            let v = v.trim().trim_start_matches("go");
            if is_version(v) {
                return Some(v.to_string());
            }
        } else if let Some(v) = line.strip_prefix("go ") {
            let v = v.trim();
            if is_version(v) {
                go = Some(v.to_string());
            }
        }
    }
    go
}

/// Run as root in the agent container: writes mise's system config with
/// the `go.mod` version, or removes it when there is none. The version has
/// passed [`go_mod_version`], so it is only digits and dots.
pub fn system_config_script(go: Option<&str>) -> String {
    let go = match go.filter(|v| is_version(v)) {
        Some(v) => format!(" printf 'go = \"{v}\"\\n';"),
        None => String::new(),
    };
    format!("mkdir -p /etc/mise && {{ printf '[tools]\\n';{go} cat {ADDED} 2>/dev/null || true; }} > /etc/mise/config.toml")
}

/// Tools `env add` switched on in a container, one `"tool" = "version"`
/// line each, kept beside mise's system config so they survive the rewrite
/// above on every start. Until the proposed change to `mise.toml` is
/// accepted, they live only in this container.
pub const ADDED: &str = "/etc/mise/urithiru-added";

/// Whether `s` is safe as a tool name in a TOML key and a shell argument:
/// `protoc`, `aqua:bufbuild/buf`, `npm:@scope/pkg` aren't all allowed
/// backends, but they are well-formed names.
pub fn is_tool_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.chars().all(|c| c.is_ascii_alphanumeric() || ":/@._-".contains(c)) && !s.starts_with('-')
}

/// Whether `s` is a version mise could have printed: `29.3`, `1.7.1-rc1`.
pub fn is_tool_version(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || ".+_-".contains(c))
}

fn is_version(v: &str) -> bool {
    !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '.') && v.starts_with(|c: char| c.is_ascii_digit())
}

/// Everything a project declares: mise's report plus `go.mod` when mise
/// named no Go. Sorted and without repeats.
pub fn project_specs(mise_json: &str, go_mod: Option<&str>) -> Vec<String> {
    let mut specs = parse_current(mise_json);
    let has_go = specs.iter().any(|s| s.starts_with("go@") || s.starts_with("core:go@"));
    if !has_go {
        if let Some(v) = go_mod.and_then(go_mod_version) {
            specs.push(spec("go", &v));
        }
    }
    specs.sort();
    specs.dedup();
    specs
}

/// Run in the agent container with the specs as arguments: prints
/// `have <spec>` or `miss <spec>` for each, offline.
pub const CHECK_SCRIPT: &str = r#"for s in "$@"; do if mise where "$s" >/dev/null 2>&1; then echo "have $s"; else echo "miss $s"; fi; done"#;

/// The specs `CHECK_SCRIPT` reported missing.
pub fn parse_missing(out: &str) -> Vec<String> {
    out.lines().filter_map(|l| l.strip_prefix("miss ")).map(|s| s.trim().to_string()).collect()
}

/// Run in the installer container, as root, with the volume mounted
/// read-write, `URITHIRU_PROJECT` set and the specs as arguments. For each
/// spec: refuse backends other than core and aqua (and Rust), install it if
/// missing, and record its install directory. Prints one line per spec:
/// `have`, `installed`, `skip <spec> <why>` or `fail <spec> <why>`.
pub const INSTALL_SCRIPT: &str = r#"set -u
usage_dir=/opt/mise/urithiru/usage
mkdir -p "$usage_dir"
used=$(mktemp)
for s in "$@"; do
  tool=${s%@*}
  backend=$(mise tool "$tool" --backend 2>/dev/null | head -n 1)
  case "$backend" in
    core:rust) echo "skip $s rust is managed by rustup"; continue ;;
    core:*|aqua:*) ;;
    *) echo "skip $s its backend (${backend:-unknown}) is not core or aqua"; continue ;;
  esac
  if mise where "$s" >/dev/null 2>&1; then
    echo "have $s"
  elif out=$(mise install "$s" 2>&1); then
    echo "installed $s"
  else
    echo "fail $s $(printf '%s\n' "$out" | grep -v '^\s*$' | tail -n 1)"
    continue
  fi
  mise where "$s" >> "$used" 2>/dev/null
done
mise reshim >/dev/null 2>&1
sort -u "$used" > "$usage_dir/.$URITHIRU_PROJECT.tmp" && mv "$usage_dir/.$URITHIRU_PROJECT.tmp" "$usage_dir/$URITHIRU_PROJECT"
rm -f "$used""#;

/// What the installer did with each spec.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub installed: Vec<String>,
    pub present: Vec<String>,
    /// `(spec, why)`: not allowed, so not installed.
    pub skipped: Vec<(String, String)>,
    /// `(spec, why)`: the install failed.
    pub failed: Vec<(String, String)>,
}

pub fn parse_install(out: &str) -> InstallReport {
    let mut r = InstallReport::default();
    for line in out.lines() {
        let mut it = line.splitn(3, ' ');
        let (Some(kind), Some(spec)) = (it.next(), it.next()) else { continue };
        let why = it.next().unwrap_or("").trim().to_string();
        match kind {
            "installed" => r.installed.push(spec.to_string()),
            "have" => r.present.push(spec.to_string()),
            "skip" => r.skipped.push((spec.to_string(), why)),
            "fail" => r.failed.push((spec.to_string(), why)),
            _ => {}
        }
    }
    r
}

/// Run in an installer container: removes install directories that no
/// usage record younger than `$DAYS` days names, and the dangling
/// version links mise keeps beside them. With `DRY=1` it only reports.
/// Prints `remove <dir>` for each.
pub const PRUNE_SCRIPT: &str = r#"set -u
usage_dir=/opt/mise/urithiru/usage
mkdir -p "$usage_dir"
find "$usage_dir" -type f -mtime +"$DAYS" -delete
keep=$(mktemp)
cat "$usage_dir"/* 2>/dev/null | sort -u > "$keep"
for d in /opt/mise/installs/*/*; do
  [ -L "$d" ] && continue
  [ -d "$d" ] || continue
  if ! grep -qxF "$d" "$keep"; then
    echo "remove $d"
    [ "$DRY" = 1 ] || rm -rf "$d"
  fi
done
if [ "$DRY" != 1 ]; then
  find /opt/mise/installs -xtype l -delete 2>/dev/null
  find /opt/mise/installs -mindepth 1 -maxdepth 1 -type d -empty -delete 2>/dev/null
  mise reshim >/dev/null 2>&1
fi
rm -f "$keep""#;

/// Whether the installer should run: something is missing, or the usage
/// record (`record`, as last written: the specs and when) is for other
/// specs or older than [`REFRESH_SECS`].
pub fn needs_installer(specs: &[String], missing: &[String], record: Option<&str>, now: u64) -> bool {
    if specs.is_empty() {
        return false;
    }
    if !missing.is_empty() {
        return true;
    }
    match record.and_then(parse_record) {
        Some((when, recorded)) => recorded != specs || now.saturating_sub(when) > REFRESH_SECS,
        None => true,
    }
}

/// The host-side note of the last usage record: the time, then one spec
/// per line.
pub fn record(specs: &[String], now: u64) -> String {
    let mut s = format!("{now}\n");
    for spec in specs {
        s.push_str(spec);
        s.push('\n');
    }
    s
}

fn parse_record(text: &str) -> Option<(u64, Vec<String>)> {
    let mut lines = text.lines();
    let when = lines.next()?.trim().parse().ok()?;
    Some((when, lines.map(str::to_string).filter(|l| !l.is_empty()).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LS: &str = r#"{
      "node": [{"version": "20", "requested_version": "20", "installed": false}],
      "python": [{"version": "3.12.16", "requested_version": "3.12", "installed": true}],
      "rust": [{"version": "1.80", "requested_version": "1.80", "installed": false}],
      "jq": [{"version": "latest", "requested_version": "latest", "installed": false}],
      "ruby": [{"version": "system", "requested_version": "system", "installed": true}]
    }"#;

    #[test]
    fn reads_what_mise_reports_and_leaves_rust_to_rustup() {
        assert_eq!(parse_current(LS), ["jq@latest", "node@20", "python@3.12"]);
        assert_eq!(parse_current("{}"), Vec::<String>::new());
        assert_eq!(parse_current("mise ERROR something"), Vec::<String>::new());
    }

    #[test]
    fn reads_go_mod() {
        assert_eq!(go_mod_version("module x\n\ngo 1.22\n").as_deref(), Some("1.22"));
        assert_eq!(go_mod_version("module x\ngo 1.21.0\ntoolchain go1.22.3 // pinned\n").as_deref(), Some("1.22.3"));
        assert_eq!(go_mod_version("module x\n// go 1.9\n").as_deref(), None);
        assert_eq!(go_mod_version("go $(rm -rf /)\n").as_deref(), None, "only versions pass through");
    }

    #[test]
    fn go_mod_counts_only_when_mise_names_no_go() {
        assert_eq!(project_specs("{}", Some("go 1.22")), ["go@1.22"]);
        let with_go = r#"{"go": [{"requested_version": "1.23"}]}"#;
        assert_eq!(project_specs(with_go, Some("go 1.22")), ["go@1.23"]);
        assert_eq!(project_specs(LS, None), ["jq@latest", "node@20", "python@3.12"]);
    }

    #[test]
    fn reads_the_check_and_the_installer() {
        assert_eq!(parse_missing("have node@20\nmiss go@1.22\n"), ["go@1.22"]);
        let r = parse_install(
            "have node@20\ninstalled go@1.22\nskip npm:prettier@3 its backend (npm:prettier) is not core or aqua\nfail python@9 no such version\n",
        );
        assert_eq!(r.present, ["node@20"]);
        assert_eq!(r.installed, ["go@1.22"]);
        assert_eq!(r.skipped, [("npm:prettier@3".to_string(), "its backend (npm:prettier) is not core or aqua".to_string())]);
        assert_eq!(r.failed, [("python@9".to_string(), "no such version".to_string())]);
    }

    #[test]
    fn the_installer_allows_only_core_and_aqua() {
        assert!(INSTALL_SCRIPT.contains("core:*|aqua:*) ;;"));
        assert!(INSTALL_SCRIPT.contains("core:rust) echo \"skip"));
        // It never reads the project: the specs are its only input.
        assert!(!INSTALL_SCRIPT.contains("/workspace"));
    }

    #[test]
    fn the_installer_runs_when_needed() {
        let specs = vec!["go@1.22".to_string(), "node@20".to_string()];
        let now = 1_000_000_000;
        assert!(!needs_installer(&[], &[], None, now));
        assert!(needs_installer(&specs, &specs[..1], Some(&record(&specs, now)), now), "something missing");
        assert!(needs_installer(&specs, &[], None, now), "no usage record yet");
        assert!(!needs_installer(&specs, &[], Some(&record(&specs, now - 60)), now), "fresh record");
        assert!(needs_installer(&specs, &[], Some(&record(&specs[..1], now)), now), "other specs");
        assert!(needs_installer(&specs, &[], Some(&record(&specs, now - REFRESH_SECS - 1)), now), "stale record");
    }

    #[test]
    fn go_mod_goes_into_the_system_config() {
        assert_eq!(
            system_config_script(Some("1.22")),
            r#"mkdir -p /etc/mise && { printf '[tools]\n'; printf 'go = "1.22"\n'; cat /etc/mise/urithiru-added 2>/dev/null || true; } > /etc/mise/config.toml"#
        );
        assert!(!system_config_script(None).contains("go ="));
        assert!(!system_config_script(Some("1.2'; rm -rf /")).contains("rm -rf"));
        assert!(system_config_script(None).contains("cat /etc/mise/urithiru-added"), "added tools survive a restart");
        assert!(is_tool_name("protoc") && is_tool_name("aqua:bufbuild/buf"));
        assert!(!is_tool_name("x; rm") && !is_tool_name("-oops") && !is_tool_name(""));
        assert!(is_tool_version("29.3") && !is_tool_version("1\"]"));
    }

    /// With nothing added yet, the script still succeeds: an image build
    /// (baking) stops on a failed step.
    #[test]
    fn the_system_config_script_succeeds_without_added_tools() {
        let dir = tempfile::tempdir().unwrap();
        let script = system_config_script(Some("1.22"))
            .replace("/etc/mise", &dir.path().join("etc-mise").display().to_string());
        let st = std::process::Command::new("/bin/sh").args(["-c", &script]).status().unwrap();
        assert!(st.success());
        let written = std::fs::read_to_string(dir.path().join("etc-mise/config.toml")).unwrap();
        assert_eq!(written, "[tools]\ngo = \"1.22\"\n");
    }
}
