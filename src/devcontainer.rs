//! devcontainer.json: a repo's own description of its development container.
//!
//! Supported:
//!
//! - `image`, or `build` with a Dockerfile (plus its context, args and
//!   target), as the base;
//! - `features`, from an OCI registry (ghcr.io) or a local folder, installed
//!   in an image build. Their install scripts and declared environment are
//!   fetched on the host with `curl`, and every download is checked against
//!   its digest. `devcontainer-lock.json` pins are honoured.
//! - `containerEnv` and `remoteEnv`;
//! - lifecycle commands: `onCreateCommand`, `updateContentCommand` and
//!   `postCreateCommand` once, when the container is created, and
//!   `postStartCommand` on every start.
//!
//! Reported and never honoured: options that widen the container's access
//! (`runArgs`, `privileged`, `capAdd`, `securityOpt`, `mounts`),
//! `initializeCommand` (it runs on the host), `${localEnv:...}` (it would
//! copy the host's environment, secrets included, into the container),
//! Docker Compose, and user settings (`remoteUser`, `containerUser`):
//! commands run as [`crate::RunAs`] decides.
//!
//! A Dockerfile, Features and lifecycle commands are scripts the project
//! chose, so they need the caller's trust ([`Devcontainer::needs_trust`]);
//! a plain image doesn't.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Where the container's base comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Image(String),
    Dockerfile {
        file: PathBuf,
        context: PathBuf,
        /// The Dockerfile's text, so the image's tag follows it.
        text: String,
        args: BTreeMap<String, String>,
        target: Option<String>,
    },
}

/// A Feature and the options the repo gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feature {
    /// As written: `ghcr.io/devcontainers/features/node:1` or `./local`.
    pub reference: String,
    pub options: BTreeMap<String, String>,
    /// From `devcontainer-lock.json`: the manifest digest and the layer's.
    pub pin: Option<(String, Option<String>)>,
}

/// A lifecycle command: a shell string, or a program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Shell(String),
    Argv(Vec<String>),
}

/// A repo's devcontainer.json, as far as Urithiru uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Devcontainer {
    /// The devcontainer.json file.
    pub file: PathBuf,
    pub source: Source,
    pub features: Vec<Feature>,
    /// `containerEnv`, then `remoteEnv`, unsubstituted.
    pub env: Vec<(String, String)>,
    /// Run once, when the container is created: onCreate, updateContent,
    /// postCreate, in that order.
    pub on_create: Vec<Command>,
    /// Run on every start.
    pub post_start: Vec<Command>,
    /// What was found but isn't used, one note each.
    pub ignored: Vec<String>,
    /// SHA-256 over everything the project wrote that runs: the json, the
    /// lockfile, the Dockerfile and local Features. Trust is given to this.
    pub fingerprint: String,
}

impl Devcontainer {
    /// Whether anything runs that the project wrote or chose: a Dockerfile
    /// build, Features, lifecycle commands.
    pub fn needs_trust(&self) -> bool {
        matches!(self.source, Source::Dockerfile { .. })
            || !self.features.is_empty()
            || !self.on_create.is_empty()
            || !self.post_start.is_empty()
    }

    /// What will run, for a trust prompt: one line each.
    pub fn trust_summary(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Source::Dockerfile { file, .. } = &self.source {
            v.push(format!("build {}", file.display()));
        }
        for f in &self.features {
            v.push(format!("Feature {}", f.reference));
        }
        for c in self.on_create.iter().chain(&self.post_start) {
            v.push(match c {
                Command::Shell(s) => format!("run {s}"),
                Command::Argv(a) => format!("run {}", a.join(" ")),
            });
        }
        v
    }
}

/// devcontainer.json allows comments and trailing commas; JSON doesn't.
pub fn strip_jsonc(text: &str) -> String {
    let b: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < b.len() {
                out.push(b[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
            }
            i += 1;
        } else if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if c == ',' {
            // A trailing comma: the next thing that isn't space or a comment
            // closes the object or array.
            let rest: String = b[i + 1..].iter().collect();
            let next = strip_leading_space_and_comments(&rest);
            if !(next.starts_with('}') || next.starts_with(']')) {
                out.push(c);
            }
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn strip_leading_space_and_comments(s: &str) -> &str {
    let mut s = s;
    loop {
        let t = s.trim_start();
        if let Some(r) = t.strip_prefix("//") {
            s = r.split_once('\n').map(|(_, r)| r).unwrap_or("");
        } else if let Some(r) = t.strip_prefix("/*") {
            s = r.split_once("*/").map(|(_, r)| r).unwrap_or("");
        } else {
            return t;
        }
    }
}

/// The repo's devcontainer.json: `.devcontainer/devcontainer.json`, else
/// `.devcontainer.json`.
pub fn find(project_dir: &Path) -> Option<PathBuf> {
    [".devcontainer/devcontainer.json", ".devcontainer.json"]
        .iter()
        .map(|p| project_dir.join(p))
        .find(|p| p.is_file())
}

/// Read the repo's devcontainer.json. `Ok(None)` when there is none; `Err`
/// for one Urithiru can't use (unreadable, Docker Compose, no image or
/// Dockerfile), with the reason.
pub fn load(project_dir: &Path) -> Result<Option<Devcontainer>, String> {
    let Some(file) = find(project_dir) else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let json: Value = serde_json::from_str(&strip_jsonc(&text)).map_err(|e| format!("{}: {e}", file.display()))?;
    let dir = file.parent().unwrap_or(project_dir).to_path_buf();
    let lock_text = std::fs::read_to_string(dir.join("devcontainer-lock.json")).ok();
    parse(&json, &file, &dir, &text, lock_text.as_deref())
}

/// [`load`] from parsed parts, for tests.
pub fn parse(json: &Value, file: &Path, dir: &Path, text: &str, lock: Option<&str>) -> Result<Option<Devcontainer>, String> {
    if json.get("dockerComposeFile").is_some() {
        return Err("devcontainer.json uses Docker Compose, which Urithiru doesn't support".into());
    }
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    if let Some(l) = lock {
        hasher.update(l.as_bytes());
    }

    let build = json.get("build");
    let dockerfile = build.and_then(|b| b.get("dockerfile")).or_else(|| json.get("dockerFile")).and_then(Value::as_str);
    let source = if let Some(df) = dockerfile {
        let context = build.and_then(|b| b.get("context")).or_else(|| json.get("context")).and_then(Value::as_str).unwrap_or(".");
        let file = dir.join(df);
        let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        hasher.update(text.as_bytes());
        let args = build
            .and_then(|b| b.get("args"))
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), scalar(v))).collect())
            .unwrap_or_default();
        let target = build.and_then(|b| b.get("target")).and_then(Value::as_str).map(str::to_string);
        Source::Dockerfile { file, context: dir.join(context), text, args, target }
    } else if let Some(img) = json.get("image").and_then(Value::as_str) {
        Source::Image(img.to_string())
    } else {
        return Err("devcontainer.json names neither an image nor a Dockerfile".into());
    };

    let pins = lock_pins(lock);
    let mut features: Vec<Feature> = json
        .get("features")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(r, opts)| Feature { reference: r.clone(), options: feature_options(opts), pin: pins.get(r).cloned() })
                .collect()
        })
        .unwrap_or_default();
    if let Some(order) = json.get("overrideFeatureInstallOrder").and_then(Value::as_array) {
        let rank = |f: &Feature| {
            order.iter().position(|o| o.as_str().is_some_and(|o| f.reference.starts_with(o))).unwrap_or(usize::MAX)
        };
        features.sort_by_key(rank);
    }
    for f in &features {
        if is_local(&f.reference) {
            hash_dir(&mut hasher, &dir.join(&f.reference));
        }
    }

    let mut env = Vec::new();
    for key in ["containerEnv", "remoteEnv"] {
        for (k, v) in json.get(key).and_then(Value::as_object).into_iter().flatten() {
            if let Some(v) = v.as_str() {
                env.push((k.clone(), v.to_string()));
            }
        }
    }

    let mut on_create = Vec::new();
    for key in ["onCreateCommand", "updateContentCommand", "postCreateCommand"] {
        on_create.extend(json.get(key).map(commands).unwrap_or_default());
    }
    let post_start = json.get("postStartCommand").map(commands).unwrap_or_default();

    let mut ignored = Vec::new();
    for (key, why) in [
        ("runArgs", "it would widen the container's access"),
        ("privileged", "it would widen the container's access"),
        ("capAdd", "it would widen the container's access"),
        ("securityOpt", "it would widen the container's access"),
        ("mounts", "it would widen the container's access"),
        ("initializeCommand", "it runs on the host"),
        ("postAttachCommand", "it's for an attached editor"),
        ("remoteUser", "commands run as Urithiru's run_as decides"),
        ("containerUser", "commands run as Urithiru's run_as decides"),
        ("workspaceFolder", "the project is always at /workspace"),
        ("workspaceMount", "the project is always at /workspace"),
        ("forwardPorts", "ports aren't forwarded"),
        ("appPort", "ports aren't forwarded"),
    ] {
        if json.get(key).is_some() {
            ignored.push(format!("{key} is ignored: {why}"));
        }
    }
    if env.iter().any(|(_, v)| v.contains("${localEnv:")) {
        ignored.push("${localEnv:...} is ignored: it would copy the host's environment into the container".into());
    }

    Ok(Some(Devcontainer {
        file: file.to_path_buf(),
        source,
        features,
        env,
        on_create,
        post_start,
        ignored,
        fingerprint: hex::encode(hasher.finalize()),
    }))
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn feature_options(v: &Value) -> BTreeMap<String, String> {
    match v {
        Value::Object(m) => m.iter().map(|(k, v)| (k.clone(), scalar(v))).collect(),
        // The old short form: `"node": "18"` means version 18.
        Value::String(s) => [("version".to_string(), s.clone())].into(),
        _ => BTreeMap::new(),
    }
}

fn commands(v: &Value) -> Vec<Command> {
    match v {
        Value::String(s) if !s.trim().is_empty() => vec![Command::Shell(s.clone())],
        Value::Array(a) => {
            let argv: Vec<String> = a.iter().map(scalar).collect();
            if argv.is_empty() { vec![] } else { vec![Command::Argv(argv)] }
        }
        // Named commands, which the spec runs in parallel; one after another
        // here.
        Value::Object(m) => m.values().flat_map(commands).collect(),
        _ => vec![],
    }
}

/// Feature pins from `devcontainer-lock.json`: reference → (manifest
/// digest, layer digest).
fn lock_pins(lock: Option<&str>) -> BTreeMap<String, (String, Option<String>)> {
    let Some(v) = lock.and_then(|l| serde_json::from_str::<Value>(&strip_jsonc(l)).ok()) else {
        return BTreeMap::new();
    };
    let mut pins = BTreeMap::new();
    for (r, e) in v.get("features").and_then(Value::as_object).into_iter().flatten() {
        let manifest = e.get("resolved").and_then(Value::as_str).and_then(|s| s.split_once('@')).map(|(_, d)| d.to_string());
        let layer = e.get("integrity").and_then(Value::as_str).map(str::to_string);
        if let Some(m) = manifest.filter(|d| is_digest(d)) {
            pins.insert(r.clone(), (m, layer.filter(|d| is_digest(d))));
        }
    }
    pins
}

pub fn is_local(reference: &str) -> bool {
    reference.starts_with("./") || reference.starts_with("../")
}

fn is_digest(d: &str) -> bool {
    d.strip_prefix("sha256:").is_some_and(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
}

fn hash_dir(h: &mut Sha256, dir: &Path) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        h.update(e.file_name().to_string_lossy().as_bytes());
        if p.is_dir() {
            hash_dir(h, &p);
        } else if let Ok(bytes) = std::fs::read(&p) {
            h.update(&bytes);
        }
    }
}

/// An OCI reference split up: `ghcr.io/devcontainers/features/node:1` →
/// (`ghcr.io`, `devcontainers/features/node`, `1`).
pub fn split_reference(r: &str) -> Option<(String, String, String)> {
    let (registry, rest) = r.split_once('/')?;
    if !registry.contains('.') && !registry.contains(':') {
        return None;
    }
    let (repo, tag) = match rest.split_once('@') {
        Some((repo, d)) => (repo, d.to_string()),
        None => match rest.rsplit_once(':') {
            Some((repo, t)) if !t.contains('/') => (repo, t.to_string()),
            _ => (rest, "latest".to_string()),
        },
    };
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-/:".contains(c));
    (ok(registry) && ok(repo) && ok(&tag)).then(|| (registry.to_string(), repo.to_string(), tag))
}

/// A fetched Feature, ready to build: its folder in the build context and
/// its `devcontainer-feature.json`.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub folder: String,
    pub meta: Value,
    pub options: BTreeMap<String, String>,
}

/// Fetch `features` into `into` (the build context), one folder each.
/// Registry Features are downloaded with `curl`, and the manifest (when
/// pinned) and the layer are checked against their digests.
pub fn fetch(features: &[Feature], dc_dir: &Path, into: &Path) -> Result<Vec<Fetched>, String> {
    let mut out = Vec::new();
    for (n, f) in features.iter().enumerate() {
        let folder = format!("{n}");
        let dest = into.join(&folder);
        std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        if is_local(&f.reference) {
            copy_dir(&dc_dir.join(&f.reference), &dest).map_err(|e| format!("{}: {e}", f.reference))?;
        } else {
            fetch_oci(f, &dest)?;
        }
        let meta = std::fs::read_to_string(dest.join("devcontainer-feature.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&strip_jsonc(&t)).ok())
            .ok_or_else(|| format!("{}: no devcontainer-feature.json", f.reference))?;
        if !dest.join("install.sh").is_file() {
            return Err(format!("{}: no install.sh", f.reference));
        }
        out.push(Fetched { folder, meta, options: f.options.clone() });
    }
    Ok(out)
}

fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = crate::spawn::close_inherited(&mut std::process::Command::new("curl"))
        .args(["-fsSL", "--retry", "3", "--max-time", "120"])
        .args(args)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(format!("curl {}: {}", args.last().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn sha256(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn fetch_oci(f: &Feature, dest: &Path) -> Result<(), String> {
    let (registry, repo, tag) =
        split_reference(&f.reference).ok_or_else(|| format!("{}: not a registry reference Urithiru can fetch", f.reference))?;
    let token_json = curl(&[&format!("https://{registry}/token?scope=repository:{repo}:pull&service={registry}")])?;
    let token = serde_json::from_slice::<Value>(&token_json)
        .ok()
        .and_then(|v| v.get("token").and_then(Value::as_str).map(str::to_string))
        .ok_or_else(|| format!("{registry}: no anonymous token"))?;
    let auth = format!("Authorization: Bearer {token}");
    let reference = f.pin.as_ref().map(|(m, _)| m.clone()).unwrap_or(tag);
    let manifest = curl(&[
        "-H",
        &auth,
        "-H",
        "Accept: application/vnd.oci.image.manifest.v1+json",
        &format!("https://{registry}/v2/{repo}/manifests/{reference}"),
    ])?;
    if let Some((pinned, _)) = &f.pin {
        if &sha256(&manifest) != pinned {
            return Err(format!("{}: manifest doesn't match devcontainer-lock.json", f.reference));
        }
    }
    let m: Value = serde_json::from_slice(&manifest).map_err(|e| format!("{}: manifest: {e}", f.reference))?;
    let layer = m["layers"][0]["digest"].as_str().filter(|d| is_digest(d)).ok_or_else(|| format!("{}: manifest has no layer", f.reference))?;
    if let Some((_, Some(integrity))) = &f.pin {
        if integrity != layer {
            return Err(format!("{}: layer doesn't match devcontainer-lock.json", f.reference));
        }
    }
    let blob = curl(&["-H", &auth, &format!("https://{registry}/v2/{repo}/blobs/{layer}")])?;
    if sha256(&blob) != layer {
        return Err(format!("{}: download doesn't match its digest", f.reference));
    }
    let tarball = dest.join(".feature.tar");
    std::fs::write(&tarball, &blob).map_err(|e| e.to_string())?;
    let st = crate::spawn::close_inherited(&mut std::process::Command::new("tar"))
        .arg("-xf")
        .arg(&tarball)
        .arg("-C")
        .arg(dest)
        .status()
        .map_err(|e| format!("tar: {e}"))?;
    let _ = std::fs::remove_file(&tarball);
    if !st.success() {
        return Err(format!("{}: couldn't unpack", f.reference));
    }
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

/// A Feature option's environment variable: `installYarn` → `INSTALLYARN`.
pub fn option_env_name(option: &str) -> String {
    let s: String = option.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
    if s.starts_with(|c: char| c.is_ascii_digit()) { format!("_{s}") } else { s }
}

fn is_env_name(k: &str) -> bool {
    k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The Containerfile installing `fetched` on `base`, with the build context
/// holding one folder per Feature. Options become environment variables
/// (defaults from the Feature, then the repo's), each Feature's declared
/// `containerEnv` becomes `ENV`. Returns notes on what was left out.
pub fn features_containerfile(base: &str, fetched: &[Fetched]) -> (String, Vec<String>) {
    let mut cf = format!("FROM {base}\nUSER root\n");
    let mut notes = Vec::new();
    for f in fetched {
        let id = f.meta["id"].as_str().unwrap_or("feature");
        let mut env: BTreeMap<String, String> = BTreeMap::new();
        for (k, o) in f.meta["options"].as_object().into_iter().flatten() {
            if let Some(d) = o.get("default") {
                env.insert(option_env_name(k), scalar(d));
            }
        }
        for (k, v) in &f.options {
            env.insert(option_env_name(k), v.clone());
        }
        for (k, v) in [("_REMOTE_USER", "root"), ("_REMOTE_USER_HOME", "/root"), ("_CONTAINER_USER", "root"), ("_CONTAINER_USER_HOME", "/root")] {
            env.insert(k.into(), v.into());
        }
        let dir = format!("/tmp/urithiru-features/{}", f.folder);
        cf.push_str(&format!("COPY {}/ {dir}/\n", f.folder));
        let mut argv: Vec<String> = vec!["env".into()];
        argv.extend(env.iter().map(|(k, v)| format!("{k}={v}")));
        argv.extend(["/bin/bash".into(), "-c".into(), format!("cd {dir} && chmod +x install.sh && ./install.sh")]);
        cf.push_str(&format!("RUN {}\n", Value::from(argv)));
        for (k, v) in f.meta["containerEnv"].as_object().into_iter().flatten() {
            match v.as_str() {
                Some(v) if is_env_name(k) => cf.push_str(&format!("ENV {k}={}\n", Value::String(v.to_string()))),
                _ => notes.push(format!("Feature {id}: containerEnv {k} left out")),
            }
        }
        for key in ["privileged", "capAdd", "securityOpt", "mounts", "entrypoint", "init"] {
            if f.meta.get(key).is_some() {
                notes.push(format!("Feature {id}: {key} is ignored"));
            }
        }
        if let Some(deps) = f.meta["dependsOn"].as_object().filter(|d| !d.is_empty()) {
            let names: Vec<&str> = deps.keys().map(String::as_str).collect();
            notes.push(format!("Feature {id} depends on {} (not installed automatically)", names.join(", ")));
        }
    }
    cf.push_str("RUN rm -rf /tmp/urithiru-features\n");
    (cf, notes)
}

/// Substitute devcontainer variables in an env value. `${localEnv:...}`
/// makes the whole value `None`: the host's environment never reaches the
/// container.
pub fn substitute(value: &str, image_env: &BTreeMap<String, String>, project_dir: &Path) -> Option<String> {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find('}')?;
        let var = &after[..end];
        let base = project_dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let replacement = if var == "containerWorkspaceFolder" {
            crate::WORKDIR.to_string()
        } else if var == "containerWorkspaceFolderBasename" || var == "localWorkspaceFolderBasename" {
            base
        } else if var == "localWorkspaceFolder" {
            project_dir.to_string_lossy().into_owned()
        } else if let Some(spec) = var.strip_prefix("containerEnv:") {
            let (name, default) = spec.split_once(':').unwrap_or((spec, ""));
            image_env.get(name).cloned().unwrap_or_else(|| default.to_string())
        } else if var.starts_with("localEnv:") || var.starts_with("env:") {
            return None;
        } else {
            format!("${{{var}}}")
        };
        out.push_str(&replacement);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jsonc_comments_and_trailing_commas() {
        let text = r#"{
          // a comment
          "image": "mcr.microsoft.com/devcontainers/base:bookworm", /* inline */
          "url": "http://x.y/z", // slashes in strings stay
          "quote": "a \"// not a comment\" b",
          "features": { "a": {}, },
          "list": [1, 2, /* x */ ],
        }"#;
        let v: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(v["url"], "http://x.y/z");
        assert_eq!(v["quote"], "a \"// not a comment\" b");
        assert_eq!(v["list"], json!([1, 2]));
    }

    fn load_json(v: Value) -> Result<Option<Devcontainer>, String> {
        parse(&v, Path::new("/p/.devcontainer/devcontainer.json"), Path::new("/p/.devcontainer"), &v.to_string(), None)
    }

    #[test]
    fn a_typical_devcontainer() {
        let dc = load_json(json!({
            "name": "Python",
            "image": "mcr.microsoft.com/devcontainers/python:3.12",
            "features": {
                "ghcr.io/devcontainers/features/node:1": {"version": "lts", "installYarnUsingApt": true},
                "ghcr.io/devcontainers/features/github-cli:1": {}
            },
            "containerEnv": {"A": "1"},
            "remoteEnv": {"PATH": "${containerEnv:PATH}:/extra", "SECRET": "${localEnv:AWS_SECRET_ACCESS_KEY}"},
            "postCreateCommand": "pip install -r requirements.txt",
            "postStartCommand": ["git", "fetch"],
            "forwardPorts": [8000],
            "remoteUser": "vscode",
            "runArgs": ["--privileged"],
            "customizations": {"vscode": {}}
        }))
        .unwrap()
        .unwrap();
        assert_eq!(dc.source, Source::Image("mcr.microsoft.com/devcontainers/python:3.12".into()));
        assert_eq!(dc.features.len(), 2);
        assert_eq!(dc.features.iter().find(|f| f.reference.contains("node")).unwrap().options["installYarnUsingApt"], "true");
        assert_eq!(dc.on_create, [Command::Shell("pip install -r requirements.txt".into())]);
        assert_eq!(dc.post_start, [Command::Argv(vec!["git".into(), "fetch".into()])]);
        assert!(dc.needs_trust());
        for note in ["runArgs", "remoteUser", "forwardPorts", "localEnv"] {
            assert!(dc.ignored.iter().any(|i| i.contains(note)), "{note}: {:?}", dc.ignored);
        }
        assert!(!dc.ignored.iter().any(|i| i.contains("customizations")));
    }

    #[test]
    fn an_image_alone_needs_no_trust_and_compose_is_refused() {
        let dc = load_json(json!({"image": "debian:trixie"})).unwrap().unwrap();
        assert!(!dc.needs_trust());
        assert!(load_json(json!({"dockerComposeFile": "x.yml", "service": "app"})).unwrap_err().contains("Compose"));
        assert!(load_json(json!({"name": "nothing"})).unwrap_err().contains("neither"));
    }

    #[test]
    fn the_install_order_can_be_overridden() {
        let dc = load_json(json!({
            "image": "x",
            "features": {"ghcr.io/a/b/aa:1": {}, "ghcr.io/a/b/zz:1": {}},
            "overrideFeatureInstallOrder": ["ghcr.io/a/b/zz"]
        }))
        .unwrap()
        .unwrap();
        assert_eq!(dc.features[0].reference, "ghcr.io/a/b/zz:1");
    }

    #[test]
    fn lockfile_pins_are_read() {
        let lock = format!(
            r#"{{"features": {{"ghcr.io/devcontainers/features/node:1": {{"version": "1.6.1",
              "resolved": "ghcr.io/devcontainers/features/node@sha256:{m}", "integrity": "sha256:{l}"}}}}}}"#,
            m = "a".repeat(64),
            l = "b".repeat(64)
        );
        let v = json!({"image": "x", "features": {"ghcr.io/devcontainers/features/node:1": {}}});
        let dc = parse(&v, Path::new("/p/d.json"), Path::new("/p"), &v.to_string(), Some(&lock)).unwrap().unwrap();
        let pin = dc.features[0].pin.clone().unwrap();
        assert_eq!(pin.0, format!("sha256:{}", "a".repeat(64)));
        assert_eq!(pin.1, Some(format!("sha256:{}", "b".repeat(64))));
    }

    #[test]
    fn references_split_and_odd_ones_are_refused() {
        assert_eq!(
            split_reference("ghcr.io/devcontainers/features/node:1"),
            Some(("ghcr.io".into(), "devcontainers/features/node".into(), "1".into()))
        );
        let d = format!("sha256:{}", "c".repeat(64));
        assert_eq!(split_reference(&format!("ghcr.io/a/b@{d}")).unwrap().2, d);
        assert_eq!(split_reference("node"), None, "old short ids aren't fetchable");
        assert_eq!(split_reference("ghcr.io/a/b;rm -rf:1"), None);
    }

    #[test]
    fn features_become_build_steps_with_their_options_and_env() {
        let meta = json!({
            "id": "node",
            "options": {"version": {"default": "lts"}, "installYarnUsingApt": {"default": true}},
            "containerEnv": {"NVM_DIR": "/usr/local/share/nvm", "PATH": "/usr/local/share/nvm/current/bin:${PATH}", "bad key": "x"},
            "privileged": true
        });
        let f = Fetched { folder: "0".into(), meta, options: [("version".to_string(), "20".to_string())].into() };
        let (cf, notes) = features_containerfile("img:1", &[f]);
        assert!(cf.starts_with("FROM img:1\nUSER root\nCOPY 0/ /tmp/urithiru-features/0/\n"), "{cf}");
        let run = cf.lines().find(|l| l.starts_with("RUN [")).unwrap().strip_prefix("RUN ").unwrap();
        let argv: Vec<String> = serde_json::from_str(run).unwrap();
        assert!(argv.contains(&"VERSION=20".to_string()), "the repo's option wins: {argv:?}");
        assert!(argv.contains(&"INSTALLYARNUSINGAPT=true".to_string()));
        assert!(argv.contains(&"_REMOTE_USER=root".to_string()));
        assert!(cf.contains("ENV PATH=\"/usr/local/share/nvm/current/bin:${PATH}\"\n"), "{cf}");
        assert!(notes.iter().any(|n| n.contains("bad key")) && notes.iter().any(|n| n.contains("privileged")), "{notes:?}");
        assert!(cf.ends_with("RUN rm -rf /tmp/urithiru-features\n"));
    }

    #[test]
    fn substitution_never_lets_the_host_environment_in() {
        let image_env: BTreeMap<String, String> = [("PATH".to_string(), "/usr/bin:/bin".to_string())].into();
        let p = Path::new("/home/me/proj");
        assert_eq!(substitute("${containerEnv:PATH}:/extra", &image_env, p).as_deref(), Some("/usr/bin:/bin:/extra"));
        assert_eq!(substitute("${containerWorkspaceFolder}/bin", &image_env, p).as_deref(), Some("/workspace/bin"));
        assert_eq!(substitute("${containerEnv:NOPE:dflt}", &image_env, p).as_deref(), Some("dflt"));
        assert_eq!(substitute("x ${localEnv:HOME} y", &image_env, p), None);
        assert_eq!(substitute("plain", &image_env, p).as_deref(), Some("plain"));
    }

    #[test]
    fn option_names_become_env_names() {
        assert_eq!(option_env_name("installYarnUsingApt"), "INSTALLYARNUSINGAPT");
        assert_eq!(option_env_name("node-gyp.deps"), "NODE_GYP_DEPS");
    }
}
