//! Errors that carry the process exit code the CLI must return.
//!
//! Every user-visible failure is a single line: the CLI never prints a
//! backtrace and never panics on I/O.

use std::fmt;

/// The workload (or the command) succeeded.
pub const EXIT_OK: u8 = 0;
/// The command failed, or the workload reported `failed`.
pub const EXIT_FAILURE: u8 = 1;
/// The command line was unusable, or a stream ended without a terminal event.
pub const EXIT_USAGE: u8 = 2;
/// The local agent could not be reached.
pub const EXIT_AGENT_DOWN: u8 = 3;
/// A coordinator could not be reached.
pub const EXIT_COORDINATOR_DOWN: u8 = 4;
/// The user interrupted the run with Ctrl-C.
pub const EXIT_INTERRUPTED: u8 = 130;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub code: u8,
    pub message: String,
    /// Print the message exactly as written, without an `error: ` prefix.
    pub verbatim: bool,
}

impl CliError {
    pub fn new(code: u8, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            verbatim: false,
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(EXIT_USAGE, message)
    }

    /// The single canonical "the agent is not running" line.
    pub fn agent_down(port: u16) -> Self {
        Self {
            code: EXIT_AGENT_DOWN,
            message: format!(
                "mesh-agent is not running on this device (tried 127.0.0.1:{port}); \
                 start it with: mesh-agent --coordinator <url>"
            ),
            verbatim: true,
        }
    }

    /// The agent has no identity yet, which means it has never run with this
    /// data directory. Still one line, but it names the directory to pass.
    pub fn agent_identity_missing(port: u16, identity_path: &std::path::Path) -> Self {
        Self {
            code: EXIT_AGENT_DOWN,
            message: format!(
                "mesh-agent is not running on this device (no identity at {}, tried 127.0.0.1:{port}); \
                 start it with: mesh-agent --data-dir <dir> --coordinator <url>",
                identity_path.display()
            ),
            verbatim: true,
        }
    }

    pub fn coordinator_down(base: &str) -> Self {
        Self {
            code: EXIT_COORDINATOR_DOWN,
            message: format!(
                "coordinator {base} is unreachable; start it with: mesh-daemon --port 8080 \
                 (or pass --coordinator <url>)"
            ),
            verbatim: true,
        }
    }

    pub fn no_coordinator() -> Self {
        Self {
            code: EXIT_USAGE,
            message: "no coordinator configured; pass --coordinator <url> or start mesh-agent with: \
                      mesh-agent --coordinator <url>"
                .to_string(),
            verbatim: true,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_down_is_one_exact_line() {
        let error = CliError::agent_down(9797);
        assert_eq!(error.code, EXIT_AGENT_DOWN);
        assert!(error.verbatim);
        assert_eq!(
            error.message,
            "mesh-agent is not running on this device (tried 127.0.0.1:9797); \
             start it with: mesh-agent --coordinator <url>"
        );
        assert!(!error.message.contains('\n'));
    }

    #[test]
    fn usage_errors_are_prefixed_by_the_caller() {
        let error = CliError::usage("missing program");
        assert_eq!(error.code, EXIT_USAGE);
        assert!(!error.verbatim);
    }
}
