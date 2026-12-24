// SPDX-License-Identifier: Apache-2.0
//! Reads `krishiv.yaml` into a [`Project`] and checks what can be checked without a platform.
//!
//! Every refusal names the line. A field this version does not know is an error, never skipped: a project
//! written for a newer version must not be deployed in part.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Display;
use std::path::{Component, Path};

use crate::manifest::{
    Document, Isolation, Job, Param, ParamKind, Project, Resource, Target, Task, TaskRun, Trigger,
};
use crate::yaml::{Entry, Fault, Node, Value};
use crate::{Address, FORMAT_VERSION, Kind, PROJECT_FILE, ProjectError};

type Read<T> = Result<T, Fault>;

/// Parts of the format that later versions add.
const LATER_TOP: [&str; 4] = ["include", "moved", "released", "grants"];
const LATER_RESOURCE: [&str; 2] = ["owner", "grants"];
const LATER_JOB: [&str; 5] = ["overlap", "on_failure", "on_success", "owner", "grants"];
const LATER_TASK: [&str; 4] = ["pipeline", "if", "uses", "for_each"];
const LATER_TRIGGER: [&str; 2] = ["table_updated", "file_arrived"];

impl Project {
    /// Reads the text of a `krishiv.yaml`.
    ///
    /// # Errors
    ///
    /// [`ProjectError::Invalid`] with the line of the first thing that is wrong.
    pub fn parse(text: &str) -> Result<Self, ProjectError> {
        read(text).map_err(|fault| ProjectError::Invalid {
            path: format!("{PROJECT_FILE}:{}", fault.line),
            message: fault.message,
        })
    }

    /// Reads the project in the folder `root` and checks that every file it names is there.
    ///
    /// # Errors
    ///
    /// [`ProjectError::Io`] when `krishiv.yaml` cannot be read, [`ProjectError::Invalid`] when it is wrong or
    /// names a file that does not exist.
    pub fn open(root: &Path) -> Result<Self, ProjectError> {
        let path = root.join(PROJECT_FILE);
        let text = std::fs::read_to_string(&path).map_err(|source| ProjectError::Io {
            path: path.display().to_string(),
            source,
        })?;
        let project = Self::parse(&text)?;
        for (address, file) in project.files() {
            if !root.join(file).is_file() {
                return Err(ProjectError::Invalid {
                    path: PROJECT_FILE.to_owned(),
                    message: format!("{address} names `{file}`, which does not exist"),
                });
            }
        }
        Ok(project)
    }

    /// The files the resources name, relative to the project's root, also those only a target's `patch` names.
    #[must_use]
    pub fn files(&self) -> Vec<(&Address, &str)> {
        let mut files = Vec::new();
        let patched = self.targets.values().flat_map(|t| &t.patched);
        for (address, resource) in self.resources.iter().chain(patched) {
            match resource {
                Resource::Table {
                    columns: Some(file),
                    ..
                } => files.push((address, file.as_str())),
                Resource::Job(job) => files.extend(job.tasks.values().map(|task| {
                    let (TaskRun::Sql(file) | TaskRun::Python(file)) = &task.run;
                    (address, file.as_str())
                })),
                _ => {}
            }
        }
        files
    }
}

impl Job {
    /// The tasks in an order that respects `after`; tasks that are ready together come by name.
    ///
    /// # Errors
    ///
    /// The names of the tasks that can never start: they wait for each other, or for a task that is not there.
    pub fn order(&self) -> Result<Vec<&str>, Vec<&str>> {
        let mut done: Vec<&str> = Vec::new();
        let mut left: BTreeSet<&str> = self.tasks.keys().map(String::as_str).collect();
        while !left.is_empty() {
            let ready = left.iter().copied().find(|name| {
                self.tasks
                    .get(*name)
                    .is_some_and(|task| task.after.iter().all(|a| done.contains(&a.as_str())))
            });
            let Some(name) = ready else {
                return Err(left.into_iter().collect());
            };
            left.remove(name);
            done.push(name);
        }
        Ok(done)
    }
}

/// Reads a `columns:` file: one `name: type` line per column, in the table's order.
#[cfg(feature = "commands")]
pub(crate) fn columns(file: &str, text: &str) -> Result<Vec<(String, String)>, ProjectError> {
    let columns = || -> Read<Vec<(String, String)>> {
        let root = crate::yaml::parse(text)?;
        let line = root.line;
        let Value::Map(entries) = root.value else {
            return Err(Fault::new(
                line,
                "expected one `name: type` line per column",
            ));
        };
        entries
            .into_iter()
            .map(|e| Ok((e.key.clone(), text_of(e.value, &e.key)?)))
            .collect()
    };
    columns().map_err(|fault| ProjectError::Invalid {
        path: format!("{file}:{}", fault.line),
        message: fault.message,
    })
}

/// True for a name a project, target or parameter may have: a lower-case letter, then lower-case
/// letters, digits, `-` and `_`, 63 at most. Task keys follow the platform: [`check_task_key`].
pub(crate) fn is_name(text: &str) -> bool {
    text.len() <= 63
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn read(text: &str) -> Read<Project> {
    let root = crate::yaml::parse(text)?;
    let mut top = Fields::of(root, PROJECT_FILE)?;
    let format = top.required("format")?;
    let line = format.line;
    let format: u32 = number(format, "format")?;
    if format != FORMAT_VERSION {
        return Err(Fault::new(
            line,
            format!("format {format} is not supported; this version reads format {FORMAT_VERSION}"),
        ));
    }
    let name = top.required("project")?;
    let line = name.line;
    let name = text_of(name, "project")?;
    check_name(&name, "project", line)?;

    let mut params = BTreeMap::new();
    for entry in top.entries("params")? {
        check_name(&entry.key, "parameter", entry.line)?;
        params.insert(entry.key, param(entry.value)?);
    }
    let targets = top.entries("targets")?;
    let resource_entries = top.entries("resources")?;
    top.finish(&LATER_TOP)?;

    let mut resources = BTreeMap::new();
    let mut nodes = BTreeMap::new();
    for entry in resource_entries {
        let address: Address = entry
            .key
            .parse()
            .map_err(|e: ProjectError| Fault::new(entry.line, e.to_string()))?;
        check_placeholders(&entry.key, &params, entry.line)?;
        check_node_placeholders(&entry.value, &params)?;
        nodes.insert(address.clone(), entry.value.clone());
        let read = resource(address.kind(), entry)?;
        resources.insert(address, read);
    }
    let mut project = Project {
        format,
        name,
        params,
        targets: BTreeMap::new(),
        resources,
    };
    for entry in targets {
        check_name(&entry.key, "target", entry.line)?;
        let read = target(&project, &nodes, entry.value)?;
        if read.default
            && let Some((first, _)) = project.target(None)
        {
            return Err(Fault::new(
                entry.line,
                format!("`{first}` is already the default target"),
            ));
        }
        project.targets.insert(entry.key, read);
    }
    Ok(project)
}

fn param(node: Node) -> Read<Param> {
    let mut f = Fields::of(node, "a parameter")?;
    let kind = f.required("type")?;
    let line = kind.line;
    let kind = match text_of(kind, "type")?.as_str() {
        "string" => ParamKind::String,
        "email" => ParamKind::Email,
        "integer" => ParamKind::Integer,
        other => {
            return Err(Fault::new(
                line,
                format!("unknown type `{other}`; use string, email or integer"),
            ));
        }
    };
    let default = match f.take("default") {
        Some(node) => {
            let line = node.line;
            let value = text_of(node, "default")?;
            check_param(&value, kind, "default", line)?;
            Some(value)
        }
        None => None,
    };
    f.finish(&[])?;
    Ok(Param { kind, default })
}

fn check_param(value: &str, kind: ParamKind, name: &str, line: usize) -> Read<()> {
    match kind.refuses(value) {
        None => Ok(()),
        Some(wanted) => Err(Fault::new(line, format!("`{name}` must be {wanted}"))),
    }
}

fn target(project: &Project, nodes: &BTreeMap<Address, Node>, node: Node) -> Read<Target> {
    let mut f = Fields::of(node, "a target")?;
    let platform = f.required("platform")?;
    let line = platform.line;
    let platform = text_of(platform, "platform")?;
    if !["https://", "http://"]
        .iter()
        .any(|scheme| platform.strip_prefix(scheme).is_some_and(|h| !h.is_empty()))
    {
        return Err(Fault::new(
            line,
            "`platform` must be a URL such as https://krishiv.example.com",
        ));
    }
    let workspace = f.required("workspace")?;
    let line = workspace.line;
    let workspace = text_of(workspace, "workspace")?;
    // It becomes one part of a request's path, so nothing that could name another path.
    if !workspace.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !workspace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(Fault::new(
            line,
            "`workspace` must be a workspace's name: letters, digits, `-`, `_` and `.`",
        ));
    }
    let default = f.flag("default")?;
    let isolate = match f.take("isolate") {
        None => Isolation::None,
        Some(node) => {
            let line = node.line;
            match text_of(node, "isolate")?.as_str() {
                "per-user" => Isolation::PerUser,
                "per-pr" => {
                    return Err(Fault::new(
                        line,
                        "`isolate: per-pr` is not in this version of the format",
                    ));
                }
                other => {
                    return Err(Fault::new(
                        line,
                        format!("unknown isolation `{other}`; use per-user, or leave it out"),
                    ));
                }
            }
        }
    };
    let run_as = f.text("run_as")?;
    let mut patch = BTreeMap::new();
    let mut changed = BTreeMap::new();
    for entry in f.entries("patch")? {
        check_node_placeholders(&entry.value, &project.params)?;
        let (address, field) = patched_field(&entry.key, nodes, entry.line)?;
        let node = changed
            .entry(address)
            .or_insert_with(|| nodes.get(address).cloned().unwrap_or(entry.value.clone()));
        set_field(node, &entry.key, field, &entry.value)?;
        let value = text_of(entry.value, &entry.key)?;
        patch.insert(entry.key, value);
    }
    let mut patched = BTreeMap::new();
    for (address, value) in changed {
        let entry = Entry {
            key: address.to_string(),
            line: value.line,
            value,
        };
        patched.insert(address.clone(), resource(address.kind(), entry)?);
    }
    let mut params = BTreeMap::new();
    for entry in f.entries("params")? {
        let Some(param) = project.params.get(&entry.key) else {
            return Err(Fault::new(
                entry.line,
                format!("no parameter `{}` under `params:`", entry.key),
            ));
        };
        let value = text_of(entry.value, &entry.key)?;
        check_param(&value, param.kind, &entry.key, entry.line)?;
        params.insert(entry.key, value);
    }
    f.finish(&[])?;
    Ok(Target {
        platform,
        workspace,
        default,
        isolate,
        run_as,
        patch,
        patched,
        params,
    })
}

/// A patch key is a declared address, a dot and a field path. Names may have dots, so the address is the longest
/// declared one that fits.
fn patched_field<'a, 'k>(
    key: &'k str,
    nodes: &'a BTreeMap<Address, Node>,
    line: usize,
) -> Read<(&'a Address, &'k str)> {
    nodes
        .keys()
        .filter_map(|address| {
            let field = key
                .strip_prefix(&address.to_string())?
                .strip_prefix('.')
                .filter(|field| !field.is_empty())?;
            Some((address, field))
        })
        .min_by_key(|(_, field)| field.len())
        .ok_or_else(|| {
            Fault::new(
                line,
                format!(
                    "`{key}` is not a field of a declared resource (expected `kind/name.field`)"
                ),
            )
        })
}

/// Puts `value` at the field path. A patch changes what is declared: only a `trigger` may be new, so a mistyped
/// task is not a task more.
fn set_field(mut node: &mut Node, key: &str, path: &str, value: &Node) -> Read<()> {
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        if matches!(node.value, Value::Null) {
            node.value = Value::Map(Vec::new());
        }
        let Value::Map(entries) = &mut node.value else {
            let why = format!("`{key}`: there is no field `{part}` here");
            return Err(Fault::new(value.line, why));
        };
        let last = parts.peek().is_none();
        let at = match entries.iter().position(|e| e.key == part) {
            Some(at) => at,
            None if last || part == "trigger" => {
                entries.push(Entry {
                    key: part.to_owned(),
                    line: value.line,
                    value: Node {
                        line: value.line,
                        value: Value::Null,
                    },
                });
                entries.len() - 1
            }
            None => {
                let why = format!("`{key}`: there is no `{part}` to patch");
                return Err(Fault::new(value.line, why));
            }
        };
        let Some(entry) = entries.get_mut(at) else {
            return Ok(());
        };
        node = &mut entry.value;
        if last {
            *node = value.clone();
        }
    }
    Ok(())
}

fn resource(kind: Kind, entry: Entry) -> Read<Resource> {
    let what = entry.key;
    if matches!(kind, Kind::SavedQuery | Kind::Dashboard | Kind::Alert) {
        return match entry.value.value {
            Value::Map(_) => Ok(Resource::Document(Document(entry.value))),
            _ => Err(Fault::new(
                entry.value.line,
                format!("{what}: expected `field: value` pairs"),
            )),
        };
    }
    let mut f = Fields::of(entry.value, &what)?;
    let read = match kind {
        Kind::Schema => Resource::Schema,
        Kind::Table => Resource::Table {
            protect: f.flag("protect")?,
            columns: f.file("columns")?,
        },
        Kind::Compute => {
            let size = f.required("size")?;
            Resource::Compute {
                size: text_of(size, "size")?,
                idle_stop: f.duration("idle_stop")?,
            }
        }
        Kind::Secret => Resource::Secret,
        // The documents were read above.
        Kind::Job | Kind::SavedQuery | Kind::Dashboard | Kind::Alert => {
            return job(f).map(Resource::Job);
        }
    };
    f.finish(&LATER_RESOURCE)?;
    Ok(read)
}

/// Most tasks in one job: the platform's limit for a job definition.
const MAX_TASKS: usize = 100;
/// Most retries of one task: the platform's limit for a job definition.
const MAX_RETRIES: u32 = 10;

fn job(mut f: Fields) -> Read<Job> {
    let line = f.line;
    let compute = f.required("compute")?;
    let compute = text_of(compute, "compute")?;
    let trigger = f.take("trigger").map(trigger).transpose()?;
    let retries = match f.take("retries") {
        Some(node) => {
            let at = node.line;
            let retries = number(node, "retries")?;
            if retries > MAX_RETRIES {
                return Err(Fault::new(
                    at,
                    format!("`retries` is at most {MAX_RETRIES}, the platform's limit"),
                ));
            }
            retries
        }
        None => 0,
    };
    let tasks_line = f
        .left
        .iter()
        .find(|e| e.key == "tasks")
        .map_or(line, |e| e.line);
    let mut tasks = BTreeMap::new();
    let mut waits = Vec::new();
    for entry in f.entries("tasks")? {
        check_task_key(&entry.key, entry.line)?;
        let read = task(entry.value)?;
        waits.extend(read.after.iter().map(|a| (entry.line, a.clone())));
        tasks.insert(entry.key, read);
    }
    f.finish(&LATER_JOB)?;
    if tasks.is_empty() {
        return Err(Fault::new(line, "a job needs at least one task"));
    }
    if tasks.len() > MAX_TASKS {
        return Err(Fault::new(
            tasks_line,
            format!("a job has at most {MAX_TASKS} tasks, the platform's limit"),
        ));
    }
    if let Some((line, name)) = waits.iter().find(|(_, name)| !tasks.contains_key(name)) {
        return Err(Fault::new(*line, format!("`after`: no task `{name}`")));
    }
    let job = Job {
        compute,
        trigger,
        retries,
        tasks,
    };
    if let Err(stuck) = job.order() {
        return Err(Fault::new(
            line,
            format!("these tasks wait for each other: {}", stuck.join(", ")),
        ));
    }
    Ok(job)
}

fn trigger(node: Node) -> Read<Trigger> {
    let mut f = Fields::of(node, "trigger")?;
    f.refuse_later(&LATER_TRIGGER)?;
    let cron = f.required("cron")?;
    let line = cron.line;
    let expr = text_of(cron, "cron")?;
    if expr.split_whitespace().count() != 5 {
        return Err(Fault::new(
            line,
            "`cron` needs five fields: minute, hour, day, month, weekday",
        ));
    }
    let tz = f.text("tz")?;
    f.finish(&[])?;
    Ok(Trigger::Cron { expr, tz })
}

fn task(node: Node) -> Read<Task> {
    let mut f = Fields::of(node, "a task")?;
    f.refuse_later(&LATER_TASK)?;
    let run = match (f.file("sql")?, f.file("python")?) {
        (Some(file), None) => TaskRun::Sql(file),
        (None, Some(file)) => TaskRun::Python(file),
        _ => {
            return Err(Fault::new(
                f.line,
                "a task runs one file: `sql: <file>` or `python: <file>`",
            ));
        }
    };
    let after = match f.take("after") {
        None => Vec::new(),
        Some(Node {
            value: Value::List(items),
            ..
        }) => items
            .into_iter()
            .map(|item| text_of(item, "after"))
            .collect::<Read<_>>()?,
        Some(node) => vec![text_of(node, "after")?],
    };
    f.finish(&[])?;
    Ok(Task { run, after })
}

/// The fields of a mapping; what is left at the end was not understood.
struct Fields {
    what: String,
    line: usize,
    left: Vec<Entry>,
}

impl Fields {
    fn of(node: Node, what: &str) -> Read<Self> {
        let left = match node.value {
            Value::Map(entries) => entries,
            Value::Null => Vec::new(),
            _ => {
                return Err(Fault::new(
                    node.line,
                    format!("{what}: expected `field: value` pairs"),
                ));
            }
        };
        Ok(Self {
            what: what.to_owned(),
            line: node.line,
            left,
        })
    }

    fn take(&mut self, key: &str) -> Option<Node> {
        let at = self.left.iter().position(|e| e.key == key)?;
        Some(self.left.remove(at).value)
    }

    fn required(&mut self, key: &str) -> Read<Node> {
        let (what, line) = (&self.what, self.line);
        let missing = Fault::new(line, format!("{what}: `{key}` is missing"));
        self.take(key).ok_or(missing)
    }

    fn text(&mut self, key: &str) -> Read<Option<String>> {
        self.take(key).map(|n| text_of(n, key)).transpose()
    }

    fn flag(&mut self, key: &str) -> Read<bool> {
        match self.take(key) {
            None => Ok(false),
            Some(node) => match node.value {
                Value::Plain(v) if v == "true" => Ok(true),
                Value::Plain(v) if v == "false" => Ok(false),
                _ => Err(Fault::new(
                    node.line,
                    format!("`{key}` must be true or false"),
                )),
            },
        }
    }

    /// A file inside the project: never absolute, never through `..`, so a bundle holds only project files.
    fn file(&mut self, key: &str) -> Read<Option<String>> {
        let Some(node) = self.take(key) else {
            return Ok(None);
        };
        let line = node.line;
        let file = text_of(node, key)?;
        // The bundle is the same for every target, so a file's name cannot depend on a parameter.
        if file.contains("${") {
            return Err(Fault::new(
                line,
                format!("`{key}: {file}`: a file path takes no `${{…}}` parameter"),
            ));
        }
        let parts: Option<Vec<&str>> = Path::new(&file)
            .components()
            .map(|c| match c {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        // One spelling for each file: `sql//a.sql` would otherwise be a second entry of the bundle.
        if let Some(parts) = parts
            && !file.contains(['\\', ':'])
            && !parts.is_empty()
        {
            Ok(Some(parts.join("/")))
        } else {
            Err(Fault::new(
                line,
                format!("`{key}: {file}` must be a path inside the project, with `/`"),
            ))
        }
    }

    fn duration(&mut self, key: &str) -> Read<Option<String>> {
        let Some(node) = self.take(key) else {
            return Ok(None);
        };
        let line = node.line;
        let text = text_of(node, key)?;
        let digits = text.strip_suffix(['s', 'm', 'h']).unwrap_or("");
        if digits.parse::<u32>().is_ok_and(|n| n > 0) {
            Ok(Some(text))
        } else {
            Err(Fault::new(
                line,
                format!("`{key}` must be a time such as 90s, 20m or 1h"),
            ))
        }
    }

    /// The entries of the mapping under `key`; none when it is absent.
    fn entries(&mut self, key: &str) -> Read<Vec<Entry>> {
        match self.take(key) {
            Some(node) => Ok(Fields::of(node, key)?.left),
            None => Ok(Vec::new()),
        }
    }

    fn refuse_later(&self, later: &[&str]) -> Read<()> {
        match self.left.iter().find(|e| later.contains(&e.key.as_str())) {
            Some(e) => Err(Fault::new(
                e.line,
                format!("`{}` is not in this version of the format", e.key),
            )),
            None => Ok(()),
        }
    }

    fn finish(self, later: &[&str]) -> Read<()> {
        self.refuse_later(later)?;
        match self.left.first() {
            Some(e) => Err(Fault::new(
                e.line,
                format!("{}: unknown field `{}`", self.what, e.key),
            )),
            None => Ok(()),
        }
    }
}

fn text_of(node: Node, key: impl Display) -> Read<String> {
    match node.value {
        Value::Plain(text) | Value::Quoted(text) if !text.is_empty() => Ok(text),
        Value::List(_) | Value::Map(_) => {
            Err(Fault::new(node.line, format!("`{key}` must be one value")))
        }
        _ => Err(Fault::new(node.line, format!("`{key}` has no value"))),
    }
}

fn number(node: Node, key: &str) -> Read<u32> {
    let line = node.line;
    match node.value {
        Value::Plain(text) => text.parse().ok(),
        _ => None,
    }
    .ok_or_else(|| Fault::new(line, format!("`{key}` must be a whole number")))
}

fn check_name(name: &str, what: &str, line: usize) -> Read<()> {
    if is_name(name) {
        Ok(())
    } else {
        Err(Fault::new(
            line,
            format!(
                "`{name}` is not a {what} name: use lower-case letters, digits, `-` and `_`, a letter first"
            ),
        ))
    }
}

/// The platform's task key, `[a-z][a-z0-9_]{0,63}`: no `-`, and one character more than [`is_name`].
fn check_task_key(key: &str, line: usize) -> Read<()> {
    let valid = key.len() <= 64
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        return Ok(());
    }
    let message = if key.contains('-') {
        format!("`{key}` is not a task name: the platform's task keys have no `-`; use `_`")
    } else {
        format!(
            "`{key}` is not a task name: use lower-case letters, digits and `_`, a letter first, \
             64 at most"
        )
    };
    Err(Fault::new(line, message))
}

fn check_node_placeholders(node: &Node, params: &BTreeMap<String, Param>) -> Read<()> {
    match &node.value {
        Value::Null => Ok(()),
        Value::Plain(text) | Value::Quoted(text) => check_placeholders(text, params, node.line),
        Value::List(items) => items
            .iter()
            .try_for_each(|item| check_node_placeholders(item, params)),
        Value::Map(entries) => entries
            .iter()
            .try_for_each(|e| check_node_placeholders(&e.value, params)),
    }
}

/// Every `${name}` must be a declared parameter; otherwise the text itself would be deployed.
fn check_placeholders(text: &str, params: &BTreeMap<String, Param>, line: usize) -> Read<()> {
    let mut rest = text;
    while let Some((_, after)) = rest.split_once("${") {
        let Some((name, tail)) = after.split_once('}') else {
            return Err(Fault::new(line, format!("`{text}`: `${{` is not closed")));
        };
        if !params.contains_key(name) {
            return Err(Fault::new(
                line,
                format!("`${{{name}}}`: no parameter `{name}` under `params:`"),
            ));
        }
        rest = tail;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::manifest::{Isolation, Project, Resource, TaskRun, Trigger};
    use crate::{Address, ExitCode};

    /// The example in the docs of `manifest`, as the one source for the test.
    fn documented_example() -> String {
        let doc = include_str!("manifest.rs");
        doc.lines()
            .skip_while(|l| *l != "//! ```yaml")
            .skip(1)
            .take_while(|l| *l != "//! ```")
            .map(|l| format!("{}\n", l.strip_prefix("//! ").unwrap_or("")))
            .collect()
    }

    fn fault(text: &str) -> String {
        let e = Project::parse(text)
            .err()
            .unwrap_or_else(|| unreachable!("accepted: {text}"));
        assert_eq!(e.exit_code(), ExitCode::Usage);
        e.to_string()
    }

    #[test]
    fn reads_the_documented_example() {
        let p = Project::parse(&documented_example()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((p.format, p.name.as_str()), (1, "sales-analytics"));
        assert_eq!(p.target(None).map(|t| t.0), Some("dev"));
        assert_eq!(p.targets["dev"].isolate, Isolation::PerUser);
        assert_eq!(p.targets["prod"].run_as.as_deref(), Some("svc-sales"));
        assert_eq!(
            p.targets["prod"].patch["job/daily_revenue.trigger.cron"],
            "0 1 * * *"
        );
        assert_eq!(p.resources.len(), 3);
        let address: Address = "job/daily_revenue"
            .parse()
            .unwrap_or_else(|e| unreachable!("{e}"));
        let Resource::Job(job) = &p.resources[&address] else {
            unreachable!("a job")
        };
        assert_eq!(job.retries, 2);
        assert_eq!(
            job.trigger,
            Some(Trigger::Cron {
                expr: "0 2 * * *".into(),
                tz: Some("Europe/Stockholm".into())
            })
        );
        assert_eq!(
            job.tasks["rollup"].run,
            TaskRun::Sql("sql/rollup.sql".into())
        );
        assert_eq!(job.order(), Ok(vec!["load", "rollup"]));
    }

    #[test]
    fn a_job_has_at_most_the_platforms_number_of_tasks() {
        let job = |n: usize| {
            let tasks: String = (0..n)
                .map(|i| format!("      t{i}: {{ sql: a.sql }}\n"))
                .collect();
            format!(
                "format: 1\nproject: p\nresources:\n  job/j:\n    compute: c\n    tasks:\n{tasks}"
            )
        };
        assert!(Project::parse(&job(100)).is_ok());
        let e = fault(&job(101));
        assert!(e.starts_with("krishiv.yaml:6: "), "{e}");
        assert!(e.contains("at most 100 tasks"), "{e}");
    }

    #[test]
    fn a_task_key_is_as_long_as_the_platform_takes() {
        let job = |key: &str| {
            format!(
                "format: 1\nproject: p\nresources:\n  job/j:\n    compute: c\n    tasks:\n      \
                 {key}: {{ sql: a.sql }}\n"
            )
        };
        assert!(Project::parse(&job(&"t".repeat(64))).is_ok());
        for key in ["t".repeat(65), "Load".into()] {
            let e = fault(&job(&key));
            assert!(e.starts_with("krishiv.yaml:7: "), "{e}");
            assert!(e.contains("letters, digits and `_`"), "{e}");
        }
        assert!(fault(&job("a-b")).contains("have no `-`"));
    }

    #[test]
    fn tasks_run_after_what_they_name_whatever_their_names() {
        let p = Project::parse(
            "format: 1\nproject: p\nresources:\n  job/j:\n    compute: c\n    tasks:\n      \
             a: { sql: a.sql, after: [z, m] }\n      m: { python: m.py, after: z }\n      z: { sql: z.sql }\n",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let Some(Resource::Job(job)) = p.resources.values().next() else {
            unreachable!("a job")
        };
        assert_eq!(job.order(), Ok(vec!["z", "m", "a"]));
    }

    #[test]
    fn mistakes_are_refused_with_their_line() {
        for (body, line, message) in [
            ("target: {}", 3, "unknown field `target`"),
            ("grants: {}", 3, "`grants` is not in this version"),
            ("params: { A: { type: string } }", 3, "not a parameter name"),
            ("params: { a: { type: float } }", 3, "unknown type `float`"),
            (
                "params: { a: { type: integer, default: x } }",
                3,
                "a whole number",
            ),
            (
                "params: { a: { type: email, default: x } }",
                3,
                "an e-mail address",
            ),
            (
                "targets:\n  dev: { workspace: w }",
                4,
                "`platform` is missing",
            ),
            (
                "targets:\n  dev: { platform: example.com, workspace: w }",
                4,
                "must be a URL",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: ../other }",
                4,
                "`workspace` must be a workspace's name",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, isolate: per-pr }",
                4,
                "not in this version",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, default: yes }",
                4,
                "true or false",
            ),
            (
                "targets:\n  a: { platform: https://a, workspace: w, default: true }\n  b: { platform: https://a, workspace: w, default: true }",
                5,
                "`a` is already the default",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, params: { x: 1 } }",
                4,
                "no parameter `x`",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, patch: { job/j.retries: 1 } }",
                4,
                "not a field of a declared resource",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, patch: { job/j.tasks.b.sql: b.sql } }\nresources:\n  job/j: { compute: c, tasks: { a: { sql: a.sql } } }",
                4,
                "there is no `b` to patch",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, patch: { job/j.retires: 1 } }\nresources:\n  job/j: { compute: c, tasks: { a: { sql: a.sql } } }",
                4,
                "unknown field `retires`",
            ),
            ("moved: {}", 3, "`moved` is not in this version"),
            ("released: {}", 3, "`released` is not in this version"),
            ("resources:\n  pipeline/p: {}", 4, "not in this version"),
            (
                "resources:\n  schema/a: { owner: \"group:eng\" }",
                4,
                "`owner` is not in this version",
            ),
            (
                "resources:\n  job/j: { compute: c, owner: x, tasks: { a: { sql: a.sql } } }",
                4,
                "`owner` is not in this version",
            ),
            (
                "resources:\n  table/t: { grants: {} }",
                4,
                "`grants` is not in this version",
            ),
            (
                "resources:\n  schema/workspace.${s}: {}",
                4,
                "no parameter `s`",
            ),
            (
                "resources:\n  schema/a: { owner: \"${s\" }",
                4,
                "is not closed",
            ),
            (
                "resources:\n  schema/a: { ownr: x }",
                4,
                "schema/a: unknown field `ownr`",
            ),
            (
                "resources:\n  schema/a: 1",
                4,
                "expected `field: value` pairs",
            ),
            (
                "resources:\n  compute/c: { size: small, idle_stop: 20 }",
                4,
                "90s, 20m or 1h",
            ),
            (
                "resources:\n  table/t: { columns: ../t.yaml }",
                4,
                "inside the project",
            ),
            (
                "resources:\n  table/t: { columns: /etc/t.yaml }",
                4,
                "inside the project",
            ),
            (
                "resources:\n  job/j: { compute: c }",
                4,
                "at least one task",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    tasks: { a: { sql: a.sql, after: b } }",
                6,
                "no task `b`",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    tasks: { a: { sql: a.sql, after: a } }",
                5,
                "wait for each other: a",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    tasks: { a: { sql: a.sql, python: a.py } }",
                6,
                "runs one file",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    tasks: { a: { for_each: [x], sql: a.sql } }",
                6,
                "not in this version",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    trigger: { cron: \"0 2 * *\" }\n    tasks: { a: { sql: a.sql } }",
                6,
                "five fields",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    trigger: { file_arrived: v }\n    tasks: { a: { sql: a.sql } }",
                6,
                "not in this version",
            ),
            (
                "resources:\n  job/j:\n    compute: [c]\n    tasks: { a: { sql: a.sql } }",
                5,
                "must be one value",
            ),
            (
                "resources:\n  job/j:\n    compute:\n    tasks: { a: { sql: a.sql } }",
                5,
                "has no value",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    retries: many\n    tasks: { a: { sql: a.sql } }",
                6,
                "a whole number",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    retries: 11\n    tasks: { a: { sql: a.sql } }",
                6,
                "`retries` is at most 10",
            ),
            (
                "resources:\n  job/j:\n    compute: c\n    tasks:\n      load-orders: { sql: a.sql }",
                7,
                "the platform's task keys have no `-`",
            ),
            (
                "targets:\n  dev: { platform: https://a, workspace: w, patch: { job/j.retries: 11 } }\n\
                 resources:\n  job/j:\n    compute: c\n    tasks: { a: { sql: a.sql } }",
                4,
                "`retries` is at most 10",
            ),
            (
                "resources:\n  alert/late: [1]",
                4,
                "alert/late: expected `field: value` pairs",
            ),
            (
                "resources:\n  dashboard/sales:",
                4,
                "dashboard/sales: expected `field: value` pairs",
            ),
        ] {
            let e = fault(&format!("format: 1\nproject: p\n{body}\n"));
            assert!(e.contains(message), "{body}: {e}");
            assert!(
                e.starts_with(&format!("krishiv.yaml:{line}: ")),
                "{body}: {e}"
            );
        }
    }

    #[test]
    fn the_header_is_checked_first() {
        assert!(fault("project: p\n").contains("`format` is missing"));
        assert!(fault("format: 2\nproject: p\n").contains("reads format 1"));
        assert!(fault("format: 1\n").contains("`project` is missing"));
        assert!(fault("format: 1\nproject: My Project\n").contains("not a project name"));
    }

    #[test]
    fn a_file_has_one_spelling() {
        for file in ["sql/a.sql", "sql//a.sql", "sql/./a.sql", "sql/a.sql/"] {
            let text =
                format!("format: 1\nproject: p\nresources:\n  table/t: {{ columns: {file} }}\n");
            let files = Project::parse(&text).map(|p| {
                let files = p.files().into_iter().map(|(_, f)| f.to_owned());
                files.collect::<Vec<_>>()
            });
            assert_eq!(files.ok(), Some(vec!["sql/a.sql".to_owned()]), "{file}");
        }
    }

    #[test]
    fn a_file_path_takes_no_parameter() {
        let text = "format: 1\nproject: p\nparams:\n  t: { type: string, default: a }\nresources:\n  \
                    table/t: { columns: \"schema/${t}.yaml\" }\n";
        let error = Project::parse(text).map(|_| ()).map_err(|e| e.to_string());
        assert!(
            error.as_ref().is_err_and(|e| e.contains("takes no `${")),
            "{error:?}"
        );
    }
}
