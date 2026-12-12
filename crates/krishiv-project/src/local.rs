// SPDX-License-Identifier: Apache-2.0
//! `krishiv dev`'s seam to the embedded engine.
//!
//! The engine's `krishiv` binary links this crate, so this crate cannot link the engine. `dev` therefore runs
//! tasks through [`LocalEngine`], which the binary implements with its embedded engine and tests implement with
//! a fake.

use std::path::PathBuf;

/// Runs a project's SQL on this machine.
///
/// A script is the one the platform runs, unchanged, so the engine must serve the project's names and defaults:
/// full names have three parts (`workspace.sales.orders`), and a table made without `USING` must allow
/// `CREATE OR REPLACE TABLE ... AS` (Delta does, Parquet does not).
pub trait LocalEngine {
    /// Starts from nothing: drops what earlier runs left, then creates the schemas and loads the tables.
    ///
    /// `dev` calls it before every run, so a run never sees the tables of the run before.
    ///
    /// # Errors
    ///
    /// The engine's error, as text with its error class.
    fn prepare(&mut self, data: &LocalData) -> Result<(), String>;

    /// Runs a SQL script (statements separated by `;`) and returns what the last statement produced.
    ///
    /// # Errors
    ///
    /// The engine's error, as text with its error class, when a statement fails.
    fn run_sql(&mut self, sql: &str) -> Result<TaskOutput, String>;
}

/// What the engine holds before the first task runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocalData {
    /// The project's schemas by full name (`workspace.sales`). A table's schema need not be among them: a
    /// project may read a schema it does not own.
    pub schemas: Vec<String>,
    /// The tables with declared columns or with files under `data/`, by name.
    pub tables: Vec<LocalTable>,
}

/// A table `dev` provides. It has columns, files or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTable {
    /// The full name (`workspace.sales.raw_orders`).
    pub name: String,
    /// The columns by position, as name and Spark SQL type; from the files when `None`.
    pub columns: Option<Vec<(String, String)>>,
    /// The files with its rows, by name; a CSV file has a header line. The table is empty without files.
    pub files: Vec<PathBuf>,
}

/// What a task produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskOutput {
    /// Rows written or returned by the last statement.
    pub rows: u64,
}
