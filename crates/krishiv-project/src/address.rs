// SPDX-License-Identifier: Apache-2.0
//! Resource addresses: `kind/name`, the one way a project, a plan and the CLI name a resource.

use std::fmt;
use std::str::FromStr;

use crate::ProjectError;

/// The kinds of resource a project declares in this version.
///
/// Kinds that later versions add (pipelines, volumes, functions, views and more) are refused by name, so a
/// project written for a newer version fails clearly instead of being deployed in part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A schema in the workspace's catalog: `schema/workspace.sales`.
    Schema,
    /// A table: `table/workspace.sales.orders`.
    Table,
    /// A compute jobs run on: `compute/etl-small`.
    Compute,
    /// A job with its tasks and trigger: `job/daily_revenue`.
    Job,
    /// A reference to a secret by name; never its value: `secret/S3_EXPORT_ROLE`.
    Secret,
    /// A saved query with its parameters: `saved_query/revenue_by_day`.
    SavedQuery,
    /// A dashboard of panels over saved queries: `dashboard/sales`.
    Dashboard,
    /// An alert on a saved query's result: `alert/no_orders`.
    Alert,
}

impl Kind {
    /// Every kind, in the order a deploy creates them (a job needs its compute, a table its schema, a
    /// dashboard and an alert their saved queries; an alert can name a dashboard's panel).
    pub const ALL: [Self; 8] = [
        Self::Secret,
        Self::Schema,
        Self::Table,
        Self::Compute,
        Self::Job,
        Self::SavedQuery,
        Self::Dashboard,
        Self::Alert,
    ];

    /// The word used in addresses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Schema => "schema",
            Self::Table => "table",
            Self::Compute => "compute",
            Self::Job => "job",
            Self::Secret => "secret",
            Self::SavedQuery => "saved_query",
            Self::Dashboard => "dashboard",
            Self::Alert => "alert",
        }
    }

    /// Kinds a later version adds: named so the error can say "not in this version" instead of "unknown".
    const LATER: [&'static str; 6] = [
        "catalog",
        "view",
        "volume",
        "function",
        "pipeline",
        "connection",
    ];
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A resource address, `kind/name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    kind: Kind,
    name: String,
}

impl Address {
    /// The kind.
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The name, as written after the slash (placeholders not yet resolved).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.kind, self.name)
    }
}

impl FromStr for Address {
    type Err = ProjectError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = |reason: &str| ProjectError::Address {
            address: s.to_owned(),
            reason: reason.to_owned(),
        };
        let (kind, name) = s
            .split_once('/')
            .ok_or_else(|| bad("expected `kind/name`"))?;
        if name.is_empty() {
            return Err(bad("the name is empty"));
        }
        if name.contains(char::is_whitespace) {
            return Err(bad("the name contains white space"));
        }
        let kind = match kind {
            "schema" => Kind::Schema,
            "table" => Kind::Table,
            "compute" => Kind::Compute,
            "job" => Kind::Job,
            "secret" => Kind::Secret,
            "saved_query" => Kind::SavedQuery,
            "dashboard" => Kind::Dashboard,
            "alert" => Kind::Alert,
            k if Kind::LATER.contains(&k) => {
                return Err(bad(&format!("`{k}` is not in this version of the format")));
            }
            _ => return Err(bad("unknown kind")),
        };
        Ok(Self {
            kind,
            name: name.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Address, Kind};

    #[test]
    fn parses_and_prints_the_same_text() {
        for text in [
            "job/daily_revenue",
            "table/workspace.${schema}.orders",
            "compute/etl-small",
            "saved_query/revenue",
            "dashboard/sales",
            "alert/no_orders",
        ] {
            let a: Address = text.parse().unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(a.to_string(), text);
        }
    }

    #[test]
    fn the_kind_is_the_part_before_the_first_slash() {
        let a: Address = "secret/a/b".parse().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((a.kind(), a.name()), (Kind::Secret, "a/b"));
    }

    #[test]
    fn refuses_bad_addresses_with_a_reason() {
        for (text, reason) in [
            ("daily_revenue", "expected `kind/name`"),
            ("job/", "the name is empty"),
            ("job/a b", "white space"),
            ("widget/x", "unknown kind"),
            ("pipeline/orders", "not in this version"),
        ] {
            let e = text
                .parse::<Address>()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            assert!(e.contains(reason), "{text}: {e}");
        }
    }

    #[test]
    fn creation_order_puts_dependencies_first() {
        let pos = |k| Kind::ALL.iter().position(|x| *x == k);
        assert!(pos(Kind::Schema) < pos(Kind::Table));
        assert!(pos(Kind::Compute) < pos(Kind::Job));
        assert!(pos(Kind::Secret) < pos(Kind::Job));
        assert!(pos(Kind::SavedQuery) < pos(Kind::Dashboard));
        assert!(pos(Kind::Dashboard) < pos(Kind::Alert));
    }
}
