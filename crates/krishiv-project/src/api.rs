// SPDX-License-Identifier: Apache-2.0
//! The platform's deployment API as the commands call it: the proposed routes.
//!
//! | Route | Does |
//! |---|---|
//! | `PUT /api/v1/w/{ws}/projects/{project}/bundles/{version}` | Uploads a bundle (a tar of `krishiv.yaml` and the files it names). Content-addressed, so a repeat is a no-op |
//! | `POST /api/v1/w/{ws}/projects:suffix` | `{"suffix"}`: what the caller's own names end in, for a target with `isolate: per-user` |
//! | `GET /api/v1/w/{ws}/{saved-queries,dashboards,alerts}?name={name}` | `{"items"}` with each object's `id` and `name`: how the id of a named object is found |
//! | `GET /api/v1/w/{ws}/{saved-queries,dashboards,alerts}/{id}/export` | `{"address", "spec"}`: the object as a project declares it |
//! | `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan` | Makes a [`Plan`](crate::plan::Plan) of a project's resources, or of going back to an earlier deployment, against what the target runs |
//! | `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments` | Applies the stored plan `plan`; 409 when the target or an object moved since (`deploy` and `rollback` exit 6) |
//! | `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments` | The target's deployments, newest first |
//! | `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{id}` | One deployment with each resource's state |
//!
//! The platform reads no `krishiv.yaml`: the plan request carries the resolved resources. A rollback is a plan like
//! any other, so it is shown, checked and deployed the same way.
//!
//! A refusal lists what it is about in the error's `details`: for an `invalid_request`, the list of field problems
//! itself (`[{field, problem}]`, `field` is `resources.<address>[.spec.<field>]`); otherwise an object with
//! `deployments` (`{id, version, by}`, what a rollback can go back to) or `objects` (`{address}`).

#[cfg(feature = "commands")]
use serde_json::{Value, json};

use crate::plan::Version;
use crate::{Address, Kind};

/// The error class of a plan request whose bundle the platform no longer has: upload it again.
pub const BUNDLE_GONE: &str = "KRISHIV_PROJECT_BUNDLE_GONE";

/// The path prefix of one target.
#[must_use]
pub fn target_path(workspace: &str, project: &str, target: &str) -> String {
    format!("/api/v1/w/{workspace}/projects/{project}/targets/{target}")
}

/// The path a bundle is uploaded to. The version's `:` is encoded: in the last segment of a path a plain one starts
/// the name of an action.
#[must_use]
pub fn bundle_path(workspace: &str, project: &str, version: &Version) -> String {
    format!(
        "/api/v1/w/{workspace}/projects/{project}/bundles/{}",
        version.as_str().replace(':', "%3A")
    )
}

/// The path that answers the caller's own suffix.
#[must_use]
pub fn suffix_path(workspace: &str) -> String {
    format!("/api/v1/w/{workspace}/projects:suffix")
}

/// The list that holds `address`, narrowed to its name; `None` for a kind the platform does not export. The export
/// route takes an object's id, and this list is where the id is found.
#[must_use]
pub fn object_list_path(workspace: &str, address: &Address) -> Option<String> {
    let collection = collection(address.kind())?;
    let name = address.name();
    Some(format!("/api/v1/w/{workspace}/{collection}?name={name}"))
}

/// The path that answers the object `id`, of the kind of `address`, as a project declares it; `None` for a kind the
/// platform does not export.
#[must_use]
pub fn export_path(workspace: &str, address: &Address, id: &str) -> Option<String> {
    let collection = collection(address.kind())?;
    Some(format!("/api/v1/w/{workspace}/{collection}/{id}/export"))
}

fn collection(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::SavedQuery => Some("saved-queries"),
        Kind::Dashboard => Some("dashboards"),
        Kind::Alert => Some("alerts"),
        Kind::Schema | Kind::Table | Kind::Compute | Kind::Job | Kind::Secret => None,
    }
}

/// The body of `deployments:plan`.
#[cfg(feature = "commands")]
#[derive(Debug, Clone, PartialEq)]
pub enum PlanRequest {
    /// A plan of the project as it is in the folder.
    Project {
        /// An uploaded bundle.
        bundle: Version,
        /// Every parameter with the value the resources were resolved with.
        params: std::collections::BTreeMap<String, String>,
        /// The resolved resources, each `{"address", "spec"}`.
        resources: Vec<Value>,
        /// The identity the jobs run as; the deployer when absent.
        run_as: Option<String>,
        /// How names are kept apart.
        isolate: crate::manifest::Isolation,
    },
    /// A plan of going back to an earlier deployment.
    Rollback {
        /// A deployment's id, or a version; the newest one that ended well and differs when absent.
        to: Option<String>,
        /// Another identity for the jobs than that deployment's.
        run_as: Option<String>,
    },
}

#[cfg(feature = "commands")]
impl PlanRequest {
    /// The JSON that is sent. What is absent is left out.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut doc = json!({});
        match self {
            Self::Project {
                bundle,
                params,
                resources,
                run_as,
                isolate,
            } => {
                doc["bundle"] = bundle.as_str().into();
                doc["params"] = json!(params);
                doc["resources"] = json!(resources);
                if let Some(run_as) = run_as {
                    doc["run_as"] = json!(run_as);
                }
                if *isolate == crate::manifest::Isolation::PerUser {
                    doc["isolate"] = "per-user".into();
                }
            }
            Self::Rollback { to, run_as } => {
                doc["rollback"] = json!({});
                for (key, value) in [("to", to), ("run_as", run_as)] {
                    if let Some(value) = value {
                        doc["rollback"][key] = json!(value);
                    }
                }
            }
        }
        doc
    }
}

/// The body of `deployments`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployRequest {
    /// The id of the plan to apply, exactly as reviewed.
    pub plan: String,
}

#[cfg(feature = "commands")]
impl DeployRequest {
    /// The JSON that is sent.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({"plan": self.plan})
    }
}

/// A deployment as the platform reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// The platform's id.
    pub id: String,
    /// The version deployed.
    pub version: Version,
    /// The version it replaced.
    pub previous: Option<Version>,
    /// Overall state.
    pub state: DeploymentState,
    /// Who deployed it.
    pub by: String,
    /// One entry per resource.
    pub resources: Vec<ResourceState>,
}

/// A deployment's overall state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentState {
    /// Holding the lock, bringing resources to the version.
    Applying,
    /// Every resource is at the version.
    Done,
    /// At least one resource failed; the others are at the version.
    Partial,
    /// Someone stopped it. What was applied stays; the other resources were not run.
    Cancelled,
    /// It ended, and a later deployment or a rollback replaced it.
    Superseded,
}

impl DeploymentState {
    /// Reads the word the platform uses.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "applying" => Some(Self::Applying),
            "done" => Some(Self::Done),
            "partial" => Some(Self::Partial),
            "cancelled" => Some(Self::Cancelled),
            "superseded" => Some(Self::Superseded),
            _ => None,
        }
    }
}

/// One resource of a deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceState {
    /// The address, as in the project.
    pub address: String,
    /// The platform's id of the object; kept across updates.
    pub object_id: Option<String>,
    /// How far it is.
    pub state: ResourceProgress,
    /// Why it failed or was not run.
    pub error: Option<String>,
}

/// How far one resource of a deployment is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceProgress {
    /// Waiting for its turn, or being changed.
    Pending,
    /// At the version.
    Done,
    /// Its change failed.
    Failed,
    /// Never started: the deployment was cancelled, or something it needs failed.
    NotRun,
}

impl ResourceProgress {
    /// Reads the word the platform uses.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "pending" => Some(Self::Pending),
            "done" => Some(Self::Done),
            "failed" => Some(Self::Failed),
            "not_run" => Some(Self::NotRun),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::target_path;

    #[test]
    fn target_routes_follow_the_workspace_prefix() {
        assert_eq!(
            target_path("analytics", "sales", "staging"),
            "/api/v1/w/analytics/projects/sales/targets/staging"
        );
    }
}
