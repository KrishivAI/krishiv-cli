// SPDX-License-Identifier: Apache-2.0
//! `krishiv dev`: the selected jobs, run on this machine on the project's `data/` folder.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use crate::local::{LocalData, LocalEngine, LocalTable};
use crate::manifest::{Job, Project, Resource, TaskRun};
use crate::{Address, PROJECT_FILE, ProjectError};

/// The folder with the local rows, one folder per table.
const DATA: &str = "data";

/// Runs the jobs `selector` names, all when absent.
///
/// A job stops at its first failed task; the other jobs still run.
pub(crate) fn run(
    root: &Path,
    selector: Option<&str>,
    engine: &mut dyn LocalEngine,
    out: &mut dyn Write,
) -> Result<(), ProjectError> {
    let project = Project::open(root)?;
    let jobs = select(&project, selector)?;
    // Everything is read before the first task runs, so a file that cannot be used changes nothing.
    let scripts = jobs
        .iter()
        .map(|(address, job)| Ok((*address, scripts(root, address, job)?)))
        .collect::<Result<Vec<_>, ProjectError>>()?;
    let data = local_data(root, &project)?;
    engine
        .prepare(&data)
        .map_err(|e| ProjectError::Failed(format!("loading the local data: {e}")))?;

    let mut failed = Vec::new();
    for (address, tasks) in scripts {
        // Progress only: a closed stdout does not stop the run.
        let _ = writeln!(out, "{address}");
        for (index, (task, sql)) in tasks.iter().enumerate() {
            let start = Instant::now();
            let result = engine.run_sql(sql);
            let seconds = start.elapsed().as_secs_f64();
            match result {
                Ok(output) => {
                    let _ = writeln!(
                        out,
                        "  {task}: {} {}, {seconds:.1} s",
                        output.rows,
                        if output.rows == 1 { "row" } else { "rows" }
                    );
                }
                Err(e) => {
                    let _ = writeln!(out, "  {task}: failed: {e}");
                    for (later, _) in tasks.iter().skip(index + 1) {
                        let _ = writeln!(out, "  {later}: not run");
                    }
                    failed.push(format!("{address} at task `{task}`"));
                    break;
                }
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(ProjectError::Failed(format!(
            "failed: {}",
            failed.join(", ")
        )))
    }
}

fn select<'a>(
    project: &'a Project,
    selector: Option<&str>,
) -> Result<Vec<(&'a Address, &'a Job)>, ProjectError> {
    let all: Vec<_> = project
        .resources
        .iter()
        .filter_map(|(address, resource)| match resource {
            Resource::Job(job) => Some((address, job)),
            _ => None,
        })
        .collect();
    if all.is_empty() {
        return Err(ProjectError::Usage(format!(
            "{PROJECT_FILE} has no jobs to run"
        )));
    }
    let Some(selector) = selector else {
        return Ok(all);
    };
    let names: Vec<_> = all.iter().map(|(a, _)| a.to_string()).collect();
    let chosen: Vec<_> = all
        .into_iter()
        .filter(|(address, _)| matches(selector, &address.to_string()))
        .collect();
    if chosen.is_empty() {
        return Err(ProjectError::Usage(format!(
            "no job matches `{selector}`; there are: {}",
            names.join(", ")
        )));
    }
    Ok(chosen)
}

/// True when `text` is `pattern`, where each `*` stands for any text.
fn matches(pattern: &str, text: &str) -> bool {
    let Some((head, tail)) = pattern.split_once('*') else {
        return pattern == text;
    };
    text.strip_prefix(head).is_some_and(|rest| {
        rest.char_indices()
            .map(|(i, _)| i)
            .chain([rest.len()])
            .any(|i| rest.get(i..).is_some_and(|rest| matches(tail, rest)))
    })
}

/// The job's tasks in the order they run, each with its SQL.
fn scripts(
    root: &Path,
    address: &Address,
    job: &Job,
) -> Result<Vec<(String, String)>, ProjectError> {
    let order = job.order().map_err(|stuck| {
        ProjectError::Usage(format!(
            "{address}: these tasks wait for each other: {}",
            stuck.join(", ")
        ))
    })?;
    order
        .into_iter()
        .filter_map(|name| Some((name, job.tasks.get(name)?)))
        .map(|(name, task)| match &task.run {
            TaskRun::Sql(file) => Ok((name.to_owned(), read_text(&root.join(file))?)),
            TaskRun::Python(file) => Err(ProjectError::Usage(format!(
                "{address}: task `{name}` runs `{file}`; `krishiv dev` runs SQL tasks only in this version"
            ))),
        })
        .collect()
}

/// The project's schemas, and its tables with the rows under `data/`.
fn local_data(root: &Path, project: &Project) -> Result<LocalData, ProjectError> {
    let params = params(project);
    let mut schemas = Vec::new();
    let mut tables = BTreeMap::new();
    for (address, resource) in &project.resources {
        match resource {
            Resource::Schema { .. } => schemas.push(fill(address, &params)?),
            Resource::Table {
                columns: Some(file),
                ..
            } => {
                let name = fill(address, &params)?;
                let columns = crate::read::columns(file, &read_text(&root.join(file))?)?;
                let table = LocalTable {
                    name: name.clone(),
                    columns: Some(columns),
                    files: Vec::new(),
                };
                tables.insert(name, table);
            }
            _ => {}
        }
    }
    // A folder of a table the project does not declare counts too: jobs read tables other projects own.
    for (name, files) in data_files(&root.join(DATA))? {
        tables
            .entry(name.clone())
            .or_insert(LocalTable {
                name,
                columns: None,
                files: Vec::new(),
            })
            .files = files;
    }
    Ok(LocalData {
        schemas,
        tables: tables.into_values().collect(),
    })
}

/// Parameter values on this machine: the default target's, then the declared defaults.
fn params(project: &Project) -> BTreeMap<&str, &str> {
    let defaults = project
        .params
        .iter()
        .filter_map(|(name, p)| Some((name.as_str(), p.default.as_deref()?)));
    let target = project
        .target(None)
        .into_iter()
        .flat_map(|(_, t)| t.params.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    defaults.chain(target).collect()
}

/// The address's name with every `${name}` replaced.
fn fill(address: &Address, params: &BTreeMap<&str, &str>) -> Result<String, ProjectError> {
    let mut filled = String::new();
    let mut rest = address.name();
    while let Some((before, (name, after))) = rest
        .split_once("${")
        .and_then(|(before, tail)| Some((before, tail.split_once('}')?)))
    {
        let value = params.get(name).ok_or_else(|| {
            ProjectError::Usage(format!(
                "{address}: parameter `{name}` has no value here; give it a `default`, or a value in the \
                 default target"
            ))
        })?;
        filled.push_str(before);
        filled.push_str(value);
        rest = after;
    }
    filled.push_str(rest);
    Ok(filled)
}

/// The files in each table's folder; hidden files and folders are left out.
fn data_files(data: &Path) -> Result<Vec<(String, Vec<PathBuf>)>, ProjectError> {
    let mut tables = Vec::new();
    if !data.exists() {
        return Ok(tables);
    }
    for (name, folder) in entries(data)? {
        if !folder.is_dir() {
            continue; // such as a README
        }
        let mut files = Vec::new();
        for (_, file) in entries(&folder)? {
            if file.is_dir() {
                return Err(ProjectError::Usage(format!(
                    "`{}` is a folder; a table's files go directly in `{DATA}/{name}/`",
                    file.display()
                )));
            }
            files.push(file);
        }
        if !files.is_empty() {
            tables.push((name, files));
        }
    }
    Ok(tables)
}

/// The entries of a folder by name, the hidden ones left out.
fn entries(dir: &Path) -> Result<Vec<(String, PathBuf)>, ProjectError> {
    let io = |source| io_error(dir, source);
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with('.') {
            found.push((name, entry.path()));
        }
    }
    found.sort();
    Ok(found)
}

fn read_text(path: &Path) -> Result<String, ProjectError> {
    std::fs::read_to_string(path).map_err(|source| io_error(path, source))
}

fn io_error(path: &Path, source: std::io::Error) -> ProjectError {
    ProjectError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// When and how long each file a run reads was; a file that is not there has no entry.
pub(crate) type Snapshot = BTreeMap<PathBuf, (Option<SystemTime>, u64)>;

/// The state of the files a run reads: `krishiv.yaml`, the files it names and `data/`.
pub(crate) fn snapshot(root: &Path) -> Snapshot {
    let manifest = root.join(PROJECT_FILE);
    let mut paths = vec![manifest.clone()];
    if let Some(project) = std::fs::read_to_string(&manifest)
        .ok()
        .and_then(|text| Project::parse(&text).ok())
    {
        paths.extend(project.files().into_iter().map(|(_, f)| root.join(f)));
    }
    for (_, path) in entries(&root.join(DATA)).unwrap_or_default() {
        paths.extend(entries(&path).unwrap_or_default().into_iter().map(|e| e.1));
        paths.push(path);
    }
    paths
        .into_iter()
        .filter_map(|path| {
            let meta = std::fs::metadata(&path).ok()?;
            Some((path, (meta.modified().ok(), meta.len())))
        })
        .collect()
}

/// Runs now, then again each time a file changes, until `wait` returns false.
///
/// The first run must find a project it can use; after that every error is printed and the next change awaited,
/// so a half-typed file does not end the session.
pub(crate) fn watch(
    root: &Path,
    selector: Option<&str>,
    engine: &mut dyn LocalEngine,
    out: &mut dyn Write,
    wait: &mut dyn FnMut() -> bool,
) -> Result<(), ProjectError> {
    let mut first = true;
    loop {
        // Taken before the run, so a change made while it runs starts the next one.
        let before = snapshot(root);
        match run(root, selector, engine, out) {
            Err(e) if first && !matches!(e, ProjectError::Failed(_)) => return Err(e),
            Err(e) => {
                let _ = writeln!(out, "{e}");
            }
            Ok(()) => {}
        }
        first = false;
        let _ = writeln!(out, "Waiting for a change; Ctrl-C ends.");
        loop {
            if !wait() {
                return Ok(());
            }
            if snapshot(root) != before {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{fill, matches, params};
    use crate::manifest::Project;

    #[test]
    fn a_star_stands_for_any_text() {
        for (pattern, text, expected) in [
            ("job/daily", "job/daily", true),
            ("job/daily", "job/daily_revenue", false),
            ("job/daily_*", "job/daily_revenue", true),
            ("*revenue", "job/daily_revenue", true),
            ("job/*_r*e", "job/daily_revenue", true),
            ("job/*x*", "job/daily_revenue", false),
            ("*", "job/é", true),
        ] {
            assert_eq!(matches(pattern, text), expected, "{pattern} on {text}");
        }
    }

    #[test]
    fn the_default_targets_value_wins_over_the_declared_default() {
        let text = "format: 1\nproject: p\nparams:\n  a: { type: string, default: one }\n  \
                    b: { type: string, default: two }\n  c: { type: string }\ntargets:\n  \
                    dev: { platform: https://x, workspace: w, default: true, params: { b: mine } }\n\
                    resources:\n  schema/w.${a}_${b}: {}\n  schema/w.${c}: {}\n";
        let project = Project::parse(text).unwrap_or_else(|e| unreachable!("{e}"));
        let values = params(&project);
        let filled: Vec<_> = project
            .resources
            .keys()
            .map(|a| fill(a, &values).map_err(|e| e.to_string()))
            .collect();
        assert_eq!(filled.first(), Some(&Ok("w.one_mine".to_owned())));
        assert!(
            matches!(filled.get(1), Some(Err(e)) if e.contains("parameter `c` has no value")),
            "{filled:?}"
        );
    }
    #[derive(Default)]
    struct Counts {
        prepared: usize,
    }

    impl crate::local::LocalEngine for Counts {
        fn prepare(&mut self, _: &crate::local::LocalData) -> Result<(), String> {
            self.prepared += 1;
            Ok(())
        }
        fn run_sql(&mut self, _: &str) -> Result<crate::local::TaskOutput, String> {
            Ok(crate::local::TaskOutput::default())
        }
    }

    #[test]
    fn a_changed_file_runs_the_jobs_again_and_a_broken_one_does_not_end_it() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let root = dir.path();
        let jobs = crate::template::Template::find("jobs").unwrap_or_else(|| unreachable!());
        assert!(jobs.write("p", root).is_ok());
        let yaml = std::fs::read_to_string(root.join("krishiv.yaml")).unwrap_or_default();
        // Each step is what changes while `dev` waits; every text has its own length.
        let mut steps = [
            None,
            Some(("sql/load_orders.sql", "SELECT 1".to_owned())),
            Some(("krishiv.yaml", "format: 1\nproject:".to_owned())),
            Some(("krishiv.yaml", format!("{yaml}\n# back\n"))),
            Some(("data/workspace.sales.raw_orders/more.csv", "a".to_owned())),
        ]
        .into_iter();
        let mut engine = Counts::default();
        let mut out = Vec::new();
        let result = super::watch(root, None, &mut engine, &mut out, &mut || {
            let Some(step) = steps.next() else {
                return false;
            };
            step.is_none_or(|(path, text)| std::fs::write(root.join(path), text).is_ok())
        });
        let out = String::from_utf8_lossy(&out);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(engine.prepared, 4, "first, SQL, yaml back, data: {out}");
        assert_eq!(out.matches("Waiting for a change").count(), 5, "{out}");
        assert!(out.contains("krishiv.yaml:"), "{out}");
    }

    #[test]
    fn the_first_run_needs_a_project() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let mut engine = Counts::default();
        let result = super::watch(dir.path(), None, &mut engine, &mut Vec::new(), &mut || {
            unreachable!("nothing to wait for")
        });
        assert!(matches!(result, Err(crate::ProjectError::Io { .. })));
    }
}
