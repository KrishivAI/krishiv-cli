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
    /// The version deployed when the plan was made; `None` for a first deploy. A deploy refuses (exit 6) when
    /// the target has moved since.
    pub base: Option<Version>,
    /// The version the plan deploys.
    pub version: Version,
    /// One entry per resource, in apply order.
    pub changes: Vec<Change>,
    /// Fields changed outside the project since the last deploy; the deploy puts them back.
    pub drift: Vec<Drift>,
}

impl Plan {
    /// True when the deploy would change nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.drift.is_empty() && self.changes.iter().all(|c| c.action == Action::Keep)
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

/// A field changed outside the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    /// The resource.
    pub address: Address,
    /// The field.
    pub field: String,
    /// Who changed it and why, as recorded by the platform.
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::Version;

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
