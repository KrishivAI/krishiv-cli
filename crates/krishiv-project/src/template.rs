// SPDX-License-Identifier: Apache-2.0
//! The project templates `krishiv init` writes.

use std::io::Write;
use std::path::Path;

use crate::{PROJECT_FILE, ProjectError};

/// A template: its name, what it is for, and its files by path.
#[derive(Debug, Clone, Copy)]
pub struct Template {
    /// The name `krishiv init` takes.
    pub name: &'static str,
    /// One line for the help text.
    pub about: &'static str,
    /// Path (with `/`) and text; `{{project}}` in the text becomes the project's name.
    files: &'static [(&'static str, &'static str)],
}

/// Every template, the default first.
pub const TEMPLATES: &[Template] = &[
    Template {
        name: "jobs",
        about: "a SQL job on a schedule, sample data and a CI workflow",
        files: &[
            (PROJECT_FILE, include_str!("../templates/jobs/krishiv.yaml")),
            ("README.md", include_str!("../templates/jobs/README.md")),
            (
                "schema/raw_orders.yaml",
                include_str!("../templates/jobs/schema/raw_orders.yaml"),
            ),
            (
                "sql/load_orders.sql",
                include_str!("../templates/jobs/sql/load_orders.sql"),
            ),
            (
                "sql/daily_revenue.sql",
                include_str!("../templates/jobs/sql/daily_revenue.sql"),
            ),
            (
                "data/workspace.sales.raw_orders/orders.csv",
                include_str!("../templates/jobs/data/orders.csv"),
            ),
            (
                ".github/workflows/krishiv.yml",
                include_str!("../templates/jobs/workflow.yml"),
            ),
        ],
    },
    Template {
        name: "empty",
        about: "only krishiv.yaml",
        files: &[(
            PROJECT_FILE,
            include_str!("../templates/empty/krishiv.yaml"),
        )],
    },
];

impl Template {
    /// The template with this name.
    #[must_use]
    pub fn find(name: &str) -> Option<&'static Self> {
        TEMPLATES.iter().find(|t| t.name == name)
    }

    /// Writes the template into `dir`, made when absent, and returns the paths written.
    ///
    /// `dir` must be empty; a `.git` folder is allowed, so `git init` may come first.
    ///
    /// # Errors
    ///
    /// [`ProjectError::Usage`] when the project's name is not valid or `dir` has files in it: nothing is
    /// written then. [`ProjectError::Io`] when a folder or file cannot be made.
    pub fn write(&self, project: &str, dir: &Path) -> Result<Vec<&'static str>, ProjectError> {
        if !crate::read::is_name(project) {
            return Err(ProjectError::Usage(format!(
                "`{project}` is not a project name: use lower-case letters, digits, `-` and `_`, a letter \
                 first (`--name <NAME>` sets it)"
            )));
        }
        if !is_empty(dir)? {
            return Err(ProjectError::Usage(format!(
                "`{}` is not empty; nothing was written",
                dir.display()
            )));
        }
        for (path, text) in self.files {
            let file = dir.join(path);
            let written = file
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                // `create_new`: a file that appeared since the check is kept.
                .and_then(|()| std::fs::File::create_new(&file))
                .and_then(|mut f| f.write_all(text.replace("{{project}}", project).as_bytes()));
            written.map_err(|source| ProjectError::Io {
                path: file.display().to_string(),
                source,
            })?;
        }
        Ok(self.files.iter().map(|(path, _)| *path).collect())
    }
}

fn is_empty(dir: &Path) -> Result<bool, ProjectError> {
    let io = |source| ProjectError::Io {
        path: dir.display().to_string(),
        source,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(io(e)),
    };
    for entry in entries {
        if entry.map_err(io)?.file_name() != ".git" {
            return Ok(false);
        }
    }
    Ok(true)
}
