//! Exit codes, diagnostics and the CLI error type.
//!
//! Exit codes are part of the CLI's stable interface (documented in `cli/README.md` and
//! `--help`):
//!
//! | Code | Meaning |
//! |---|---|
//! | 0 | success |
//! | 1 | runtime or tool failure |
//! | 2 | usage or validation error |
//! | 3 | compatibility violation (suite, catalog, lockfile, qualification status) |
//! | 4 | partial failure (some targets failed) |
//! | 5 | refused by safety policy, or approval/confirmation required |
//! | 6 | missing dependency (tool not installed or too old) |

use serde::Serialize;
use std::fmt;

/// Process exit status of the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exit {
    Success,
    Failure,
    Usage,
    Compatibility,
    Partial,
    Policy,
    MissingDependency,
}

impl Exit {
    pub fn code(self) -> u8 {
        match self {
            Exit::Success => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::Compatibility => 3,
            Exit::Partial => 4,
            Exit::Policy => 5,
            Exit::MissingDependency => 6,
        }
    }
}

/// Category of a semantic rule; decides the exit code when the rule fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// Structural or semantic validation (exit 2).
    Validation,
    /// Suite/catalog/qualification compatibility (exit 3).
    Compatibility,
    /// Safety policy (protected environments, ownership) (exit 5).
    Policy,
}

impl Category {
    pub fn exit(self) -> Exit {
        match self {
            Category::Validation => Exit::Usage,
            Category::Compatibility => Exit::Compatibility,
            Category::Policy => Exit::Policy,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// One finding of schema or semantic validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub code: String,
    pub severity: Severity,
    pub category: Category,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// JSON pointer into the stack document (or effective spec) the finding refers to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

impl Diagnostic {
    pub fn error(code: &str, category: Category, message: impl Into<String>) -> Self {
        Diagnostic {
            code: code.to_string(),
            severity: Severity::Error,
            category,
            message: message.into(),
            hint: None,
            path: None,
            environment: None,
            target: None,
        }
    }

    pub fn warning(code: &str, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Warning,
            ..Diagnostic::error(code, Category::Validation, message)
        }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn env(mut self, env: &str) -> Self {
        self.environment = Some(env.to_string());
        self
    }

    pub fn target(mut self, target: &str) -> Self {
        self.target = Some(target.to_string());
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sev = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(f, "{sev}[{}]", self.code)?;
        if let Some(env) = &self.environment {
            write!(f, " env={env}")?;
        }
        if let Some(t) = &self.target {
            write!(f, " target={t}")?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(p) = &self.path {
            write!(f, " (at {p})")?;
        }
        if let Some(h) = &self.hint {
            write!(f, "\n  hint: {h}")?;
        }
        Ok(())
    }
}

/// Exit status implied by a set of diagnostics (errors only). Validation wins over
/// compatibility, which wins over policy, so the most fundamental problem is fixed first.
pub fn exit_for(diags: &[Diagnostic]) -> Exit {
    diags
        .iter()
        .filter(|d| d.is_error())
        .map(|d| d.category)
        .min()
        .map(Category::exit)
        .unwrap_or(Exit::Success)
}

/// The CLI error: an exit status, a stable code, a message and optional diagnostics.
#[derive(Debug, Clone)]
pub struct BastionError {
    pub exit: Exit,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl BastionError {
    pub fn new(exit: Exit, code: &str, message: impl Into<String>) -> Self {
        BastionError {
            exit,
            code: code.to_string(),
            message: message.into(),
            hint: None,
            diagnostics: Vec::new(),
        }
    }

    pub fn usage(code: &str, message: impl Into<String>) -> Self {
        Self::new(Exit::Usage, code, message)
    }

    pub fn failure(code: &str, message: impl Into<String>) -> Self {
        Self::new(Exit::Failure, code, message)
    }

    pub fn compat(code: &str, message: impl Into<String>) -> Self {
        Self::new(Exit::Compatibility, code, message)
    }

    pub fn policy(code: &str, message: impl Into<String>) -> Self {
        Self::new(Exit::Policy, code, message)
    }

    pub fn missing(code: &str, message: impl Into<String>) -> Self {
        Self::new(Exit::MissingDependency, code, message)
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_diagnostics(mut self, diags: Vec<Diagnostic>) -> Self {
        self.diagnostics = diags;
        self
    }

    /// Error built from failing diagnostics (validation report).
    pub fn from_diagnostics(message: impl Into<String>, diags: Vec<Diagnostic>) -> Self {
        let exit = exit_for(&diags);
        let code = diags
            .iter()
            .find(|d| d.is_error() && d.category.exit() == exit)
            .map(|d| d.code.clone())
            .unwrap_or_else(|| "BST-1000".to_string());
        BastionError {
            exit: if exit == Exit::Success {
                Exit::Usage
            } else {
                exit
            },
            code,
            message: message.into(),
            hint: None,
            diagnostics: diags,
        }
    }

    pub fn io(context: impl fmt::Display, err: std::io::Error) -> Self {
        Self::failure("BST-9001", format!("{context}: {err}"))
    }
}

impl fmt::Display for BastionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for BastionError {}

pub type Result<T, E = BastionError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_stable() {
        assert_eq!(Exit::Success.code(), 0);
        assert_eq!(Exit::Failure.code(), 1);
        assert_eq!(Exit::Usage.code(), 2);
        assert_eq!(Exit::Compatibility.code(), 3);
        assert_eq!(Exit::Partial.code(), 4);
        assert_eq!(Exit::Policy.code(), 5);
        assert_eq!(Exit::MissingDependency.code(), 6);
    }

    #[test]
    fn validation_wins_over_policy() {
        let d = vec![
            Diagnostic::error("BST-1", Category::Policy, "p"),
            Diagnostic::error("BST-2", Category::Validation, "v"),
            Diagnostic::warning("BST-3", "w"),
        ];
        assert_eq!(exit_for(&d), Exit::Usage);
        let e = BastionError::from_diagnostics("failed", d);
        assert_eq!(e.code, "BST-2");
    }

    #[test]
    fn warnings_do_not_fail() {
        assert_eq!(
            exit_for(&[Diagnostic::warning("BST-3", "w")]),
            Exit::Success
        );
    }
}
