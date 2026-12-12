// SPDX-License-Identifier: Apache-2.0
//! Errors and the published exit codes.

/// The `krishiv` exit codes the project commands use; the numbers are public and never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum ExitCode {
    /// Done.
    Ok = 0,
    /// The command ran and failed; for `check`, findings.
    Failed = 1,
    /// Usage: a bad flag, a missing argument, an answer needed while input is off.
    Usage = 2,
    /// Not run: a guard stopped it, e.g. a plan that no longer matches the server.
    NotRun = 3,
    /// Not signed in, the sign-in expired, or permission denied.
    Auth = 4,
    /// The named object does not exist.
    NotFound = 5,
    /// Conflict: the target changed since the plan was made, or another deploy holds its lock.
    Conflict = 6,
}

impl ExitCode {
    /// The process exit code.
    #[must_use]
    pub fn code(self) -> i32 {
        self as i32
    }
}

/// An error of a project command.
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    /// The project file is missing or not valid.
    #[error("{path}: {message}")]
    Invalid {
        /// The file.
        path: String,
        /// What is wrong, with the line where known.
        message: String,
    },
    /// The command was given something it cannot use.
    #[error("{0}")]
    Usage(String),
    /// A resource address is not `kind/name`, or names a kind this version does not know.
    #[error("bad address `{address}`: {reason}")]
    Address {
        /// The text as written.
        address: String,
        /// Why it was refused.
        reason: String,
    },
    /// The named target is not in `krishiv.yaml`.
    #[error("no target `{0}` in krishiv.yaml")]
    NoTarget(String),
    /// The target changed since the plan was made; run `krishiv plan` again.
    #[error(
        "target `{target}` is at version {actual}, the plan was made against {planned}; run `krishiv plan -t {target}` again"
    )]
    Stale {
        /// The target.
        target: String,
        /// The version the plan expected.
        planned: String,
        /// The version the server has.
        actual: String,
    },
    /// What the command ran did not succeed.
    #[error("{0}")]
    Failed(String),
    /// The command is part of the draft and not built yet.
    #[error("`krishiv {0}` is not built yet")]
    NotBuilt(&'static str),
    /// Reading or writing a file failed.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: String,
        /// The error.
        #[source]
        source: std::io::Error,
    },
}

impl ProjectError {
    /// The exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Invalid { .. } | Self::Usage(_) | Self::Address { .. } | Self::NoTarget(_) => {
                ExitCode::Usage
            }
            Self::Stale { .. } => ExitCode::Conflict,
            Self::Failed(_) | Self::NotBuilt(_) | Self::Io { .. } => ExitCode::Failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ExitCode, ProjectError};

    #[test]
    fn codes_are_the_published_numbers() {
        let codes: Vec<i32> = [
            ExitCode::Ok,
            ExitCode::Failed,
            ExitCode::Usage,
            ExitCode::NotRun,
            ExitCode::Auth,
            ExitCode::NotFound,
            ExitCode::Conflict,
        ]
        .into_iter()
        .map(ExitCode::code)
        .collect();
        assert_eq!(codes, [0, 1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_stale_plan_is_a_conflict() {
        let e = ProjectError::Stale {
            target: "staging".into(),
            planned: "a".into(),
            actual: "b".into(),
        };
        assert_eq!(e.exit_code(), ExitCode::Conflict);
    }
}
