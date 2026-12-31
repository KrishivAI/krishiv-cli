// SPDX-License-Identifier: Apache-2.0
//! Client for the Krishiv platform API.
//!
//! This crate signs a user in with the device flow, keeps the token on the machine and sends typed requests to
//! a Krishiv platform. Today its public surface is the command library of the `krishiv` binary and the
//! signed-in [`session`] other commands send requests through (feature `commands`, on by default); without
//! that feature it exports only [`VERSION`].

#[cfg(feature = "commands")]
pub(crate) mod api;
#[cfg(feature = "commands")]
pub(crate) mod http;
#[cfg(feature = "commands")]
pub mod session;
#[cfg(feature = "commands")]
pub(crate) mod token_store;

#[cfg(feature = "commands")]
pub(crate) mod account;
#[cfg(feature = "commands")]
pub(crate) mod agent;
#[cfg(feature = "commands")]
pub(crate) mod approvals;
#[cfg(feature = "commands")]
pub(crate) mod audit;
#[cfg(feature = "commands")]
pub(crate) mod compute;
#[cfg(feature = "commands")]
pub(crate) mod connection;
#[cfg(feature = "commands")]
pub(crate) mod duration;
#[cfg(feature = "commands")]
pub(crate) mod login;
#[cfg(feature = "commands")]
pub(crate) mod mcp;
#[cfg(feature = "commands")]
pub(crate) mod password;
#[cfg(feature = "commands")]
pub(crate) mod platform;
#[cfg(feature = "commands")]
pub(crate) mod raw;
#[cfg(feature = "commands")]
pub(crate) mod routes;
#[cfg(feature = "commands")]
pub(crate) mod sql;

#[cfg(test)]
#[cfg(feature = "commands")]
mod fake;
#[cfg(test)]
#[cfg(feature = "commands")]
mod testing;

/// The commands of the `krishiv` binary, with their clap arguments; each `run` returns the process exit code.
#[cfg(feature = "commands")]
pub mod commands {
    pub use crate::account::{LogoutArgs, WhoamiArgs, run_logout, run_whoami};
    pub use crate::agent::{AgentArgs, run_agent};
    pub use crate::approvals::{ApprovalsArgs, run_approvals};
    pub use crate::audit::{AuditArgs, run_audit};
    pub use crate::compute::{ComputeArgs, run_compute};
    pub use crate::connection::{ConnectionArgs, run_connection};
    pub use crate::login::{LoginArgs, run_login};
    pub use crate::mcp::{McpArgs, run_mcp};
    pub use crate::platform::{InitArgs, PlatformArgs, PlatformCommand, SetupArgs, run_platform};
    pub use crate::raw::{ApiArgs, run_api};
    pub use crate::sql::{Format, SqlArgs, run_sql};
}

/// The version of this crate, as sent in the `User-Agent` header.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_the_package_version() {
        assert_eq!(VERSION, "0.1.0");
    }
}
