//! `ferrum-bastion` binary entry point.

use ferrum_bastion::app;
use ferrum_bastion::cli::Cli;
use ferrum_bastion::runner::SystemRunner;
use std::io::{BufRead, IsTerminal, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    // A usage error is printed as text to stderr (exit 2), `--help` and `--version` to stdout
    // (exit 0): both before `-o json` applies.
    let cli = Cli::try_from_args(std::env::args_os()).unwrap_or_else(|e| e.exit());
    ferrum_bastion::runner::install_interrupt_handler();
    let ci = std::env::var("CI").is_ok_and(|v| !v.is_empty() && v != "false" && v != "0");
    let interactive = !cli.global.non_interactive && !ci && std::io::stdin().is_terminal();
    let prompt = |question: &str| -> Option<String> {
        let mut err = std::io::stderr();
        let _ = write!(err, "{question}");
        let _ = err.flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).ok()?;
        Some(line)
    };
    let runner = SystemRunner;
    let code = app::run(
        &cli,
        &runner,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
        interactive,
        &prompt,
    );
    ExitCode::from(code)
}
