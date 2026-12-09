// SPDX-License-Identifier: Apache-2.0
//! Client for the Krishiv platform API.
//!
//! This crate signs a user in with the device flow, keeps the token on the machine and sends typed requests to
//! a Krishiv platform. The `krishiv` command uses it; other programs may too.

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
