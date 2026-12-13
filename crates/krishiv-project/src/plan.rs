// SPDX-License-Identifier: Apache-2.0
//! Plans: what a deploy to a target would change, made by the platform and applied exactly as reviewed.

use crate::Address;

/// A content address of a project bundle: `sha256:<64 hex>`. Deploys, runs and rollbacks name versions by it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(String);

impl Version {
    /// Accepts `sha256:` and 64 lower-case hex digits.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let hex = text.strip_prefix("sha256:")?;
        (hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| Self(text.to_owned()))
    }

    /// The version of a bundle's bytes.
    #[cfg(feature = "commands")]
    pub(crate) fn of(bundle: &[u8]) -> Self {
        use std::fmt::Write;
        let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, bundle);
        let mut text = "sha256:".to_owned();
        for byte in digest.as_ref() {
            // Writing to a `String` cannot fail.
            let _ = write!(text, "{byte:02x}");
        }
        Self(text)
    }

    /// The text form.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The short form `krishiv` prints: the first 12 hex digits.
    #[must_use]
    pub fn short(&self) -> &str {
        self.0.get(7..19).unwrap_or(&self.0)
    }
}

/// A plan for one target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The platform's id; `deploy --plan` sends it back.
    pub id: String,
    /// The target's name.
    pub target: String,
    /// The version deployed when the plan was made; `None` for a first deploy.
    pub base: Option<Version>,
    /// The id of the deployment of `base`. A deploy refuses (exit 6) when the target has another one by then.
    pub base_deployment: Option<String>,
    /// The version the plan deploys.
    pub version: Version,
    /// The deployment a rollback goes back to; `None` for any other plan.
    pub rollback_to: Option<String>,
    /// One entry per resource, in apply order.
    pub changes: Vec<Change>,
    /// What was changed outside the project since the last deploy.
    pub drift: Vec<Drift>,
    /// The jobs that will run as someone else.
    pub identities: Vec<IdentityChange>,
    /// What a rollback leaves in place although the earlier version did not declare it.
    pub kept: Vec<Address>,
    /// The platform's word that a deploy would change nothing and record nothing new: no drift, no other deployer,
    /// and the last deployment ended well. Such a plan is not sent.
    pub unchanged: bool,
}

impl Plan {
    /// True when no object would change and nothing was changed outside the project.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.drift.is_empty()
            && self.identities.is_empty()
            && self.changes.iter().all(|c| c.action == Action::Keep)
    }
}

/// The change to one resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// The resource.
    pub address: Address,
    /// What happens to it.
    pub action: Action,
    /// The fields that change, as `field.path`; empty for create and delete.
    pub fields: Vec<String>,
    /// What else to know before saying yes, e.g. that a table is created empty.
    pub note: Option<String>,
}

/// What a deploy does to one resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// New.
    Create,
    /// Changed in place; keeps its id and history.
    Update,
    /// Gone from the project. Never applied to a protected table: the plan refuses instead.
    Delete,
    /// Unchanged.
    Keep,
}

impl Action {
    /// Reads the word the platform uses.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "create" => Some(Self::Create),
            "update" => Some(Self::Update),
            "delete" => Some(Self::Delete),
            "keep" => Some(Self::Keep),
            _ => None,
        }
    }
}

/// A job whose identity changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityChange {
    /// The job.
    pub address: Address,
    /// Who it runs as now.
    pub from: String,
    /// Who it will run as.
    pub to: String,
}

/// Something changed outside the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    /// The resource.
    pub address: Address,
    /// The field; `None` when the object itself is gone.
    pub field: Option<String>,
    /// True when the deploy leaves it as it is, such as a column the project does not declare.
    pub kept: bool,
    /// Who changed it and why, as recorded by the platform.
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::Version;

    #[cfg(feature = "commands")]
    #[test]
    fn a_version_is_the_sha256_of_the_bytes() {
        assert_eq!(
            Version::of(b"abc").as_str(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn versions_are_sha256_content_addresses() {
        let hex = "0123456789abcdef".repeat(4);
        let v = Version::parse(&format!("sha256:{hex}")).unwrap_or_else(|| unreachable!());
        assert_eq!(v.short(), "0123456789ab");
        assert!(Version::parse(&hex).is_none());
        assert!(Version::parse(&format!("sha256:{}", hex.to_uppercase())).is_none());
        assert!(Version::parse("sha256:abc").is_none());
    }
}
