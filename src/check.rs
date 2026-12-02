//! `env check`: run a project's build or test command and say whether a
//! failure is the environment's (a missing command, header, library or
//! runtime, no network, out of memory) or the code's.
//!
//! It reads the command's output for the messages compilers, linkers,
//! shells, pkg-config and mise print when something isn't installed. Each
//! finding suggests the `env_add` that would fix it; nothing is installed.
//! A suggestion is `high` confidence when the name is known (a table of
//! common headers and libraries), and a `guess` otherwise.
use serde_json::{json, Value};

/// What `env add` call would fix a finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub name: String,
    /// `"tool"`, `"package"` or `"auto"`.
    pub kind: &'static str,
    /// `"high"`: a known mapping. `"guess"`: derived from the name.
    pub confidence: &'static str,
}

/// One sign that the environment, not the code, is at fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// `missing_command`, `missing_header`, `missing_library`,
    /// `missing_pkgconfig`, `missing_runtime`, `no_network`, `out_of_memory`.
    pub kind: &'static str,
    /// What's missing: the command, header, library or package.
    pub what: String,
    /// The line it was found in.
    pub line: String,
    pub suggestion: Option<Suggestion>,
}

/// The verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Passed,
    /// Failed, and something points at the environment.
    Environment,
    /// Failed, and nothing points at the environment.
    Code,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Passed => "passed",
            Status::Environment => "environment",
            Status::Code => "code",
        }
    }
}

/// Commands whose package has another name.
const COMMANDS: &[(&str, &str, &str)] = &[
    ("cc", "build-essential", "package"),
    ("gcc", "build-essential", "package"),
    ("g++", "build-essential", "package"),
    ("make", "make", "package"),
    ("pg_config", "libpq-dev", "package"),
    ("psql", "postgresql-client", "package"),
    ("mysql_config", "default-libmysqlclient-dev", "package"),
    ("xml2-config", "libxml2-dev", "package"),
    ("pip", "python3-pip", "package"),
    ("pip3", "python3-pip", "package"),
    ("rg", "ripgrep", "tool"),
    ("protoc", "protoc", "tool"),
    ("cmake", "cmake", "tool"),
    ("jq", "jq", "tool"),
    ("yq", "yq", "tool"),
    ("node", "node", "tool"),
    ("npm", "node", "tool"),
    ("npx", "node", "tool"),
    ("go", "go", "tool"),
    ("python", "python", "tool"),
    ("ruby", "ruby", "tool"),
    ("java", "java", "tool"),
    ("terraform", "terraform", "tool"),
    ("kubectl", "kubectl", "tool"),
    ("shellcheck", "shellcheck", "tool"),
];

/// Headers whose Debian package is known.
const HEADERS: &[(&str, &str)] = &[
    ("openssl/", "libssl-dev"),
    ("libpq-fe.h", "libpq-dev"),
    ("postgresql/", "libpq-dev"),
    ("zlib.h", "zlib1g-dev"),
    ("ffi.h", "libffi-dev"),
    ("sqlite3.h", "libsqlite3-dev"),
    ("curl/", "libcurl4-openssl-dev"),
    ("libxml/", "libxml2-dev"),
    ("yaml.h", "libyaml-dev"),
    ("bzlib.h", "libbz2-dev"),
    ("lzma.h", "liblzma-dev"),
    ("readline/", "libreadline-dev"),
    ("ncurses.h", "libncurses-dev"),
    ("curses.h", "libncurses-dev"),
    ("gmp.h", "libgmp-dev"),
    ("mysql/", "default-libmysqlclient-dev"),
    ("Python.h", "python3-dev"),
    ("jpeglib.h", "libjpeg-dev"),
    ("png.h", "libpng-dev"),
    ("uuid/uuid.h", "uuid-dev"),
    ("systemd/", "libsystemd-dev"),
    ("dbus/", "libdbus-1-dev"),
    ("libudev.h", "libudev-dev"),
    ("security/pam_appl.h", "libpam0g-dev"),
    ("krb5.h", "libkrb5-dev"),
    ("ldap.h", "libldap-dev"),
    ("sasl/", "libsasl2-dev"),
    ("expat.h", "libexpat1-dev"),
    ("zstd.h", "libzstd-dev"),
    ("lz4.h", "liblz4-dev"),
    ("protobuf/", "libprotobuf-dev"),
    ("google/protobuf/", "libprotobuf-dev"),
    ("clang-c/", "libclang-dev"),
];

/// Libraries (`-lNAME`) and pkg-config packages whose Debian package is
/// known.
const LIBRARIES: &[(&str, &str)] = &[
    ("ssl", "libssl-dev"),
    ("crypto", "libssl-dev"),
    ("openssl", "libssl-dev"),
    ("libssl", "libssl-dev"),
    ("libcrypto", "libssl-dev"),
    ("pq", "libpq-dev"),
    ("libpq", "libpq-dev"),
    ("z", "zlib1g-dev"),
    ("zlib", "zlib1g-dev"),
    ("ffi", "libffi-dev"),
    ("libffi", "libffi-dev"),
    ("sqlite3", "libsqlite3-dev"),
    ("curl", "libcurl4-openssl-dev"),
    ("libcurl", "libcurl4-openssl-dev"),
    ("xml2", "libxml2-dev"),
    ("libxml-2.0", "libxml2-dev"),
    ("yaml", "libyaml-dev"),
    ("yaml-0.1", "libyaml-dev"),
    ("bz2", "libbz2-dev"),
    ("lzma", "liblzma-dev"),
    ("liblzma", "liblzma-dev"),
    ("readline", "libreadline-dev"),
    ("ncurses", "libncurses-dev"),
    ("ncursesw", "libncurses-dev"),
    ("gmp", "libgmp-dev"),
    ("mysqlclient", "default-libmysqlclient-dev"),
    ("uuid", "uuid-dev"),
    ("systemd", "libsystemd-dev"),
    ("libsystemd", "libsystemd-dev"),
    ("dbus-1", "libdbus-1-dev"),
    ("udev", "libudev-dev"),
    ("libudev", "libudev-dev"),
    ("pam", "libpam0g-dev"),
    ("zstd", "libzstd-dev"),
    ("libzstd", "libzstd-dev"),
    ("protobuf", "libprotobuf-dev"),
    ("alsa", "libasound2-dev"),
    ("asound", "libasound2-dev"),
    ("x11", "libx11-dev"),
    ("X11", "libx11-dev"),
    ("fontconfig", "libfontconfig-dev"),
    ("freetype2", "libfreetype-dev"),
    ("libgit2", "libgit2-dev"),
    ("git2", "libgit2-dev"),
];

fn lookup(table: &[(&str, &'static str)], key: &str, prefix: bool) -> Option<&'static str> {
    table.iter().find(|(k, _)| if prefix { key.starts_with(k) } else { key == *k }).map(|(_, v)| *v)
}

fn package(name: &str, confidence: &'static str) -> Option<Suggestion> {
    crate::is_package_name(name).then(|| Suggestion { name: name.to_string(), kind: "package", confidence })
}

/// The command a shell couldn't find, from its error line.
fn missing_command(line: &str) -> Option<String> {
    let l = line.trim();
    // bash: `bash: line 1: protoc: command not found`, `protoc: command not found`
    if let Some(rest) = l.strip_suffix(": command not found") {
        return rest.rsplit(": ").next().map(str::to_string);
    }
    // dash/sh: `sh: 1: protoc: not found`, `/bin/sh: 1: protoc: not found`
    if let Some(rest) = l.strip_suffix(": not found") {
        let mut parts = rest.rsplit(": ");
        let cmd = parts.next()?;
        if parts.next().is_some() {
            return Some(cmd.to_string());
        }
    }
    // env: `env: 'protoc': No such file or directory`
    if let Some(rest) = l.strip_prefix("env: ") {
        if let Some(cmd) = rest.strip_suffix(": No such file or directory") {
            return Some(cmd.trim_matches(['\'', '‘', '’']).to_string());
        }
    }
    None
}

/// The header a compiler couldn't find.
fn missing_header(line: &str) -> Option<String> {
    // gcc: `x.c:1:10: fatal error: openssl/ssl.h: No such file or directory`
    // clang: `x.c:1:10: fatal error: 'openssl/ssl.h' file not found`
    let (_, rest) = line.split_once("fatal error: ")?;
    let h = rest
        .strip_suffix(": No such file or directory")
        .or_else(|| rest.strip_suffix(" file not found"))?
        .trim()
        .trim_matches(['\'', '"', '<', '>']);
    (h.ends_with(".h") || h.ends_with(".hpp") || h.ends_with(".hh")).then(|| h.to_string())
}

/// The library a linker couldn't find: `cannot find -lpq`.
fn missing_library(line: &str) -> Option<String> {
    let (_, rest) = line.split_once("cannot find -l")?;
    let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || "_+.-".contains(*c)).collect();
    let name = name.trim_end_matches(['.', ':']).to_string();
    (!name.is_empty()).then_some(name)
}

/// The pkg-config package that wasn't found.
fn missing_pkgconfig(line: &str) -> Option<String> {
    // `Package 'libpq', required by 'virtual:world', not found`
    if let Some(rest) = line.trim().strip_prefix("Package '") {
        if line.contains("not found") {
            return rest.split('\'').next().map(str::to_string);
        }
    }
    // `Package libpq was not found in the pkg-config search path.`
    if let Some(rest) = line.trim().strip_prefix("Package ") {
        if let Some(name) = rest.strip_suffix(" was not found in the pkg-config search path.") {
            return Some(name.to_string());
        }
    }
    // Rust's openssl-sys.
    if line.contains("Could not find directory of OpenSSL installation") {
        return Some("openssl".into());
    }
    None
}

/// The runtime mise had no version of.
fn missing_runtime(line: &str) -> Option<String> {
    // `mise ERROR No version is set for shim: go. ...`
    if let Some((_, rest)) = line.split_once("No version is set for shim: ") {
        return rest.split(['.', ' ']).next().map(str::to_string).filter(|s| !s.is_empty());
    }
    // `mise ERROR node@20.1.0 is not installed`, `mise WARN missing: node@18`
    if line.contains("mise") {
        for word in line.split_whitespace() {
            if let Some((tool, _)) = word.split_once('@') {
                if (line.contains("not installed") || line.contains("missing")) && crate::runtimes::is_tool_name(tool) {
                    return Some(tool.trim_start_matches("missing:").to_string());
                }
            }
        }
    }
    None
}

fn no_network(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    l.contains("temporary failure in name resolution")
        || l.contains("could not resolve host")
        || l.contains("name or service not known")
        || l.contains("network is unreachable")
}

/// Read `output` (stdout and stderr together) for environment failures.
pub fn findings(output: &str) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let mut push = |f: Finding| {
        if !out.iter().any(|o| o.kind == f.kind && o.what == f.what) {
            out.push(f);
        }
    };
    for line in output.lines() {
        let line_owned = line.trim().to_string();
        if let Some(cmd) = missing_command(line) {
            let suggestion = match COMMANDS.iter().find(|(c, _, _)| *c == cmd) {
                Some((_, name, kind)) => Some(Suggestion { name: name.to_string(), kind, confidence: "high" }),
                None if crate::runtimes::is_tool_name(&cmd) => Some(Suggestion { name: cmd.clone(), kind: "auto", confidence: "guess" }),
                None => None,
            };
            push(Finding { kind: "missing_command", what: cmd, line: line_owned.clone(), suggestion });
        }
        if let Some(h) = missing_header(line) {
            let suggestion = match lookup(HEADERS, &h, true) {
                Some(p) => package(p, "high"),
                None => None,
            };
            push(Finding { kind: "missing_header", what: h, line: line_owned.clone(), suggestion });
        }
        if let Some(lib) = missing_library(line) {
            let suggestion = match lookup(LIBRARIES, &lib, false) {
                Some(p) => package(p, "high"),
                None => package(&format!("lib{}-dev", lib.to_ascii_lowercase()), "guess"),
            };
            push(Finding { kind: "missing_library", what: lib, line: line_owned.clone(), suggestion });
        }
        if let Some(pc) = missing_pkgconfig(line) {
            let suggestion = match lookup(LIBRARIES, &pc, false) {
                Some(p) => package(p, "high"),
                None => {
                    let base = pc.trim_start_matches("lib").to_ascii_lowercase();
                    package(&format!("lib{base}-dev"), "guess")
                }
            };
            push(Finding { kind: "missing_pkgconfig", what: pc, line: line_owned.clone(), suggestion });
        }
        if let Some(tool) = missing_runtime(line) {
            let suggestion = Some(Suggestion { name: tool.clone(), kind: "tool", confidence: "high" });
            push(Finding { kind: "missing_runtime", what: tool, line: line_owned.clone(), suggestion });
        }
        if no_network(line) {
            push(Finding { kind: "no_network", what: "network".into(), line: line_owned, suggestion: None });
        }
    }
    out
}

/// The verdict for a command that exited with `code` and printed `output`,
/// with `oom_kills` processes killed for memory while it ran.
pub fn verdict(code: Option<i32>, output: &str, oom_kills: u64) -> (Status, Vec<Finding>) {
    let mut f = findings(output);
    if oom_kills > 0 {
        f.push(Finding {
            kind: "out_of_memory",
            what: format!("{oom_kills} process(es)"),
            line: String::new(),
            suggestion: None,
        });
    }
    if code == Some(0) {
        // Passed: warnings about missing things aren't failures.
        return (Status::Passed, f);
    }
    // A shell's "not found" exit with no line naming it still says so.
    if f.is_empty() && code == Some(127) {
        f.push(Finding { kind: "missing_command", what: String::new(), line: "exit status 127".into(), suggestion: None });
    }
    let status = if f.is_empty() { Status::Code } else { Status::Environment };
    (status, f)
}

/// The last `n` lines of `text`.
pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// A report as JSON.
pub fn report(command: &str, code: Option<i32>, status: Status, findings: &[Finding], stdout: &str, stderr: &str) -> Value {
    json!({
        "command": command,
        "status": status.as_str(),
        "exit_code": code,
        "findings": findings.iter().map(|f| json!({
            "kind": f.kind,
            "what": f.what,
            "line": f.line,
            "suggestion": f.suggestion.as_ref().map(|s| json!({
                "env_add": {"name": s.name, "kind": s.kind},
                "confidence": s.confidence,
            })),
        })).collect::<Vec<_>>(),
        "stdout_tail": tail(stdout, 40),
        "stderr_tail": tail(stderr, 40),
    })
}

impl crate::Container {
    /// Run `command` in the container and say whether a failure is the
    /// environment's or the code's: `status` (`passed`, `environment`,
    /// `code`, `timed_out`), the findings with suggested `env_add`s, and
    /// the output's tails. Nothing is installed.
    pub async fn env_check(
        &self,
        command: &str,
        timeout: std::time::Duration,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<Value, crate::ExecError> {
        if !self.alive() {
            return Ok(json!({"command": command, "status": "not_running", "findings": [],
                "note": format!("the container {} isn't running; start it first", self.name())}));
        }
        // Kills from before the command aren't its.
        let _ = self.new_oom_kills().await;
        match self.exec(command, timeout, cancel).await {
            Ok(out) => {
                let oom = self.new_oom_kills().await;
                let both = format!("{}\n{}", out.stdout, out.stderr);
                let (status, findings) = verdict(out.code, &both, oom);
                Ok(report(command, out.code, status, &findings, &out.stdout, &out.stderr))
            }
            Err(crate::ExecError::TimedOut(d)) => Ok(json!({
                "command": command, "status": "timed_out", "findings": [],
                "note": format!("no result within {}s", d.as_secs()),
            })),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(output: &str) -> Finding {
        let f = findings(output);
        assert_eq!(f.len(), 1, "{f:?}");
        f.into_iter().next().unwrap()
    }

    #[test]
    fn missing_commands_from_each_shell() {
        for (line, cmd) in [
            ("bash: line 1: protoc: command not found", "protoc"),
            ("protoc: command not found", "protoc"),
            ("sh: 1: protoc: not found", "protoc"),
            ("/bin/sh: 1: protoc: not found", "protoc"),
            ("env: 'protoc': No such file or directory", "protoc"),
        ] {
            let f = one(line);
            assert_eq!((f.kind, f.what.as_str()), ("missing_command", cmd), "{line}");
            assert_eq!(f.suggestion.unwrap(), Suggestion { name: "protoc".into(), kind: "tool", confidence: "high" });
        }
        let f = one("bash: pg_config: command not found");
        assert_eq!(f.suggestion.unwrap().name, "libpq-dev");
        let f = one("bash: frobnicate: command not found");
        assert_eq!(f.suggestion.unwrap(), Suggestion { name: "frobnicate".into(), kind: "auto", confidence: "guess" });
        assert!(findings("test not found: expected 3 got 4").is_empty(), "a test's own message isn't a shell's");
    }

    #[test]
    fn missing_headers_from_gcc_and_clang() {
        let gcc = "src/tls.c:3:10: fatal error: openssl/ssl.h: No such file or directory";
        let f = one(gcc);
        assert_eq!((f.kind, f.what.as_str()), ("missing_header", "openssl/ssl.h"));
        assert_eq!(f.suggestion.unwrap().name, "libssl-dev");
        let clang = "db.c:1:10: fatal error: 'libpq-fe.h' file not found";
        assert_eq!(one(clang).suggestion.unwrap().name, "libpq-dev");
        let unknown = one("x.c:1:10: fatal error: wibble.h: No such file or directory");
        assert_eq!(unknown.what, "wibble.h");
        assert!(unknown.suggestion.is_none(), "no guess for an unknown header");
    }

    #[test]
    fn missing_libraries_and_pkgconfig() {
        let f = one("/usr/bin/ld: cannot find -lpq: No such file or directory");
        assert_eq!((f.kind, f.what.as_str()), ("missing_library", "pq"));
        assert_eq!(f.suggestion.unwrap(), Suggestion { name: "libpq-dev".into(), kind: "package", confidence: "high" });
        let f = one("/usr/bin/ld: cannot find -lwibble");
        assert_eq!(f.suggestion.unwrap(), Suggestion { name: "libwibble-dev".into(), kind: "package", confidence: "guess" });
        let f = one("Package 'libpq', required by 'virtual:world', not found");
        assert_eq!((f.kind, f.suggestion.unwrap().name.as_str()), ("missing_pkgconfig", "libpq-dev"));
        let f = one("Package openssl was not found in the pkg-config search path.");
        assert_eq!(f.suggestion.unwrap().name, "libssl-dev");
        let f = one("  Could not find directory of OpenSSL installation, and this `-sys` crate cannot");
        assert_eq!(f.suggestion.unwrap().name, "libssl-dev");
    }

    #[test]
    fn runtimes_network_and_memory() {
        let f = one("mise ERROR No version is set for shim: go. Run `mise use -g go@1.22.12` to set a default");
        assert_eq!((f.kind, f.what.as_str()), ("missing_runtime", "go"));
        let f = one("curl: (6) Could not resolve host: example.com");
        assert_eq!(f.kind, "no_network");
        let (s, f) = verdict(Some(137), "Killed", 2);
        assert_eq!(s, Status::Environment);
        assert_eq!(f[0].kind, "out_of_memory");
    }

    #[test]
    fn verdicts() {
        assert_eq!(verdict(Some(0), "ok", 0).0, Status::Passed);
        assert_eq!(verdict(Some(0), "bash: optional-tool: command not found", 0).0, Status::Passed, "passing is passing");
        assert_eq!(verdict(Some(1), "assertion failed: left == right", 0).0, Status::Code);
        assert_eq!(verdict(Some(1), "x.c:1:10: fatal error: zlib.h: No such file or directory", 0).0, Status::Environment);
        let (s, f) = verdict(Some(127), "", 0);
        assert_eq!((s, f[0].kind), (Status::Environment, "missing_command"));
        // The same thing twice is one finding.
        assert_eq!(findings("a: command not found\na: command not found").len(), 1);
    }

    #[test]
    fn suggested_names_are_debian_names_or_tools() {
        for (_, p) in HEADERS.iter().chain(LIBRARIES) {
            assert!(crate::is_package_name(p), "{p}");
        }
        for (_, name, kind) in COMMANDS {
            assert!(if *kind == "package" { crate::is_package_name(name) } else { crate::runtimes::is_tool_name(name) }, "{name}");
        }
    }
}
