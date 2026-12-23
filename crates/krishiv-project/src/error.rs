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
    pub(crate) fn of(code: i32) -> Self {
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
    /// Not every resource reached the version, and another deployment or a rollback has replaced this one.
    #[error(
        "deployment {id} did not finish everything and was replaced by a later change to `{target}`"
    )]
    Superseded {
        /// The target.
        target: String,
        /// The platform's id of the deployment.
        id: String,
    },
    /// The target is no longer at the version a saved plan was made at.
    #[error("`{0}` has moved since the plan was made; make a new plan")]
    Moved(String),
    /// The target has no such version to go back to.
    #[error("{0}")]
    NoVersion(String),
    /// The answer to the question was no.
    #[error("not confirmed; the target is unchanged")]
    Declined,
    /// What the command ran did not succeed.
    #[error("{0}")]
    Failed(String),
    /// The platform accepted a deployment, and how it ended is not known. Always exit 1: a code that says "not run"
    /// or "denied" would be about the read, while the target may have changed.
    #[cfg(feature = "commands")]
    #[error(
        "the platform accepted the deployment{}, and how it ended is not known: {why}; look at {path}",
        .id.as_ref().map(|id| format!(" {id}")).unwrap_or_default()
    )]
    Unknown {
        /// The platform's id of the deployment, when it gave one.
        id: Option<String>,
        /// Where its state can be read.
        path: String,
        /// Why it is not known.
        why: String,
        /// The failed read, when there was one.
        #[source]
        source: Option<Box<krishiv_client::session::Error>>,
    },
    /// The request to deploy went out and no usable answer came back. Always exit 1, as [`Self::Unknown`].
    #[cfg(feature = "commands")]
    #[error("the deployment may have been accepted: {source}; look at {path}")]
    Unanswered {
        /// Where the target's deployments can be read.
        path: String,
        /// What went wrong.
        #[source]
        source: krishiv_client::session::Error,
    },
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
    /// What the platform lists beside its message, one line each: problems of a plan, deployments a rollback can
    /// go back to, or objects that stop a removal.
    #[cfg(feature = "commands")]
    pub(crate) fn details(&self) -> Vec<String> {
        use serde_json::Value;

        let Self::Platform(e) = self else {
            return Vec::new();
        };
        let items = |key: &str| {
            let list = e
                .details()
                .and_then(|d| d.as_object()?.get(key)?.as_array());
            list.into_iter().flatten()
        };
        let text = |item: &Value, key: &str| {
            let text = item.get(key).and_then(Value::as_str);
            text.map(krishiv_client::session::printable)
        };
        let words = |parts: Vec<Option<String>>| {
            let parts: Vec<_> = parts.into_iter().flatten().collect();
            (!parts.is_empty()).then(|| parts.join("  "))
        };
        // An `invalid_request` lists its field problems as `details` itself; `field` is
        // `resources.<address>[.spec.<field>]`.
        let fields = e.details().and_then(Value::as_array).into_iter().flatten();
        let problems = fields.filter_map(|p| {
            let problem = text(p, "problem")?;
            Some(match text(p, "field") {
                Some(field) => format!("{field}: {problem}"),
                None => problem,
            })
        });
        let deployments = items("deployments").filter_map(|d| {
            let version = text(d, "version").and_then(|v| crate::plan::Version::parse(&v));
            let version = version.map(|v| format!("version {}", v.short()));
            words(vec![text(d, "id"), version, text(d, "by")])
        });
        let objects = items("objects").filter_map(|o| text(o, "address"));
        problems.chain(deployments).chain(objects).collect()
    }

    /// The `--json` form, the same object for every `krishiv` command.
    #[cfg(feature = "commands")]
    pub(crate) fn to_json(&self) -> serde_json::Value {
        if let Self::Platform(e) = self {
            return e.to_json();
        }
        let code = match self.exit_code() {
            ExitCode::Usage => "usage",
            ExitCode::Conflict => "conflict",
            ExitCode::NotFound => "not_found",
            ExitCode::NotRun => "not_run",
            _ => "failed",
        };
        let mut doc = serde_json::json!({"error": {
            "code": code,
            "class": null,
            "sqlstate": null,
            "message": self.to_string(),
            "hint": null,
            "request_id": null,
        }});
        // The failed request is told apart from the command: its code says nothing about the deployment.
        let (id, cause) = match self {
            Self::Unknown { id, source, .. } => (id.as_deref(), source.as_deref()),
            Self::Unanswered { source, .. } => (None, Some(source)),
            _ => return doc,
        };
        doc["error"]["deployment"] = id.into();
        doc["error"]["cause"] =
            cause.map_or(serde_json::Value::Null, |e| e.to_json()["error"].take());
        doc
    }

    /// The exit code for this error.
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Invalid { .. } | Self::Usage(_) | Self::Address { .. } | Self::NoTarget(_) => {
                ExitCode::Usage
            }
            Self::Superseded { .. } | Self::Moved(_) => ExitCode::Conflict,
            Self::NoVersion(_) => ExitCode::NotFound,
            Self::Declined => ExitCode::NotRun,
            #[cfg(feature = "commands")]
            Self::Platform(e) => ExitCode::of(e.exit_code()),
            #[cfg(feature = "commands")]
            Self::Unknown { .. } | Self::Unanswered { .. } => ExitCode::Failed,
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

    #[cfg(feature = "commands")]
    #[test]
    fn an_accepted_deployment_is_never_reported_by_the_code_of_a_read() {
        // Each of these alone would be exit 3, 4 and 5.
        for (status, cause) in [(429, 3), (403, 4), (404, 5)] {
            let answer = krishiv_client::session::Answer::new(status, Vec::new());
            let source = answer.ok().err().map(Box::new);
            assert_eq!(source.as_ref().map(|e| e.exit_code()), Some(cause));
            let of_read = source.as_ref().map(|e| e.to_json()["error"]["code"].take());
            let lost = ProjectError::Unknown {
                id: Some("d1".into()),
                path: "/deployments/d1".into(),
                why: "it could not be read".into(),
                source,
            };
            assert_eq!(lost.exit_code(), ExitCode::Failed, "{status}");
            let error = lost.to_json()["error"].take();
            assert_eq!(error["code"], "failed", "{status}");
            assert_eq!(error["deployment"], "d1");
            assert_eq!(Some(error["cause"]["code"].clone()), of_read);
            let message = error["message"].as_str().unwrap_or("");
            assert!(message.contains("accepted the deployment d1,"), "{message}");
        }
    }

    #[test]
    fn a_replaced_deployment_is_a_conflict() {
        let e = ProjectError::Superseded {
            target: "staging".into(),
            id: "d1".into(),
        };
        assert_eq!(e.exit_code(), ExitCode::Conflict);
    }
}
