// SPDX-License-Identifier: Apache-2.0
//! The model of `krishiv.yaml` after parsing: the project, its targets and its resources.
//!
//! ```yaml
//! format: 1
//! project: sales-analytics
//! params:
//!   schema: { type: string, default: sales }
//! targets:
//!   dev:     { platform: https://dev.example.com, workspace: analytics, default: true, isolate: per-user }
//!   staging: { platform: https://dev.example.com, workspace: analytics-staging }
//!   prod:
//!     platform: https://example.com
//!     workspace: analytics
//!     run_as: svc-sales
//!     patch: { job/daily_revenue.trigger.cron: "0 1 * * *" }
//! resources:
//!   schema/workspace.${schema}: {}
//!   compute/etl-small: { size: small, idle_stop: 20m }
//!   job/daily_revenue:
//!     compute: etl-small
//!     trigger: { cron: "0 2 * * *", tz: Europe/Stockholm }
//!     retries: 2
//!     tasks:
//!       load:   { sql: sql/load_orders.sql }
//!       rollup: { sql: sql/rollup.sql, after: load }
//! ```
//!
//! [`Project::parse`] reads the text, [`Project::open`] a project's folder.

use std::collections::BTreeMap;

use crate::Address;

/// A parsed project.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    /// `format:`, the format version.
    pub format: u32,
    /// `project:`, the name the platform keys deployments by within a workspace.
    pub name: String,
    /// `params:`, typed values usable as `${name}` in any field except a file path.
    pub params: BTreeMap<String, Param>,
    /// `targets:`, by name.
    pub targets: BTreeMap<String, Target>,
    /// `resources:`, by address.
    pub resources: BTreeMap<Address, Resource>,
}

impl Project {
    /// The target `-t` names, or the one marked `default: true` when `-t` is absent.
    #[must_use]
    pub fn target(&self, name: Option<&str>) -> Option<(&str, &Target)> {
        match name {
            Some(n) => self.targets.get_key_value(n).map(|(k, v)| (k.as_str(), v)),
            None => self
                .targets
                .iter()
                .find(|(_, t)| t.default)
                .map(|(k, v)| (k.as_str(), v)),
        }
    }
}

/// A typed parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Param {
    /// The type the value is checked against.
    pub kind: ParamKind,
    /// The value when the target does not set one.
    pub default: Option<String>,
}

/// The types a parameter can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// Any text.
    String,
    /// An e-mail address.
    Email,
    /// A whole number.
    Integer,
}

impl ParamKind {
    /// What a value of this kind must be, when `value` is not.
    pub(crate) fn refuses(self, value: &str) -> Option<&'static str> {
        let (ok, wanted) = match self {
            Self::String => (true, "text"),
            Self::Integer => (value.parse::<i64>().is_ok(), "a whole number"),
            Self::Email => (
                value
                    .split_once('@')
                    .is_some_and(|(user, host)| !user.is_empty() && host.contains('.'))
                    && !value.contains(char::is_whitespace),
                "an e-mail address",
            ),
        };
        (!ok).then_some(wanted)
    }
}

/// Where a project deploys to.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// The platform's URL; the profile signed in to it is used.
    pub platform: String,
    /// The workspace on that platform.
    pub workspace: String,
    /// Used when `-t` is absent; at most one target has it.
    pub default: bool,
    /// How names are kept apart from other people's deployments of the same project.
    pub isolate: Isolation,
    /// The identity jobs run as; the deployer when absent.
    pub run_as: Option<String>,
    /// Overrides by `address.field.path`: explicit, never a deep merge.
    pub patch: BTreeMap<String, String>,
    /// The resources `patch` names, as this target has them.
    pub patched: BTreeMap<Address, Resource>,
    /// Parameter values for this target.
    pub params: BTreeMap<String, String>,
}

/// Name isolation of a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Isolation {
    /// Names as written.
    #[default]
    None,
    /// Names get `_<user>` and triggers are paused, so two developers never collide.
    PerUser,
}

/// A declared resource.
#[derive(Debug, Clone, PartialEq)]
pub enum Resource {
    /// `schema/...`: a name only.
    Schema,
    /// `table/...`.
    Table {
        /// Never dropped by a deploy, whatever the plan says.
        protect: bool,
        /// A file with the column list, relative to the project root.
        columns: Option<String>,
    },
    /// `compute/...`.
    Compute {
        /// A size name the platform offers.
        size: String,
        /// Stop after this long idle, e.g. `20m`.
        idle_stop: Option<String>,
    },
    /// `job/...`.
    Job(Job),
    /// `secret/...`: a name only.
    Secret,
    /// `saved_query/...`, `dashboard/...` or `alert/...`.
    Document(Document),
}

/// A saved query, a dashboard or an alert as the project declares it. The platform defines and checks its fields;
/// this crate reads only those that name another resource or hold SQL.
#[derive(Debug, Clone, PartialEq)]
pub struct Document(pub(crate) crate::yaml::Node);

/// A job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    /// The compute's name (`compute/<name>` in this project, or one that exists on the platform).
    pub compute: String,
    /// When it runs; manual only when absent.
    pub trigger: Option<Trigger>,
    /// Retries of a failed task.
    pub retries: u32,
    /// The tasks by name, run in the order `after` gives.
    pub tasks: BTreeMap<String, Task>,
}

/// When a job runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trigger {
    /// A five-field cron expression in a time zone.
    Cron {
        /// `0 2 * * *`.
        expr: String,
        /// An IANA zone; UTC when absent.
        tz: Option<String>,
    },
}

/// One task of a job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// What it runs.
    pub run: TaskRun,
    /// The tasks that must finish first.
    pub after: Vec<String>,
}

/// What a task runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskRun {
    /// A SQL file, relative to the project root.
    Sql(String),
    /// A Python file, relative to the project root.
    Python(String),
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{Isolation, Project, Target};

    fn target(default: bool) -> Target {
        Target {
            platform: "https://dev.example.com".into(),
            workspace: "analytics".into(),
            default,
            isolate: Isolation::None,
            run_as: None,
            patch: BTreeMap::new(),
            patched: BTreeMap::new(),
            params: BTreeMap::new(),
        }
    }

    #[test]
    fn no_dash_t_means_the_default_target() {
        let p = Project {
            format: 1,
            name: "p".into(),
            params: BTreeMap::new(),
            targets: [
                ("dev".to_owned(), target(true)),
                ("staging".to_owned(), target(false)),
            ]
            .into(),
            resources: BTreeMap::new(),
        };
        assert_eq!(p.target(None).map(|t| t.0), Some("dev"));
        assert_eq!(p.target(Some("staging")).map(|t| t.0), Some("staging"));
        assert!(p.target(Some("prod")).is_none());
    }
}
