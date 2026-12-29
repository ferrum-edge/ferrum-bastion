//! Command-line interface definition (clap derive).

use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use std::ffi::OsString;
use std::path::PathBuf;

pub const EXIT_CODES_HELP: &str = "Exit codes:
  0  success
  1  runtime or tool failure
  2  usage or validation error
  3  compatibility error (catalog, suite, lockfile missing or stale)
  4  partial failure (some targets succeeded, some failed), or not verified (verify: a target
     where no check passed and at least one was skipped)
  5  safety policy refused or approval required (protected environment, maintenance window,
     promotion, destructive confirmation)
  6  missing dependency (docker, helm, kubectl, ansible-playbook, tofu, a secret-store CLI,
     or a bundle not embedded in this build)
  130 interrupted twice: the running tool was killed without waiting (a Kubernetes Lease may
     stay until it expires); a single Ctrl-C, SIGTERM or SIGHUP stops cleanly with exit 1
     (BST-6005)

With -o json a command prints exactly one JSON object with
\"apiVersion\": \"bastion.ferrumedge.com/v1alpha1\" and a \"kind\" to stdout. On a nonzero exit it is
  - the command's own report when the command completed and found a problem (for example
    ValidationReport, DoctorReport or VerifyReport);
  - DeploymentRun with \"code\": \"BST-6005\" and exit 1 when provision, deploy or apply was
    interrupted once its steps had begun, whatever its \"status\" (also \"partial\");
  - kind Error when the command could not run or complete.
A wrong command line (exit 2) and a killed process (exit 130) print nothing to stdout.
Check the exit status first, then whether stdout is empty, then the kind.";

/// Stack file used without `--stack`.
pub const DEFAULT_STACK: &str = "ferrum-stack.yaml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    Human,
    Json,
}

#[derive(Debug, Clone, Args)]
pub struct Global {
    /// Stack file.
    #[arg(
        long,
        global = true,
        default_value = DEFAULT_STACK,
        value_name = "PATH"
    )]
    pub stack: PathBuf,
    /// `--stack` was given (set by [`Cli::try_from_args`]): the file must then exist.
    #[arg(skip)]
    pub stack_given: bool,
    /// Environment to act on.
    #[arg(long = "env", short = 'e', global = true, value_name = "ENV")]
    pub env: Option<String>,
    /// Restrict to these targets (repeatable).
    #[arg(long = "target", global = true, value_name = "TARGET")]
    pub targets: Vec<String>,
    /// Output format.
    #[arg(long, short = 'o', global = true, value_enum, default_value_t = OutputFormat::Human)]
    pub output: OutputFormat,
    /// Never prompt (implied when stdin is not a terminal or CI=true).
    #[arg(long, global = true)]
    pub non_interactive: bool,
    /// State directory (default: .bastion next to the stack file).
    #[arg(long, global = true, value_name = "DIR")]
    pub state_dir: Option<PathBuf>,
    /// Timeout in seconds for each external command (Helm/Compose waits use it too), at least 10.
    /// Given, it is used as is (OpenTofu/Terraform included) and wins over the environment's
    /// rollout.healthTimeoutSeconds. Omitted: rollout.healthTimeoutSeconds or 600, with at least
    /// 1800 for OpenTofu/Terraform commands and 3600 for `build nexus`.
    #[arg(
        long,
        global = true,
        value_name = "SECS",
        value_parser = clap::value_parser!(u64).range(crate::plan::MIN_TIMEOUT_SECS..)
    )]
    pub timeout: Option<u64>,
    /// Maximum number of targets deployed concurrently (default: rollout.maxParallel or 4).
    #[arg(long, global = true, value_name = "N")]
    pub max_parallel: Option<usize>,
    /// Print each external command line (argument vector only; never secret values) to stderr.
    #[arg(short = 'v', long = "verbose", global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
}

#[derive(Debug, Parser)]
#[command(
    name = "ferrum-bastion",
    version,
    about = "Deploy anywhere. Orchestrate everything. Validates ferrum-stack.yaml, renders parameter files for native bundles (Compose, Helm, Ansible, OpenTofu/Terraform) and runs those tools.",
    after_help = EXIT_CODES_HELP
)]
pub struct Cli {
    #[command(flatten)]
    pub global: Global,
    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// Parse a command line, recording whether `--stack` was given. `--stack`, `--env` and
    /// `--target` given both before and after the command are refused: clap would keep only the
    /// later ones, and the command would act on another selection than the one asked for.
    pub fn try_from_args<I, T>(args: I) -> Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
        let mut command = Cli::command();
        let mut matches = command.try_get_matches_from_mut(&args)?;
        if let Some(option) = split_selection(&args)? {
            return Err(command.error(
                ErrorKind::ArgumentConflict,
                format!(
                    "{option} is given both before and after the command, where only the later one would count; give it in one place"
                ),
            ));
        }
        let stack_given = matches.value_source("stack") == Some(ValueSource::CommandLine);
        let mut cli =
            Cli::from_arg_matches_mut(&mut matches).map_err(|e| e.format(&mut command))?;
        cli.global.stack_given = stack_given;
        Ok(cli)
    }
}

/// The first selection option that a valid command line gives at more than one level (before and
/// after a command name). clap merges global options into one value per option and does not tell,
/// so each level is parsed on its own here.
fn split_selection(args: &[OsString]) -> Result<Option<&'static str>, clap::Error> {
    let mut level = Cli::command();
    let mut rest = args.to_vec();
    let mut seen: Vec<&str> = Vec::new();
    loop {
        let leaf = !level.has_subcommands();
        let parser = if leaf {
            level.clone()
        } else {
            clap::Command::new("level").allow_external_subcommands(true)
        };
        let matches = Global::augment_args(parser)
            .mut_args(|a| a.global(false))
            .try_get_matches_from(&rest)?;
        for (id, option) in [
            ("stack", "--stack"),
            ("env", "--env"),
            ("targets", "--target"),
        ] {
            if matches.value_source(id) == Some(ValueSource::CommandLine) {
                if seen.contains(&option) {
                    return Ok(Some(option));
                }
                seen.push(option);
            }
        }
        let next = matches.subcommand().filter(|_| !leaf);
        let Some((name, sub)) = next else {
            return Ok(None);
        };
        let Some(command) = level.find_subcommand(name).cloned() else {
            return Ok(None);
        };
        level = command;
        rest = std::iter::once(OsString::from(name))
            .chain(sub.get_many::<OsString>("").into_iter().flatten().cloned())
            .collect();
    }
}

#[derive(Debug, Clone, Args, Default)]
pub struct LockFlags {
    /// Recompute and rewrite ferrum-stack.lock if missing or stale (refused for protected environments).
    #[arg(long)]
    pub update_lock: bool,
}

#[derive(Debug, Clone, Args, Default)]
pub struct DeployFlags {
    #[command(flatten)]
    pub lock: LockFlags,
    /// Confirm a protected environment non-interactively (must equal the environment name).
    #[arg(long, value_name = "ENV")]
    pub confirm: Option<String>,
    /// Deploy outside the environment's maintenance window.
    #[arg(long)]
    pub ignore_maintenance_window: bool,
    /// Take over a Kubernetes deployment Lease held by a run known to be dead.
    #[arg(long)]
    pub force_unlock: bool,
    /// Resume a failed or interrupted run (skips its succeeded steps).
    #[arg(long, value_name = "RUN_ID")]
    pub resume: Option<String>,
    /// Allow the Anvil load test (also needs products.anvil.load.enabled).
    #[arg(long)]
    pub allow_load_test: bool,
    /// Protected environments: allow experimental components (ADR-0009: the stack's profile,
    /// a selected target type, or an infrastructure provider/blueprint being applied).
    #[arg(long)]
    pub allow_experimental: bool,
    /// Explicitly retire a decommissioned VM hostname from DeploymentRecord.vmHosts (repeatable;
    /// refused if the host is still declared in the active inventory).
    #[arg(long = "retire-vm-host", value_name = "HOST")]
    pub retire_vm_host: Vec<String>,
    /// Explicitly accept a new machine identity (host_id) for an active VM hostname rebuilt under
    /// the same inventory alias (repeatable; clears only its recorded vmHostIds binding).
    #[arg(long = "accept-vm-host-id", value_name = "HOST")]
    pub accept_vm_host_id: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum InitTarget {
    Compose,
    Kubernetes,
    Vm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CatalogSection {
    All,
    Suites,
    Products,
    Profiles,
    Providers,
}

#[derive(Debug, Clone, Subcommand)]
pub enum BuildCommand {
    /// Build the Nexus image from the catalog-pinned commit (scripts/build-nexus-image.sh).
    Nexus {
        /// Image name:tag (default ferrum-bastion/nexus:<version>-<short commit>).
        #[arg(long)]
        tag: Option<String>,
        /// Push to this repository and record the digest-pinned reference.
        #[arg(long, value_name = "REPOSITORY")]
        push: Option<String>,
        /// Target platform, e.g. linux/amd64.
        #[arg(long)]
        platform: Option<String>,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Write a commented starter ferrum-stack.yaml and, when the profile runs Edge in file mode and
    /// the file does not exist, gateway/resources.yaml.
    /// `--target compose|kubernetes|vm` picks the target type (default: the profile's first).
    Init {
        #[arg(long, default_value = "local")]
        profile: String,
        /// metadata.name (default: the directory name).
        #[arg(long)]
        name: Option<String>,
        /// metadata.organization.
        #[arg(long, default_value = "example")]
        org: String,
    },
    /// Validate the stack (schema, precedence merge, semantic rules).
    Validate,
    /// Write ferrum-stack.lock (or check it with --check).
    Lock {
        /// Exit 3 if the lock is missing or stale instead of writing it.
        #[arg(long)]
        check: bool,
    },
    /// Render parameter files for an environment.
    Render {
        /// Output directory (default: rendered/ next to the stack file).
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        #[command(flatten)]
        lock: LockFlags,
    },
    /// Show the ordered deployment plan.
    Plan {
        #[command(flatten)]
        lock: LockFlags,
    },
    /// Provision managed infrastructure (tofu/terraform init, plan, apply after confirmation).
    Provision {
        #[command(flatten)]
        flags: DeployFlags,
        /// Apply without prompting (non-protected environments only).
        #[arg(long)]
        yes: bool,
        /// Protected environments: apply a saved plan that destroys or replaces resources.
        #[arg(long)]
        allow_destroy: bool,
    },
    /// Deploy the environment (secrets, database, Edge, Foundry, Nexus, verify).
    Deploy {
        #[command(flatten)]
        flags: DeployFlags,
    },
    /// provision + deploy + verify.
    Apply {
        #[command(flatten)]
        flags: DeployFlags,
        /// Apply infrastructure without prompting (non-protected environments only).
        #[arg(long)]
        yes: bool,
        /// Protected environments: apply a saved plan that destroys or replaces resources.
        #[arg(long)]
        allow_destroy: bool,
    },
    /// Show what is deployed.
    Status {
        /// Write a Markdown summary to <state>/summaries/<stack>/<env>.md.
        #[arg(long)]
        summary: bool,
    },
    /// Health-check a deployed environment.
    Verify {
        /// Allow the Anvil load test (also needs products.anvil.load.enabled).
        #[arg(long)]
        allow_load_test: bool,
    },
    /// Compare a fresh render with what was last deployed.
    Diff,
    /// Compare live state with the last deployment (report only).
    Drift {
        /// Exit 1 when drift is found.
        #[arg(long)]
        fail_on_drift: bool,
    },
    /// Remove what Bastion deployed (managed resources only).
    Destroy {
        /// Confirm non-interactively (must equal the environment name).
        #[arg(long, value_name = "ENV")]
        confirm: Option<String>,
        /// Required in addition to the confirmation for protected environments.
        #[arg(long)]
        allow_protected: bool,
        /// Also delete data: Compose volumes, PersistentVolumeClaims of Bastion-owned releases, a
        /// namespace Bastion created (ownership labels checked).
        #[arg(long)]
        delete_data: bool,
        /// Explicitly acknowledge decommissioned VM hostname(s) no longer in the inventory so
        /// destroy can proceed on remaining hosts and managed infrastructure (repeatable).
        #[arg(long = "retire-vm-host", value_name = "HOST")]
        retire_vm_host: Vec<String>,
        /// Explicitly accept a changed machine identity (host_id) for a VM hostname rebuilt under
        /// the same inventory alias during destroy (repeatable).
        #[arg(long = "accept-vm-host-id", value_name = "HOST")]
        accept_vm_host_id: Vec<String>,
    },
    /// Check local tools against the catalog minimums (exit 6 when a tool the stack needs fails).
    Doctor,
    /// List environments, targets and rollout waves.
    Inventory,
    /// Show the embedded catalog.
    Catalog {
        #[arg(value_enum, default_value_t = CatalogSection::All)]
        section: CatalogSection,
    },
    /// Show deployment history.
    History {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Build images Bastion must build itself.
    #[command(subcommand)]
    Build(BuildCommand),
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Round-48 Sol F1: every `bastion ...` invocation inside `tests/qualification/cloud/run.sh`
    /// must parse cleanly against the real CLI argument definitions.
    #[test]
    fn cloud_qualification_script_cli_invocations_parse() {
        let script = include_str!("../../tests/qualification/cloud/run.sh");
        // Join line continuations so multi-line `bastion ... \` commands are checked in full.
        let mut joined = Vec::new();
        let mut current = String::new();
        for raw in script.lines() {
            let trimmed = raw.trim();
            if let Some(prefix) = trimmed.strip_suffix('\\') {
                current.push_str(prefix.trim_end());
                current.push(' ');
            } else {
                current.push_str(trimmed);
                joined.push(std::mem::take(&mut current));
            }
        }
        let mut checked = 0usize;
        for line in joined {
            if line.starts_with('#') || line.starts_with("bastion()") {
                continue;
            }
            let Some(pos) = line.find("bastion ") else {
                continue;
            };
            // Ensure `bastion` is a standalone word (start of line or preceded by whitespace).
            if pos > 0 && !line.as_bytes()[pos - 1].is_ascii_whitespace() {
                continue;
            }
            let after = &line[pos + "bastion ".len()..];
            let mut argv = vec!["ferrum-bastion".to_string()];
            for tok in after.split_whitespace() {
                if tok.starts_with('>') || tok.starts_with("2>") || tok == "||" || tok == "&&" {
                    break;
                }
                let cleaned = tok
                    .trim_matches('"')
                    .replace("$ENV_NAME", "qual")
                    .replace("$WORK", "/tmp/qual");
                argv.push(cleaned);
            }
            assert!(argv.len() >= 2, "empty bastion invocation in line: {line}");
            Cli::try_parse_from(&argv).unwrap_or_else(|err| {
                panic!("cloud qualification CLI invocation failed to parse ({argv:?}): {err}")
            });
            checked += 1;
        }
        assert!(
            checked >= 6,
            "expected at least 6 bastion invocations in cloud/run.sh, found {checked}"
        );
    }
}
