// SPDX-License-Identifier: Apache-2.0
//! `krishiv dev`'s seam to the embedded engine.
//!
//! The engine's `krishiv` binary links this crate, so this crate cannot link the engine. `dev` therefore runs
//! tasks through [`LocalEngine`], which the binary implements with its embedded engine and tests implement with
//! a fake.

/// Runs one task's code on this machine.
pub trait LocalEngine {
    /// Runs a SQL script (statements separated by `;`) and returns what the last statement produced.
    ///
    /// # Errors
    ///
    /// The engine's error, as text with its error class, when a statement fails.
    fn run_sql(&mut self, sql: &str, source: &DataSource) -> Result<TaskOutput, String>;
}

/// Where `dev` reads table data from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataSource {
    /// Files under the project's `data/` folder, one folder per table.
    Local,
    /// A zero-copy branch of a target's tables, made by `dev --from <target>` and dropped when `dev` ends.
    Branch {
        /// The target whose tables are branched.
        target: String,
        /// The branch's name on the platform.
        branch: String,
    },
}

/// What a task produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskOutput {
    /// Rows written or returned by the last statement.
    pub rows: u64,
}
