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

    /// The code with this number; any number not listed above is a plain failure.
    #[cfg(feature = "commands")]
    fn of(code: i32) -> Self {
        [
            Self::Usage,
            Self::NotRun,
            Self::Auth,
            Self::NotFound,
            Self::Conflict,
        ]
        .into_iter()
        .find(|known| known.code() == code)
        .unwrap_or(Self::Failed)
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
    /// The platform could not be reached, refused the sign-in, or answered with an error.
    #[cfg(feature = "commands")]
    #[error(transparent)]
    Platform(#[from] krishiv_client::session::Error),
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
    /// The `--json` form, the same object for every `krishiv` command.
    #[cfg(feature = "commands")]
    pub(crate) fn to_json(&self) -> serde_json::Value {
        if let Self::Platform(e) = self {
            return e.to_json();
        }
        let code = match self.exit_code() {
            ExitCode::Usage => "usage",
            ExitCode::Conflict => "conflict",
            _ => "failed",
        };
        serde_json::json!({"error": {
            "code": code,
            "class": null,
            "sqlstate": null,
            "message": self.to_string(),
            "hint": null,
            "request_id": null,
        }})
    }

    /// The exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Invalid { .. } | Self::Usage(_) | Self::Address { .. } | Self::NoTarget(_) => {
                ExitCode::Usage
            }
            Self::Stale { .. } => ExitCode::Conflict,
            #[cfg(feature = "commands")]
            Self::Platform(e) => ExitCode::of(e.exit_code()),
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

    #[cfg(feature = "commands")]
    #[test]
    fn the_json_form_has_every_field_of_a_platform_error() {
        let doc = ProjectError::NoTarget("qa".into()).to_json();
        let error = doc.get("error").and_then(serde_json::Value::as_object);
        let keys: Vec<_> = error.into_iter().flat_map(|e| e.keys()).collect();
        let answer = krishiv_client::session::Answer::new(404, Vec::new());
        let platform = answer.ok().err().map(|e| ProjectError::from(e).to_json());
        let platform = platform.as_ref().and_then(|d| d.get("error")?.as_object());
        let platform_keys: Vec<_> = platform.into_iter().flat_map(|e| e.keys()).collect();
        assert_eq!(keys, platform_keys);
        assert_eq!(doc["error"]["code"], "usage");
        assert_eq!(doc["error"]["message"], "no target `qa` in krishiv.yaml");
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
