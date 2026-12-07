//! Running native tools: argument vectors only (never a shell), explicit timeouts, an
//! explicit environment, captured output. Executors depend on the [`Runner`] trait so they
//! can be tested with [`FakeRunner`] without any tool installed.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wait_timeout::ChildExt;

/// A command to run. `env` and `stdin` may carry secret values: they are never displayed.
#[derive(Clone)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    /// Variables added to the allow-listed parent environment (may hold secrets).
    pub env: BTreeMap<String, String>,
    /// Bytes written to the child's stdin (may hold secrets, e.g. Secret manifests).
    pub stdin: Option<Vec<u8>>,
    pub cwd: Option<PathBuf>,
    pub timeout: Duration,
    /// stdout carries secret material (e.g. `kubectl get secret -o json`): never shown,
    /// never recorded.
    pub sensitive_stdout: bool,
}

impl CommandSpec {
    pub fn new<I, S>(program: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        CommandSpec {
            program: program.to_string(),
            args: args.into_iter().map(Into::into).collect(),
            env: BTreeMap::new(),
            stdin: None,
            cwd: None,
            timeout: Duration::from_secs(600),
            sensitive_stdout: false,
        }
    }

    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = t;
        self
    }

    pub fn cwd(mut self, p: impl Into<PathBuf>) -> Self {
        self.cwd = Some(p.into());
        self
    }

    pub fn env(mut self, k: &str, v: impl Into<String>) -> Self {
        self.env.insert(k.to_string(), v.into());
        self
    }

    pub fn stdin(mut self, data: Vec<u8>) -> Self {
        self.stdin = Some(data);
        self
    }

    pub fn sensitive(mut self) -> Self {
        self.sensitive_stdout = true;
        self
    }

    /// Full argument vector including the program.
    pub fn argv(&self) -> Vec<String> {
        let mut v = vec![self.program.clone()];
        v.extend(self.args.iter().cloned());
        v
    }

    /// Human-readable, shell-quoted command line (argv only; env and stdin are never shown).
    pub fn display(&self) -> String {
        self.argv()
            .iter()
            .map(|a| shell_quote(a))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

impl fmt::Debug for CommandSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandSpec")
            .field("argv", &self.argv())
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field(
                "stdin",
                &self.stdin.as_ref().map(|s| format!("<{} bytes>", s.len())),
            )
            .field("cwd", &self.cwd)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Quote one argument for display in a POSIX shell (used in READMEs and plans).
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%^".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandOutput {
    /// Exit code (`None` when killed by a signal or on timeout).
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u64,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0) && !self.timed_out
    }

    pub fn ok(stdout: &str) -> Self {
        CommandOutput {
            status: Some(0),
            stdout: stdout.to_string(),
            ..Default::default()
        }
    }

    pub fn failed(status: i32, stderr: &str) -> Self {
        CommandOutput {
            status: Some(status),
            stderr: stderr.to_string(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// The program is not installed / not on PATH.
    NotFound(String),
    Io(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::NotFound(p) => write!(f, "{p} is not installed or not on PATH"),
            RunError::Io(e) => write!(f, "{e}"),
        }
    }
}

pub trait Runner: Send + Sync {
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, RunError>;
}

/// Parent environment variables passed to child processes (exact names).
const ENV_ALLOW: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "TEMP",
    "TMP",
    "TERM",
    "TZ",
    "SSH_AUTH_SOCK",
    "KUBECONFIG",
    "GNUPGHOME",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "SYSTEMROOT",
    "SystemRoot",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "COMSPEC",
    "PATHEXT",
    "WINDIR",
    "CI",
];

/// Parent environment prefixes passed to child processes (tool and cloud credentials the
/// native tools read themselves; Bastion never reads or logs them).
const ENV_ALLOW_PREFIX: &[&str] = &[
    "LC_",
    "XDG_",
    "DOCKER_",
    "BUILDX_",
    "COMPOSE_",
    "HELM_",
    "AWS_",
    "AZURE_",
    "ARM_",
    "GOOGLE_",
    "CLOUDSDK_",
    "VAULT_",
    "SOPS_",
    "ANSIBLE_",
    "TF_",
    "KIND_",
];

/// The allow-listed subset of the current process environment.
pub fn inherited_env() -> BTreeMap<String, String> {
    std::env::vars()
        .filter(|(k, _)| {
            !k.starts_with("BASTION_SECRET_")
                && (ENV_ALLOW.contains(&k.as_str())
                    || ENV_ALLOW_PREFIX.iter().any(|p| k.starts_with(p)))
        })
        .collect()
}

/// Runs real processes.
#[derive(Debug, Default, Clone)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, RunError> {
        let started = Instant::now();
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(inherited_env())
            .envs(&spec.env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if spec.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                RunError::NotFound(spec.program.clone())
            } else {
                RunError::Io(format!("cannot start {}: {e}", spec.program))
            }
        })?;
        let writer = match (child.stdin.take(), spec.stdin.clone()) {
            (Some(mut pipe), Some(data)) => Some(std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            })),
            _ => None,
        };
        let out_reader = child.stdout.take().map(|mut s| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });
        let err_reader = child.stderr.take().map(|mut s| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                buf
            })
        });
        let (status, timed_out) = match child
            .wait_timeout(spec.timeout)
            .map_err(|e| RunError::Io(format!("waiting for {}: {e}", spec.program)))?
        {
            Some(st) => (st.code(), false),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                (None, true)
            }
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let stdout = out_reader.and_then(|h| h.join().ok()).unwrap_or_default();
        let stderr = err_reader.and_then(|h| h.join().ok()).unwrap_or_default();
        Ok(CommandOutput {
            status,
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
            timed_out,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// Response of a [`FakeRunner`] rule.
#[derive(Debug, Clone)]
pub enum FakeResponse {
    Output(CommandOutput),
    NotFound,
}

/// argv tokens (matched in order) and the answer.
type FakeRule = (Vec<String>, FakeResponse);

/// Test double: records every command and answers from rules matching argv tokens.
#[derive(Debug, Default, Clone)]
pub struct FakeRunner {
    calls: Arc<Mutex<Vec<CommandSpec>>>,
    rules: Arc<Mutex<Vec<FakeRule>>>,
}

impl FakeRunner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Answer commands whose argv contains every token (in order) with `resp`. Later rules
    /// take precedence. Unmatched commands succeed with empty output.
    pub fn on(&self, tokens: &[&str], resp: FakeResponse) -> &Self {
        let mut r = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        r.push((tokens.iter().map(|s| s.to_string()).collect(), resp));
        self
    }

    pub fn ok(&self, tokens: &[&str], stdout: &str) -> &Self {
        self.on(tokens, FakeResponse::Output(CommandOutput::ok(stdout)))
    }

    pub fn fail(&self, tokens: &[&str], status: i32, stderr: &str) -> &Self {
        self.on(
            tokens,
            FakeResponse::Output(CommandOutput::failed(status, stderr)),
        )
    }

    pub fn missing(&self, program: &str) -> &Self {
        self.on(&[program], FakeResponse::NotFound)
    }

    pub fn calls(&self) -> Vec<CommandSpec> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Command lines of all calls (for assertions).
    pub fn lines(&self) -> Vec<String> {
        self.calls().iter().map(CommandSpec::display).collect()
    }
}

fn contains_in_order(argv: &[String], tokens: &[String]) -> bool {
    let mut it = argv.iter();
    tokens.iter().all(|t| it.any(|a| a == t))
}

impl Runner for FakeRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, RunError> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(spec.clone());
        let argv = spec.argv();
        let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
        for (tokens, resp) in rules.iter().rev() {
            if contains_in_order(&argv, tokens) {
                return match resp {
                    FakeResponse::Output(o) => Ok(o.clone()),
                    FakeResponse::NotFound => Err(RunError::NotFound(spec.program.clone())),
                };
            }
        }
        Ok(CommandOutput::ok(""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("abc-1.2"), "abc-1.2");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn debug_never_shows_env_values_or_stdin() {
        let s = CommandSpec::new("x", ["y"])
            .env("SECRET", "hunter2-very-secret")
            .stdin(b"topsecret".to_vec());
        let d = format!("{s:?}");
        assert!(!d.contains("hunter2"));
        assert!(!d.contains("topsecret"));
        assert!(d.contains("SECRET"));
    }

    #[test]
    fn fake_runner_matches_tokens_in_order() {
        let f = FakeRunner::new();
        f.ok(&["docker", "ps"], "running");
        f.fail(&["docker", "up"], 3, "boom");
        let r = f
            .run(&CommandSpec::new("docker", ["compose", "ps"]))
            .unwrap();
        assert_eq!(r.stdout, "running");
        let r = f
            .run(&CommandSpec::new("docker", ["compose", "up"]))
            .unwrap();
        assert_eq!(r.status, Some(3));
        f.missing("helm");
        assert!(matches!(
            f.run(&CommandSpec::new("helm", ["version"])),
            Err(RunError::NotFound(_))
        ));
        assert_eq!(f.calls().len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn system_runner_times_out_and_captures() {
        let r = SystemRunner;
        let out = r
            .run(&CommandSpec::new("sh", ["-c", "echo hi; echo err >&2"]))
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout.trim(), "hi");
        assert_eq!(out.stderr.trim(), "err");
        let out = r
            .run(&CommandSpec::new("sleep", ["5"]).timeout(Duration::from_millis(200)))
            .unwrap();
        assert!(out.timed_out);
        assert!(!out.success());
        let out = r
            .run(&CommandSpec::new("cat", Vec::<String>::new()).stdin(b"piped".to_vec()))
            .unwrap();
        assert_eq!(out.stdout, "piped");
        assert!(matches!(
            r.run(&CommandSpec::new("definitely-not-a-real-tool-xyz", ["a"])),
            Err(RunError::NotFound(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn system_runner_passes_explicit_env_only() {
        let out = SystemRunner
            .run(
                &CommandSpec::new("sh", ["-c", "echo ${BASTION_TEST_X:-unset}"])
                    .env("BASTION_TEST_X", "set"),
            )
            .unwrap();
        assert_eq!(out.stdout.trim(), "set");
    }
}
