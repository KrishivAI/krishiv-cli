// SPDX-License-Identifier: Apache-2.0
//! Client for the Krishiv platform API.
//!
//! This crate signs a user in with the device flow, keeps the token on the machine and sends typed requests to
//! a Krishiv platform. The `krishiv` command uses it (feature `commands`); other programs may too.

pub(crate) mod api;
pub(crate) mod http;
pub(crate) mod token_store;

#[cfg(feature = "commands")]
pub(crate) mod account;
#[cfg(feature = "commands")]
pub(crate) mod login;
#[cfg(feature = "commands")]
pub(crate) mod platform;
#[cfg(feature = "commands")]
pub(crate) mod sql;

#[cfg(test)]
mod fake;

/// The commands of the `krishiv` binary, with their clap arguments; each `run` returns the process exit code.
#[cfg(feature = "commands")]
pub mod commands {
    pub use crate::account::{LogoutArgs, WhoamiArgs, run_logout, run_whoami};
    pub use crate::login::{LoginArgs, run};
    pub use crate::platform::{InitArgs, PlatformArgs, PlatformCommand, run_platform};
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
