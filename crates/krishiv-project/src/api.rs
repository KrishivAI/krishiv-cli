// SPDX-License-Identifier: Apache-2.0
//! The platform's deployment API as the commands call it: the proposed routes.
//!
//! | Route | Does |
//! |---|---|
//! | `PUT /api/v1/w/{ws}/projects/{project}/bundles/{version}` | Uploads a bundle (a tar of `krishiv.yaml` and the files it names). Content-addressed, so a repeat is a no-op |
//! | `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments:plan` | Makes a [`Plan`](crate::plan::Plan) of a bundle against what the target runs |
//! | `POST /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments` | Applies the stored plan `plan`; 409 when the target moved since, or when `base` or `version` are not the stored plan's, e.g. from an edited file (`deploy` exits 6) |
//! | `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments` | The target's deployments, newest first |
//! | `GET /api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{id}` | One deployment with each resource's state |
//! | `POST /api/v1/w/{ws}/projects/{project}/targets/{target}:rollback` | Points the target at an earlier version (the previous one by default); 409 when the target has a newer deployment than `base` (`rollback` exits 6) |
//!
//! A deploy takes the target's lock, switches the target to the new version in one transaction and then brings
//! each resource to it; each resource reports its own state, so a failed resource shows as failed and the rest
//! stand. Every run records the version it started on.

use crate::plan::Version;

/// The path prefix of one target.
#[must_use]
pub fn target_path(workspace: &str, project: &str, target: &str) -> String {
    format!("/api/v1/w/{workspace}/projects/{project}/targets/{target}")
}

/// The path a bundle is uploaded to.
#[must_use]
pub fn bundle_path(workspace: &str, project: &str, version: &Version) -> String {
    format!(
        "/api/v1/w/{workspace}/projects/{project}/bundles/{}",
        version.as_str()
    )
}

/// The body of `deployments:plan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRequest {
    /// An uploaded bundle.
    pub bundle: Version,
    /// Parameter values given on the command line (`--param k=v`); they win over the target's.
    pub params: Vec<(String, String)>,
}

/// The body of `deployments`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployRequest {
    /// The id of the plan to apply, exactly as reviewed.
    pub plan: String,
    /// The version the plan that was shown starts from; none for a first deploy.
    pub base: Option<Version>,
    /// The version the plan that was shown deploys.
    pub version: Version,
}

/// The body of `:rollback`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackRequest {
    /// The version to go back to; the one before the current when absent.
    pub to: Option<Version>,
    /// The id of the target's newest deployment when the rollback was confirmed. The platform answers 409 when
    /// there is a newer one by now, also one of the same version.
    pub base: String,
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
    /// Replaced by a later deployment or a rollback.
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
    /// Whether it reached the version.
    pub ok: bool,
    /// The error when it did not.
    pub error: Option<String>,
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
