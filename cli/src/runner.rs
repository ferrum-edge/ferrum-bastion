//! Running native tools: argument vectors only (never a shell), explicit timeouts, an
//! explicit environment, captured output. Executors depend on the [`Runner`] trait so they
//! can be tested with [`FakeRunner`] without any tool installed.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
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
    /// Runs even after an operator interrupt, and is not signalled by it: for releasing what the
    /// run holds (the Kubernetes Lease). Give it a short timeout.
    pub after_interrupt: bool,
    /// The output only explains a failure: no caller reads it. At most the last
    /// [`DIAGNOSTIC_TAIL`] bytes of each stream are kept ([`CommandOutput::stdout_truncated`]).
    /// Never set it on a command whose output is parsed.
    pub diagnostics_only: bool,
}

/// Bytes kept of each stream of a [`CommandSpec::diagnostics_only`] command.
pub const DIAGNOSTIC_TAIL: usize = 1024 * 1024;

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
            after_interrupt: false,
            diagnostics_only: false,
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

    /// See [`CommandSpec::after_interrupt`].
    pub fn after_interrupt(mut self) -> Self {
        self.after_interrupt = true;
        self
    }

    /// See [`CommandSpec::diagnostics_only`].
    pub fn diagnostics_only(mut self) -> Self {
        self.diagnostics_only = true;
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
    /// The beginning of `stdout` was dropped ([`CommandSpec::diagnostics_only`]). The cut may have
    /// gone through a secret value: pass the text through
    /// [`crate::redact::Redactor::after_cut`] before showing it.
    pub stdout_truncated: bool,
    /// The same for `stderr`.
    pub stderr_truncated: bool,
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
    /// The operator interrupted Bastion (SIGINT/SIGTERM): the command was stopped, or not started.
    Interrupted(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::NotFound(p) => write!(f, "{p} is not installed or not on PATH"),
            RunError::Io(e) => write!(f, "{e}"),
            RunError::Interrupted(p) => write!(f, "{p}: interrupted by the operator"),
        }
    }
}

pub trait Runner: Send + Sync {
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, RunError>;

    /// Sleep for `dur` between polling attempts, returning `true` when interrupted.
    fn poll_sleep(&self, dur: Duration) -> bool {
        std::thread::sleep(dur);
        false
    }

    /// Whether the operator interrupted Bastion: nothing new may start, also no work that runs no
    /// command.
    fn interrupted(&self) -> bool {
        false
    }

    /// True for fake/test runners whose polling loops advance simulated time instead of sleeping.
    fn simulated_clock(&self) -> bool {
        false
    }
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
/// native tools read themselves; Bastion never reads or logs them). `COMPOSE_` is deliberately
/// not one of them: Compose settings in the caller's environment (`COMPOSE_FILE`,
/// `COMPOSE_PROFILES`, `COMPOSE_PATH_SEPARATOR`, ...) take precedence over the rendered
/// `bastion.env`, so Compose would load another model than the one the ownership preflight
/// read (BST-5307). Only `bastion.env` (`--env-file`) configures Compose.
const ENV_ALLOW_PREFIX: &[&str] = &[
    "LC_",
    "XDG_",
    "DOCKER_",
    "BUILDX_",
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

/// Variables under an allowed prefix that never reach a child.
/// - Helm: `HELM_KUBE*` connection overrides, `HELM_NAMESPACE`, `HELM_DRIVER` and
///   `HELM_DRIVER_SQL_CONNECTION_STRING` would make helm reach another API server, identity,
///   namespace or release store than kubectl with the same kubeconfig and context.
/// - OpenTofu / Terraform: `TF_CLI_ARGS` and `TF_CLI_ARGS_<subcommand>` (for example a `-target`
///   filter left in the caller's shell) could turn a full blueprint destroy into a partial
///   destroy, and `TF_WORKSPACE` / `TF_DATA_DIR` would divert state away from the default
///   workspace and working directory Bastion tracks.
/// - Ansible: `ANSIBLE_RUN_TAGS`, `ANSIBLE_SKIP_TAGS`, `ANSIBLE_LIMIT` and `ANSIBLE_CHECK`
///   could silently skip lifecycle tasks or hosts while fact gathering still exits 0.
const ENV_DENY: &[&str] = &[
    "HELM_NAMESPACE",
    "HELM_DRIVER",
    "HELM_DRIVER_SQL_CONNECTION_STRING",
    "TF_WORKSPACE",
    "TF_DATA_DIR",
    "ANSIBLE_RUN_TAGS",
    "ANSIBLE_SKIP_TAGS",
    "ANSIBLE_LIMIT",
    "ANSIBLE_CHECK",
];

/// Prefixes of [`ENV_DENY`]-like variables (`HELM_KUBE*` and `TF_CLI_ARGS*`).
const ENV_DENY_PREFIX: &[&str] = &["HELM_KUBE", "TF_CLI_ARGS"];

/// The allow-listed subset of the current process environment.
pub fn inherited_env() -> BTreeMap<String, String> {
    allowed_env(std::env::vars())
}

/// The allow-listed subset ([`ENV_ALLOW`], [`ENV_ALLOW_PREFIX`]) of `vars`, without
/// Bastion's secret variables and [`ENV_DENY`] / [`ENV_DENY_PREFIX`].
fn allowed_env(vars: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    vars.into_iter()
        .filter(|(k, _)| {
            !k.starts_with("BASTION_SECRET_")
                && !ENV_DENY.contains(&k.as_str())
                && !ENV_DENY_PREFIX.iter().any(|p| k.starts_with(p))
                && (ENV_ALLOW.contains(&k.as_str())
                    || ENV_ALLOW_PREFIX.iter().any(|p| k.starts_with(p)))
        })
        .collect()
}

/// How long a command may take to stop after the operator's interrupt was forwarded to it
/// (OpenTofu, for example, finishes in-flight operations and writes its state) before its
/// process group is killed. A second interrupt kills it at once.
const INTERRUPT_GRACE: Duration = Duration::from_secs(60);

/// Operator interrupts (unix). Every command runs in its own process group (so a timeout can
/// kill its grandchildren), which also keeps terminal signals away from it. This forwards them:
/// the first SIGINT/SIGTERM/SIGHUP is sent on to every running command's process group as SIGINT
/// and makes Bastion stop before its next command; a second one kills those groups and exits with
/// status 130.
mod interrupt {
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};

    /// The interrupt flag and the process groups of running commands. The flag is set only
    /// while `active` is locked, and a command registers (and reads the flag) under the same
    /// lock, so every group gets exactly one SIGINT: from the signal thread when it registered
    /// before the interrupt, from its own caller when it registered after (two SIGINTs make
    /// OpenTofu exit without persisting its state).
    pub struct State {
        interrupted: AtomicBool,
        active: Mutex<BTreeSet<i32>>,
    }

    impl State {
        pub const fn new() -> Self {
            State {
                interrupted: AtomicBool::new(false),
                active: Mutex::new(BTreeSet::new()),
            }
        }

        pub fn interrupted(&self) -> bool {
            self.interrupted.load(Ordering::SeqCst)
        }

        pub fn active(&self) -> MutexGuard<'_, BTreeSet<i32>> {
            self.active.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Register a running command's process group; false when an interrupt already arrived
        /// (the caller then signals the command itself instead of waiting for it).
        pub fn track(&self, pgid: i32) -> bool {
            let mut a = self.active();
            a.insert(pgid);
            !self.interrupted()
        }

        pub fn untrack(&self, pgid: i32) {
            self.active().remove(&pgid);
        }

        /// An operator signal arrived: with `active` locked, set the flag and `send` each
        /// registered group the signal (`first`: SIGINT, else SIGKILL). Returns `first`.
        pub fn on_signal(&self, send: impl Fn(i32, bool)) -> bool {
            let a = self.active();
            let first = !self.interrupted.swap(true, Ordering::SeqCst);
            for g in a.iter() {
                send(*g, first);
            }
            first
        }
    }

    static STATE: State = State::new();

    pub fn interrupted() -> bool {
        STATE.interrupted()
    }

    pub fn track(pgid: i32) -> bool {
        STATE.track(pgid)
    }

    pub fn untrack(pgid: i32) {
        STATE.untrack(pgid)
    }

    /// Install the handler once (main only; tests never call it). If it cannot be installed a
    /// warning is printed (once): an operator signal then stops Bastion at once without reaching
    /// the running command.
    #[cfg(unix)]
    pub fn install() {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
        use signal_hook::iterator::Signals;
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            start(
                || Signals::new([SIGINT, SIGTERM, SIGHUP]),
                &mut std::io::stderr(),
            );
        });
    }

    /// Start the signal thread on `signals`; on failure write a warning to `err` and return
    /// false.
    #[cfg(unix)]
    pub fn start(
        signals: impl FnOnce() -> std::io::Result<signal_hook::iterator::Signals>,
        err: &mut dyn std::io::Write,
    ) -> bool {
        let started = signals().and_then(|mut signals| {
            std::thread::Builder::new()
                .name("ferrum-bastion-signals".into())
                .spawn(move || {
                    for sig in signals.forever() {
                        handle(sig);
                    }
                })
        });
        match started {
            Ok(_) => true,
            Err(e) => {
                let _ = writeln!(
                    err,
                    "ferrum-bastion: warning: cannot install the interrupt handler ({e}): Ctrl-C, SIGTERM or SIGHUP will stop Bastion at once without reaching the running command, which keeps running in its own process group"
                );
                false
            }
        }
    }

    /// One operator signal. Never panics (stderr may be gone, e.g. after SIGHUP): the flag and
    /// the process groups come first, the notice is written last and its failure ignored.
    #[cfg(unix)]
    fn handle(sig: i32) {
        let first = STATE.on_signal(|g, first| {
            let forward = if first {
                rustix::process::Signal::INT
            } else {
                rustix::process::Signal::KILL
            };
            if let Some(pid) = rustix::process::Pid::from_raw(g) {
                let _ = rustix::process::kill_process_group(pid, forward);
            }
        });
        let mut err = std::io::stderr();
        if first {
            let _ = writeln!(
                err,
                "ferrum-bastion: interrupt received (signal {sig}): stopping the running command and the run; interrupt again to kill it and exit"
            );
        } else {
            let _ = writeln!(err, "ferrum-bastion: killed by a second interrupt");
            std::process::exit(130);
        }
    }

    #[cfg(unix)]
    use std::io::Write as _;

    #[cfg(not(unix))]
    pub fn install() {}
}

pub use interrupt::install as install_interrupt_handler;

/// How long output pipes may stay open after the command exited (or was killed) before the
/// rest of its process group is killed and the pipes are abandoned.
const PIPE_GRACE: Duration = Duration::from_secs(3);

/// The bytes of one pipe, or its end when `limit` is set.
struct Collected {
    data: Vec<u8>,
    limit: Option<usize>,
    truncated: bool,
}

impl Collected {
    fn push(&mut self, chunk: &[u8]) {
        // Cut at twice the limit, so that the kept bytes are moved once per `limit` bytes read.
        if let Some(limit) = self.limit
            && self.data.len() + chunk.len() > limit.saturating_mul(2)
        {
            self.cut_to(limit);
        }
        self.data.extend_from_slice(chunk);
    }

    fn cut_to(&mut self, limit: usize) {
        if let Some(excess) = self.data.len().checked_sub(limit)
            && excess > 0
        {
            self.data.drain(..excess);
            self.truncated = true;
        }
    }

    /// The text (invalid UTF-8 replaced) and whether its beginning was dropped.
    fn into_text(mut self) -> (String, bool) {
        if let Some(limit) = self.limit {
            self.cut_to(limit);
        }
        if self.truncated {
            // The rest of a character the cut went through.
            let rest = self
                .data
                .iter()
                .take(3)
                .take_while(|b| **b & 0xC0 == 0x80)
                .count();
            self.data.drain(..rest);
        }
        let text = String::from_utf8(self.data)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        (text, self.truncated)
    }
}

/// Output of one pipe, collected by a reader thread. The buffer stays readable even when the
/// thread is abandoned (a process outside our control still holds the pipe): once it is taken,
/// the thread keeps draining the pipe and drops what it reads.
struct PipeReader {
    buf: Arc<Mutex<Option<Collected>>>,
    done: mpsc::Receiver<()>,
}

impl PipeReader {
    fn spawn<R: Read + Send + 'static>(mut r: R, limit: Option<usize>) -> Self {
        let buf = Arc::new(Mutex::new(Some(Collected {
            data: Vec::new(),
            limit,
            truncated: false,
        })));
        let (tx, done) = mpsc::channel();
        let b = Arc::clone(&buf);
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Some(c) = b.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                            c.push(&chunk[..n]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(());
        });
        PipeReader { buf, done }
    }

    /// Wait until the pipe is closed or `deadline` passes; true when closed.
    fn wait_until(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        !matches!(
            self.done.recv_timeout(left),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }

    fn take(&self) -> (String, bool) {
        let taken = self.buf.lock().unwrap_or_else(|e| e.into_inner()).take();
        taken.map(Collected::into_text).unwrap_or_default()
    }
}

/// Kill the command and everything it started in its process group (unix), so a grandchild
/// that inherited the output pipes (a compose plugin, Ansible workers, an ssh ControlMaster)
/// cannot keep the command alive past its timeout.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pgid = rustix::process::Pid::from_child(child);
        let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
}

/// Wait for `child` until `deadline`, in short slices so an operator interrupt is noticed: once
/// one has been forwarded (by the signal thread), the command gets [`INTERRUPT_GRACE`] to stop
/// before the caller kills its group. `Ok(None)` means "kill it" (timeout or grace exceeded).
fn wait_or_interrupt(
    child: &mut std::process::Child,
    deadline: Instant,
    honors_interrupt: bool,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    let mut interrupted_at: Option<Instant> = None;
    loop {
        let now = Instant::now();
        let mut limit = deadline;
        if honors_interrupt && interrupt::interrupted() {
            let at = *interrupted_at.get_or_insert(now);
            limit = limit.min(at + INTERRUPT_GRACE);
        }
        if now >= limit {
            return Ok(None);
        }
        let slice = (limit - now).min(Duration::from_millis(200));
        if let Some(st) = child.wait_timeout(slice)? {
            return Ok(Some(st));
        }
    }
}

/// Runs real processes. Each command runs in its own process group (unix); on timeout the
/// whole group is killed.
#[derive(Debug, Default, Clone)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, RunError> {
        // Cleanup commands (`after_interrupt`) are neither refused nor signalled.
        let honors_interrupt = !spec.after_interrupt;
        if honors_interrupt && interrupt::interrupted() {
            return Err(RunError::Interrupted(spec.program.clone()));
        }
        let started = Instant::now();
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(inherited_env())
            // Commands run without a terminal: git (under any tool) fails instead of prompting.
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(&spec.env)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if spec.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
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
        // The writer is never joined: a process that never reads stdin must not block us.
        if let (Some(mut pipe), Some(data)) = (child.stdin.take(), spec.stdin.clone()) {
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
        let limit = spec.diagnostics_only.then_some(DIAGNOSTIC_TAIL);
        let out = child.stdout.take().map(|p| PipeReader::spawn(p, limit));
        let err = child.stderr.take().map(|p| PipeReader::spawn(p, limit));
        let pgid = i32::try_from(child.id()).unwrap_or(0);
        if honors_interrupt && !interrupt::track(pgid) {
            // The interrupt arrived between the check above and the spawn.
            #[cfg(unix)]
            if let Some(pid) = rustix::process::Pid::from_raw(pgid) {
                let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::INT);
            }
        }
        let waited = wait_or_interrupt(&mut child, started + spec.timeout, honors_interrupt);
        if honors_interrupt {
            interrupt::untrack(pgid);
        }
        let (status, mut timed_out) = match waited {
            Ok(Some(st)) => (st.code(), false),
            Ok(None) => {
                kill_tree(&mut child);
                let _ = child.wait();
                (None, true)
            }
            Err(e) => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(RunError::Io(format!("waiting for {}: {e}", spec.program)));
            }
        };
        // The command is gone; its output pipes close unless something it started still holds
        // them. Give them a short grace, then kill the rest of the process group.
        let pipes_closed = |deadline: Instant| {
            out.as_ref().is_none_or(|r| r.wait_until(deadline))
                & err.as_ref().is_none_or(|r| r.wait_until(deadline))
        };
        if !pipes_closed(Instant::now() + PIPE_GRACE) {
            kill_tree(&mut child);
            if !pipes_closed(Instant::now() + PIPE_GRACE) && status.is_none() {
                timed_out = true;
            }
        }
        if honors_interrupt && interrupt::interrupted() {
            return Err(RunError::Interrupted(spec.program.clone()));
        }
        let (stdout, stdout_truncated) = out.as_ref().map(PipeReader::take).unwrap_or_default();
        let (stderr, stderr_truncated) = err.as_ref().map(PipeReader::take).unwrap_or_default();
        Ok(CommandOutput {
            status,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn poll_sleep(&self, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        while Instant::now() < deadline {
            if interrupt::interrupted() {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(200)));
        }
        interrupt::interrupted()
    }

    fn interrupted(&self) -> bool {
        interrupt::interrupted()
    }
}

/// A computed [`FakeRunner`] answer (for stateful fakes, e.g. a Lease read back after create).
pub type FakeFn = Arc<dyn Fn(&CommandSpec) -> CommandOutput + Send + Sync>;

/// Response of a [`FakeRunner`] rule.
#[derive(Clone)]
pub enum FakeResponse {
    Output(CommandOutput),
    NotFound,
    /// The operator interrupted the command.
    Interrupted,
    Computed(FakeFn),
}

impl fmt::Debug for FakeResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FakeResponse::Output(o) => f.debug_tuple("Output").field(o).finish(),
            FakeResponse::NotFound => f.write_str("NotFound"),
            FakeResponse::Interrupted => f.write_str("Interrupted"),
            FakeResponse::Computed(_) => f.write_str("Computed"),
        }
    }
}

/// argv tokens (matched in order) and the answer.
type FakeRule = (Vec<String>, FakeResponse);

/// Test double: records every command and answers from rules matching argv tokens.
#[derive(Debug, Default, Clone)]
pub struct FakeRunner {
    calls: Arc<Mutex<Vec<CommandSpec>>>,
    rules: Arc<Mutex<Vec<FakeRule>>>,
    poll_sleeps: Arc<Mutex<Vec<Duration>>>,
    interrupt_poll_sleep: Arc<std::sync::atomic::AtomicBool>,
    interrupted: Arc<std::sync::atomic::AtomicBool>,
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

    /// Answer matching commands with `f(spec)`.
    pub fn on_fn(
        &self,
        tokens: &[&str],
        f: impl Fn(&CommandSpec) -> CommandOutput + Send + Sync + 'static,
    ) -> &Self {
        self.on(tokens, FakeResponse::Computed(Arc::new(f)))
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

    pub fn set_poll_sleep_interrupted(&self, interrupted: bool) -> &Self {
        self.interrupt_poll_sleep
            .store(interrupted, std::sync::atomic::Ordering::SeqCst);
        self
    }

    /// The operator interrupts now (an [`FakeResponse::Interrupted`] answer does the same).
    pub fn interrupt(&self) {
        self.interrupted
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn poll_sleeps(&self) -> Vec<Duration> {
        self.poll_sleeps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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
        let found = {
            let rules = self.rules.lock().unwrap_or_else(|e| e.into_inner());
            rules
                .iter()
                .rev()
                .find(|(tokens, _)| contains_in_order(&argv, tokens))
                .map(|(_, r)| r.clone())
        };
        match found {
            Some(FakeResponse::Output(o)) => Ok(o),
            Some(FakeResponse::NotFound) => Err(RunError::NotFound(spec.program.clone())),
            Some(FakeResponse::Interrupted) => {
                self.interrupt();
                Err(RunError::Interrupted(spec.program.clone()))
            }
            Some(FakeResponse::Computed(f)) => Ok(f(spec)),
            None => Ok(CommandOutput::ok("")),
        }
    }

    fn poll_sleep(&self, dur: Duration) -> bool {
        self.poll_sleeps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(dur);
        let interrupted = self
            .interrupt_poll_sleep
            .load(std::sync::atomic::Ordering::SeqCst);
        if interrupted {
            self.interrupt();
        }
        interrupted
    }

    fn interrupted(&self) -> bool {
        self.interrupted.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn simulated_clock(&self) -> bool {
        true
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

    /// A grandchild that inherits stdout must not keep a timed-out command alive: the whole
    /// process group is killed and the call returns promptly.
    #[cfg(unix)]
    #[test]
    fn timeout_kills_grandchildren_holding_the_pipes() {
        let started = Instant::now();
        let out = SystemRunner
            .run(
                &CommandSpec::new("sh", ["-c", "sleep 60 & echo started; sleep 60"])
                    .timeout(Duration::from_millis(300)),
            )
            .unwrap();
        assert!(out.timed_out);
        assert!(!out.success());
        assert_eq!(out.stdout.trim(), "started");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "took {:?}",
            started.elapsed()
        );
    }

    /// A command that exits while a background process it started still holds stdout returns
    /// its own exit status and output after a short grace instead of waiting for the
    /// background process.
    #[cfg(unix)]
    #[test]
    fn exited_command_with_lingering_grandchild_returns() {
        let started = Instant::now();
        let out = SystemRunner
            .run(
                &CommandSpec::new("sh", ["-c", "sleep 60 & echo done"])
                    .timeout(Duration::from_secs(60)),
            )
            .unwrap();
        assert!(out.success(), "{out:?}");
        assert_eq!(out.stdout.trim(), "done");
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "took {:?}",
            started.elapsed()
        );
    }

    /// The interrupt flag is set only while the registry of running commands is locked, so a
    /// command registering concurrently is signalled exactly once: by the signal thread when it
    /// registered first, by its own caller (track returns false) otherwise.
    #[test]
    fn each_process_group_gets_exactly_one_interrupt() {
        let state = interrupt::State::new();
        assert!(state.track(7));
        let sent = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            let guard = state.active();
            let signal =
                scope.spawn(|| state.on_signal(|g, first| sent.lock().unwrap().push((g, first))));
            std::thread::sleep(Duration::from_millis(200));
            // The signal thread waits for the lock before it sets the flag.
            assert!(!state.interrupted());
            drop(guard);
            assert!(signal.join().unwrap(), "the first signal");
        });
        assert!(state.interrupted());
        assert_eq!(*sent.lock().unwrap(), [(7, true)]);
        // Registered after the interrupt: not in the signal thread's set; its caller signals it.
        assert!(!state.track(8));
        assert_eq!(*sent.lock().unwrap(), [(7, true)]);
        // A second signal kills every registered group.
        assert!(!state.on_signal(|g, first| sent.lock().unwrap().push((g, first))));
        assert_eq!(*sent.lock().unwrap(), [(7, true), (7, false), (8, false)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_handler_that_cannot_be_installed_is_reported() {
        let mut err = Vec::new();
        let started = interrupt::start(|| Err(std::io::Error::other("no signal pipe")), &mut err);
        assert!(!started);
        let text = String::from_utf8(err).unwrap();
        assert!(
            text.contains("warning: cannot install the interrupt handler (no signal pipe)"),
            "{text}"
        );
    }

    /// Only the end of a diagnostics-only command's streams is kept, both are drained to the
    /// end, and the cut is reported; any other command's output stays complete.
    #[cfg(unix)]
    #[test]
    fn diagnostic_output_is_bounded_and_marked() {
        // About 3 MB on each stream at once, on long lines, with a distinct last line.
        let script = "gen() { i=0; while [ $i -lt 30 ]; do printf '%0100000d\\n' $i; i=$((i+1)); done; echo last-$1; }; gen err >&2 & gen out; wait";
        let spec = CommandSpec::new("sh", ["-c", script]).timeout(Duration::from_secs(60));
        let full = SystemRunner.run(&spec).unwrap();
        assert!(full.success());
        assert!(!full.stdout_truncated && !full.stderr_truncated);
        assert_eq!(full.stdout.len(), 30 * 100_001 + "last-out\n".len());
        let cut = SystemRunner.run(&spec.diagnostics_only()).unwrap();
        assert!(cut.success());
        assert!(cut.stdout_truncated && cut.stderr_truncated);
        for (cut, full) in [(&cut.stdout, &full.stdout), (&cut.stderr, &full.stderr)] {
            assert_eq!(cut.len(), DIAGNOSTIC_TAIL);
            assert!(full.ends_with(cut.as_str()));
        }
        // Short output of such a command is whole.
        let out = SystemRunner
            .run(&CommandSpec::new("sh", ["-c", "echo hi"]).diagnostics_only())
            .unwrap();
        assert_eq!((out.stdout.as_str(), out.stdout_truncated), ("hi\n", false));
    }

    #[test]
    fn collected_output_never_grows_past_twice_its_limit() {
        let mut c = Collected {
            data: Vec::new(),
            limit: Some(10),
            truncated: false,
        };
        let all: Vec<u8> = (0..100u8).map(|i| b'a' + i % 26).collect();
        for chunk in all.chunks(7) {
            c.push(chunk);
            assert!(c.data.len() <= 20, "{}", c.data.len());
        }
        let (text, truncated) = c.into_text();
        assert!(truncated);
        assert_eq!(text.as_bytes(), &all[90..]);
        let collected = |data: &[u8], limit| {
            Collected {
                data: data.to_vec(),
                limit,
                truncated: false,
            }
            .into_text()
        };
        // Exactly the limit: nothing dropped.
        assert_eq!(
            collected(b"0123456789", Some(10)),
            ("0123456789".into(), false)
        );
        // A character the cut went through is dropped, not shown as invalid.
        assert_eq!(
            collected("x\u{20ac}yz".as_bytes(), Some(4)),
            ("yz".into(), true)
        );
        // Invalid UTF-8 is replaced, as in complete output.
        assert_eq!(collected(b"a\xffb", None), ("a\u{fffd}b".into(), false));
    }

    /// Commands have no terminal: git must not prompt for credentials.
    #[cfg(unix)]
    #[test]
    fn git_never_prompts() {
        let out = SystemRunner
            .run(&CommandSpec::new(
                "sh",
                ["-c", "echo ${GIT_TERMINAL_PROMPT:-unset}"],
            ))
            .unwrap();
        assert_eq!(out.stdout.trim(), "0");
    }

    /// Compose settings of the caller never reach a child: `docker compose` must load the model
    /// of the rendered `bastion.env`, the one the ownership preflight read. Tool settings and
    /// credentials of other prefixes still do; Bastion's secret variables never do.
    #[test]
    fn compose_settings_of_the_caller_never_reach_children() {
        let vars = [
            ("COMPOSE_FILE", "/opt/other/compose.yaml"),
            ("COMPOSE_PROFILES", "other"),
            ("COMPOSE_PROJECT_NAME", "other"),
            ("COMPOSE_PATH_SEPARATOR", ";"),
            ("COMPOSE_ENV_FILES", "/opt/other/other.env"),
            ("DOCKER_HOST", "unix:///run/docker.sock"),
            ("AWS_PROFILE", "ops"),
            ("PATH", "/usr/bin:/bin"),
            ("BASTION_SECRET_DB", "x"),
            ("UNRELATED", "y"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = allowed_env(vars);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["AWS_PROFILE", "DOCKER_HOST", "PATH"]
        );
    }

    /// Helm's Kubernetes connection, namespace and storage overrides never reach a child: helm
    /// must reach the cluster, namespace and release records kubectl reaches with the same
    /// kubeconfig and context. Other Helm settings (caches, plugins, registries) still do.
    #[test]
    fn helm_cluster_overrides_of_the_caller_never_reach_children() {
        let vars = [
            ("HELM_KUBEAPISERVER", "https://other.example:6443"),
            ("HELM_KUBETOKEN", "t"),
            ("HELM_KUBECAFILE", "/tmp/ca.crt"),
            ("HELM_KUBEASUSER", "admin"),
            ("HELM_KUBEASGROUPS", "system:masters"),
            ("HELM_KUBECONTEXT", "other"),
            ("HELM_KUBEINSECURE_SKIP_TLS_VERIFY", "true"),
            ("HELM_KUBETLS_SERVER_NAME", "other.example"),
            ("HELM_NAMESPACE", "other"),
            ("HELM_DRIVER", "memory"),
            ("HELM_DRIVER_SQL_CONNECTION_STRING", "postgres://other"),
            ("HELM_CACHE_HOME", "/tmp/helm-cache"),
            ("HELM_REGISTRY_CONFIG", "/tmp/registry.json"),
            ("KUBECONFIG", "/tmp/kubeconfig"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = allowed_env(vars);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["HELM_CACHE_HOME", "HELM_REGISTRY_CONFIG", "KUBECONFIG"]
        );
    }

    /// OpenTofu / Terraform CLI argument injections (`TF_CLI_ARGS`, `TF_CLI_ARGS_*`) and
    /// state/workspace overrides (`TF_WORKSPACE`, `TF_DATA_DIR`) never reach a child, while
    /// non-CLI settings (`TF_VAR_*`, `TF_PLUGIN_CACHE_DIR`, `TF_LOG`) still pass through.
    #[test]
    fn opentofu_cli_arg_and_state_overrides_never_reach_children() {
        let vars = [
            ("TF_CLI_ARGS", "-target=aws_instance.only_one"),
            ("TF_CLI_ARGS_plan", "-target=aws_instance.only_one"),
            ("TF_CLI_ARGS_apply", "-refresh=false"),
            ("TF_WORKSPACE", "other"),
            ("TF_DATA_DIR", "/tmp/other-tf"),
            ("TF_VAR_region", "eu-west-1"),
            ("TF_PLUGIN_CACHE_DIR", "/tmp/tf-plugins"),
            ("TF_LOG", "INFO"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = allowed_env(vars);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["TF_LOG", "TF_PLUGIN_CACHE_DIR", "TF_VAR_region"]
        );
    }

    /// Inherited Ansible task/host filters (`ANSIBLE_RUN_TAGS`, `ANSIBLE_SKIP_TAGS`,
    /// `ANSIBLE_LIMIT`, `ANSIBLE_CHECK`) never reach a child, while other Ansible settings
    /// (`ANSIBLE_CONFIG`, `ANSIBLE_SSH_EXTRA_ARGS`, `ANSIBLE_VERBOSITY`) still pass through.
    #[test]
    fn ansible_task_and_host_filters_never_reach_children() {
        let vars = [
            ("ANSIBLE_RUN_TAGS", "maintenance"),
            ("ANSIBLE_SKIP_TAGS", "all"),
            ("ANSIBLE_LIMIT", "gw-2"),
            ("ANSIBLE_CHECK", "1"),
            ("ANSIBLE_CONFIG", "/tmp/ansible.cfg"),
            ("ANSIBLE_SSH_EXTRA_ARGS", "-o StrictHostKeyChecking=yes"),
            ("ANSIBLE_VERBOSITY", "1"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = allowed_env(vars);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "ANSIBLE_CONFIG",
                "ANSIBLE_SSH_EXTRA_ARGS",
                "ANSIBLE_VERBOSITY"
            ]
        );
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
