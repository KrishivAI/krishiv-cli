// SPDX-License-Identifier: Apache-2.0
//! Projects as code for Krishiv.
//!
//! A project is a folder with a `krishiv.yaml` that declares resources (schemas, tables, computes, jobs, saved
//! queries, dashboards, alerts) and the targets they deploy to. This crate holds the project model, the plan a target is changed by, the shapes of the
//! platform's deployment API and the commands `krishiv init`, `dev`, `plan -t`, `deploy -t`, `rollback`,
//! `export` and `import`.
//!
//! **Draft.** The types are the proposed shapes. `dev` runs SQL tasks on local data only, and no platform serves the
//! deployment routes yet: `plan`, `deploy`, `rollback`, `export` and `import` are tested against a fake in `tests/journey.rs`.

pub mod address;
pub mod api;
#[cfg(feature = "commands")]
mod bundle;
#[cfg(feature = "commands")]
mod deploy;
#[cfg(feature = "commands")]
mod dev;
#[cfg(feature = "commands")]
mod document;
pub mod error;
#[cfg(feature = "commands")]
mod export;
pub mod local;
pub mod manifest;
pub mod plan;
mod read;
#[cfg(feature = "commands")]
pub mod remote;
#[cfg(feature = "commands")]
mod resolve;
#[cfg(feature = "commands")]
mod sql;
pub mod template;
mod yaml;

#[cfg(feature = "commands")]
pub mod commands;

pub use address::{Address, Kind};
pub use error::{ExitCode, ProjectError};

/// The file every project has at its root.
pub const PROJECT_FILE: &str = "krishiv.yaml";

/// The format version this crate reads and writes (`format: 1` in `krishiv.yaml`).
pub const FORMAT_VERSION: u32 = 1;
