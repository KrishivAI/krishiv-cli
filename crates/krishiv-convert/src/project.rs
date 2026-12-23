// SPDX-License-Identifier: Apache-2.0
//! Turns a bundle, a settings file, one source file or a folder of them into a project.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use crate::report::Notes;
use crate::settings::{self, Bundle, Library, Settings};
use crate::yaml::{Node, Value};
use crate::{Check, Entry, Outcome, Report, convert_python, convert_sql};

const BUNDLE_FILE: &str = "databricks.yml";
/// In a bundle, the folder that holds `databricks.yml`.
const BUNDLE_ROOT: &str = "${workspace.file_path}/";

/// What the source files do not say.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The project's name; from the bundle, the file or the folder when absent.
    pub name: Option<String>,
    /// Where the pipelines keep their state, such as `s3://bucket/pipelines`. Each one gets a folder in it.
    pub storage: Option<String>,
}

/// A converted project, not written yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// The project's name.
    pub name: String,
    /// The files by path, with `/` between folders. The two report files are among them.
    pub files: BTreeMap<String, String>,
    /// What became of every construct.
    pub report: Report,
}

/// Why nothing was converted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConvertError {
    /// The caller has to change the command.
    #[error("{0}")]
    Usage(String),
    /// A settings file is not valid.
    #[error("{path}:{line}: {message}")]
    Settings {
        /// The file.
        path: String,
        /// The line, from 1.
        line: usize,
        /// What is wrong.
        message: String,
    },
    /// A file or folder could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file or folder.
        path: String,
        /// The cause.
        source: std::io::Error,
    },
}

impl Project {
    /// Converts `input`: a bundle (its folder or `databricks.yml`), the settings of a pipeline as YAML or JSON, a `.py`
    /// or `.sql` file, or a folder of them. Only files in the input's own folder are read, and no code is run.
    ///
    /// # Errors
    ///
    /// When the input is none of these, holds nothing to convert, or cannot be read.
    pub fn convert(input: &Path, options: &Options) -> Result<Self, ConvertError> {
        let is_dir = std::fs::metadata(input).map_err(io(input))?.is_dir();
        let bundle = input.join(BUNDLE_FILE);
        let (root, file) = if !is_dir {
            (
                input.parent().unwrap_or(Path::new("")),
                Some(input.to_owned()),
            )
        } else if bundle.is_file() {
            (input, Some(bundle))
        } else {
            (input, None)
        };
        let root = if root.as_os_str().is_empty() {
            Path::new(".")
        } else {
            root
        };
        let root = root.canonicalize().map_err(io(root))?;
        let folder = if is_dir {
            root.file_name()
        } else {
            input.file_stem()
        };
        let folder = folder.map(|n| identifier(&n.to_string_lossy()));
        let mut work = Work {
            root,
            files: BTreeMap::new(),
            entries: Vec::new(),
            reported: BTreeSet::new(),
            keys: Vec::new(),
            storage: options.storage.clone(),
        };

        let found = match &file {
            None => {
                let all = Library {
                    line: 1,
                    path: "**".into(),
                };
                work.plain(folder.as_deref(), all)?;
                None
            }
            Some(file) => {
                let name = file
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match extension(&name) {
                    "py" | "sql" => {
                        work.plain(
                            folder.as_deref(),
                            Library {
                                line: 1,
                                path: name,
                            },
                        )?;
                        None
                    }
                    "yml" | "yaml" | "json" => work.settings(&name, folder.as_deref())?,
                    "ipynb" => return Err(ConvertError::Usage(format!("{name}: {NOTEBOOK}"))),
                    _ => {
                        return Err(ConvertError::Usage(format!(
                            "{name}: expected a folder or a .yml, .json, .py or .sql file"
                        )));
                    }
                }
            }
        };
        if work.keys.is_empty() {
            return Err(ConvertError::Usage(format!(
                "{}: no pipeline found",
                input.display()
            )));
        }
        let name = match &options.name {
            Some(name) if identifier(name) == *name => name.clone(),
            Some(name) => {
                return Err(ConvertError::Usage(format!(
                    "`{name}` is not a project name: use lower-case letters, digits, `-` and `_`, a letter first"
                )));
            }
            None => found.or(folder).unwrap_or_else(|| "converted".into()),
        };
        Ok(work.finish(name))
    }

    /// Writes the project into `dir`, made when absent. It must be empty, a `.git` folder aside.
    ///
    /// # Errors
    ///
    /// When `dir` has files in it: nothing is written then. When a folder or file cannot be made.
    pub fn write(&self, dir: &Path) -> Result<(), ConvertError> {
        match std::fs::read_dir(dir) {
            Ok(entries) => {
                for entry in entries {
                    if entry.map_err(io(dir))?.file_name() != ".git" {
                        return Err(ConvertError::Usage(format!(
                            "`{}` is not empty; nothing was written",
                            dir.display()
                        )));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io(dir)(e)),
        }
        for (path, text) in &self.files {
            let file = dir.join(path);
            file.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                // `create_new`: a file that appeared since the check is kept.
                .and_then(|()| std::fs::File::create_new(&file))
                .and_then(|mut f| f.write_all(text.as_bytes()))
                .map_err(io(&file))?;
        }
        Ok(())
    }
}

const NOTEBOOK: &str =
    "a notebook file (.ipynb) is not read: export it from Databricks as a source file";

struct Work {
    /// Absolute, without links: nothing outside it is read.
    root: PathBuf,
    files: BTreeMap<String, String>,
    entries: Vec<Entry>,
    /// The source files that are in the report already: two pipelines may share one.
    reported: BTreeSet<String>,
    /// The name of each pipeline in the project.
    keys: Vec<String>,
    storage: Option<String>,
}

impl Work {
    /// Source files without settings.
    fn plain(&mut self, name: Option<&str>, library: Library) -> Result<(), ConvertError> {
        let settings = Settings {
            libraries: vec![library],
            ..Settings::default()
        };
        let name = name.unwrap_or("pipeline");
        let mut notes = Notes::new("");
        let sources = self.sources("", &settings.libraries, &mut notes)?;
        // No settings file names these: each note is about the file itself.
        self.entries
            .extend(notes.finish().into_iter().map(|entry| Entry {
                file: entry.construct.clone(),
                ..entry
            }));
        if !sources.is_empty() {
            self.pipeline(name, &settings, sources);
        }
        Ok(())
    }

    /// A bundle, or the settings of one pipeline. Returns the bundle's name.
    fn settings(
        &mut self,
        file: &str,
        fallback: Option<&str>,
    ) -> Result<Option<String>, ConvertError> {
        let root = self.yaml(file)?;
        if !settings::is_bundle(&root) {
            // The API answers with the settings under `spec`.
            let spec = settings::get(&root, "spec").cloned().unwrap_or(root);
            if settings::get(&spec, "libraries").is_none() {
                return Ok(None);
            }
            self.one(file, fallback.unwrap_or("pipeline"), spec)?;
            return Ok(None);
        }
        let mut notes = Notes::new(file);
        let mut bundle = settings::bundle(root, &mut notes);
        self.entries.extend(notes.finish());
        let mut pipelines: Vec<_> = std::mem::take(&mut bundle.pipelines)
            .into_iter()
            .map(|p| (file.to_owned(), p))
            .collect();
        for included in self.included(&bundle, file)? {
            let mut notes = Notes::new(&included);
            let more = settings::bundle(self.yaml(&included)?, &mut notes);
            self.entries.extend(notes.finish());
            bundle.variables.extend(more.variables);
            pipelines.extend(more.pipelines.into_iter().map(|p| (included.clone(), p)));
        }
        let mut known: Vec<(String, Node)> = bundle
            .variables
            .into_iter()
            .map(|(name, value)| (format!("var.{name}"), value))
            .collect();
        if let Some(name) = &bundle.name {
            known.push((
                "bundle.name".into(),
                Node {
                    line: 1,
                    value: Value::Quoted(name.clone()),
                },
            ));
        }
        for (file, (key, mut node)) in pipelines {
            settings::substitute(&mut node, &known);
            self.one(&file, &key, node)?;
        }
        Ok(bundle.name.map(|name| identifier(&name)))
    }

    /// The files that `include` names, `databricks.yml` itself aside.
    fn included(&self, bundle: &Bundle, file: &str) -> Result<Vec<String>, ConvertError> {
        if bundle.include.is_empty() {
            return Ok(Vec::new());
        }
        let mut files = self.walk()?;
        files.retain(|f| {
            f != file
                && bundle
                    .include
                    .iter()
                    .any(|p| matches(p.trim_start_matches("./"), f))
        });
        Ok(files)
    }

    fn one(&mut self, file: &str, key: &str, node: Node) -> Result<(), ConvertError> {
        let mut notes = Notes::new(file);
        let settings = settings::pipeline(node, &mut notes);
        let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
        let sources = self.sources(folder, &settings.libraries, &mut notes)?;
        self.entries.extend(notes.finish());
        self.pipeline(key, &settings, sources);
        Ok(())
    }

    /// The source files the libraries name, and the `include` lines for `spark-pipeline.yml`.
    fn sources(
        &self,
        folder: &str,
        libraries: &[Library],
        notes: &mut Notes<'_>,
    ) -> Result<Vec<Source>, ConvertError> {
        let mut out: Vec<Source> = Vec::new();
        let files = if libraries.is_empty() {
            Vec::new()
        } else {
            self.walk()?
        };
        for Library { line, path } in libraries {
            let inside = match path.strip_prefix(BUNDLE_ROOT) {
                Some(rest) => normal("", rest),
                None => normal(folder, path),
            };
            let Some(pattern) = inside else {
                notes.add(*line, path, Outcome::NotTranslated, "the file is not in the folder of the settings: export it, put it there and give its relative path");
                continue;
            };
            let named = |f: &&String| {
                **f == pattern
                    || matches(&pattern, f)
                    || f.rsplit_once('.').is_some_and(|(stem, end)| {
                        stem == pattern && matches!(end, "py" | "sql" | "ipynb")
                    })
            };
            let mut found = false;
            for file in files.iter().filter(named) {
                match extension(file) {
                    "py" | "sql" => {
                        found = true;
                        let include = match pattern.strip_suffix("/**") {
                            Some(folder) if !folder.contains(['*', '?']) => pattern.clone(),
                            _ => file.clone(),
                        };
                        if !out.iter().any(|s| s.file == *file) {
                            out.push(Source {
                                file: file.clone(),
                                include,
                            });
                        }
                    }
                    "ipynb" => {
                        found = true;
                        notes.add(*line, file, Outcome::NotTranslated, NOTEBOOK);
                    }
                    _ => {}
                }
            }
            if !found {
                notes.add(*line, path, Outcome::NotTranslated, "no .py or .sql file with this name: export it from Databricks and convert again");
            }
        }
        Ok(out)
    }

    fn pipeline(&mut self, key: &str, settings: &Settings, sources: Vec<Source>) {
        let base = identifier(key);
        let mut key = base.clone();
        let mut n = 2;
        while self.keys.contains(&key) {
            key = format!("{base}_{n}");
            n += 1;
        }
        let dir = format!("pipelines/{key}");
        let mut checks: Vec<Check> = Vec::new();
        for source in &sources {
            // `sources` holds only files that `walk` read the names of; one that is gone or not text is reported.
            let text = match std::fs::read_to_string(self.root.join(&source.file)) {
                Ok(text) => text,
                Err(e) => {
                    let mut notes = Notes::new(&source.file);
                    notes.add(
                        1,
                        &source.file,
                        Outcome::NotTranslated,
                        format!("the file cannot be read: {e}"),
                    );
                    self.entries.extend(notes.finish());
                    continue;
                }
            };
            let converted = if extension(&source.file) == "py" {
                convert_python(&source.file, &text)
            } else {
                convert_sql(&source.file, &text)
            };
            if self.reported.insert(source.file.clone()) {
                self.entries.extend(converted.entries);
            }
            self.files
                .insert(format!("{dir}/{}", source.file), converted.text);
            checks.extend(converted.checks);
        }
        self.write_checks(&dir, &checks);
        let spec = self.spec(&key, settings, &sources);
        self.files.insert(format!("{dir}/spark-pipeline.yml"), spec);
        self.keys.push(key);
    }

    fn write_checks(&mut self, dir: &str, checks: &[Check]) {
        let mut by_dataset: Vec<(&str, Vec<&Check>)> = Vec::new();
        for check in checks {
            match by_dataset.iter_mut().find(|(d, _)| *d == check.dataset) {
                Some((_, list)) => list.push(check),
                None => by_dataset.push((&check.dataset, vec![check])),
            }
        }
        for (dataset, list) in by_dataset {
            let mut text = format!("dataset: {}\nchecks:\n", quoted(dataset));
            for check in list {
                let _ = writeln!(
                    text,
                    "  - {{name: {}, expr: {}, action: warn}}",
                    quoted(&check.name),
                    quoted(&check.expr)
                );
            }
            // Lower case: two names that differ in case only are one file on some machines.
            let file: String = dataset
                .to_lowercase()
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || matches!(c, '.' | '-') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let mut path = format!("{dir}/checks/{file}.yml");
            let mut n = 2;
            while self.files.contains_key(&path) {
                path = format!("{dir}/checks/{file}_{n}.yml");
                n += 1;
            }
            self.files.insert(path, text);
        }
    }

    /// `spark-pipeline.yml`.
    fn spec(&mut self, key: &str, settings: &Settings, sources: &[Source]) -> String {
        let mut out = format!(
            "name: {}\n",
            quoted(settings.name.as_deref().unwrap_or(key))
        );
        if let Some(storage) = &self.storage {
            let _ = writeln!(
                out,
                "storage: {}",
                quoted(&format!("{}/{key}", storage.trim_end_matches('/')))
            );
        } else {
            out.push_str("# Set this to a folder of your own, then remove the `#`. The pipeline does not start without it.\n# storage: s3://<bucket>/<folder>\n");
            self.entries.push(Entry {
                file: format!("pipelines/{key}/spark-pipeline.yml"),
                line: 3,
                construct: "storage".into(),
                outcome: Outcome::Different,
                note: "Databricks chooses where a pipeline keeps its state; here you do. Set `storage`, or convert again with `--storage`".into(),
            });
        }
        for (name, value) in [
            ("catalog", &settings.catalog),
            ("database", &settings.database),
        ] {
            if let Some(value) = value {
                let _ = writeln!(out, "{name}: {}", quoted(value));
            }
        }
        if !settings.configuration.is_empty() {
            out.push_str("configuration:\n");
            for (name, value) in &settings.configuration {
                let _ = writeln!(out, "  {}: {}", quoted(name), quoted(value));
            }
        }
        if sources.is_empty() {
            out.push_str("libraries: []\n");
            return out;
        }
        out.push_str("libraries:\n");
        let mut seen = BTreeSet::new();
        for source in sources.iter().filter(|s| seen.insert(&s.include)) {
            let _ = writeln!(out, "  - glob: {{include: {}}}", quoted(&source.include));
        }
        out
    }

    fn finish(mut self, name: String) -> Project {
        let mut text = format!(
            "format: 1\nproject: {name}\n\n# Where `krishiv plan` and `krishiv deploy` go. Set your platform's address and workspace.\n\
             targets:\n  staging: {{ platform: https://krishiv.example.com, workspace: staging, default: true }}\n\nresources:\n"
        );
        for key in &self.keys {
            let _ = writeln!(
                text,
                "  pipeline/{key}: {{ spec: pipelines/{key}/spark-pipeline.yml }}"
            );
        }
        self.files.insert("krishiv.yaml".into(), text);
        let report = Report {
            entries: self.entries,
        };
        self.files
            .insert("migration-report.md".into(), report.to_markdown());
        self.files.insert(
            "migration-report.json".into(),
            format!("{:#}\n", report.to_json()),
        );
        Project {
            name,
            files: self.files,
            report,
        }
    }

    fn yaml(&self, file: &str) -> Result<Node, ConvertError> {
        let path = self.root.join(file);
        let text = std::fs::read_to_string(&path).map_err(io(&path))?;
        crate::yaml::parse(&text).map_err(|fault| ConvertError::Settings {
            path: file.into(),
            line: fault.line,
            message: fault.message,
        })
    }

    /// Every file below the root, sorted, with `/` between folders. Links and hidden files are left out, so nothing
    /// outside the root is read.
    fn walk(&self) -> Result<Vec<String>, ConvertError> {
        let mut out = Vec::new();
        let mut folders = vec![(self.root.clone(), String::new())];
        while let Some((folder, prefix)) = folders.pop() {
            for entry in std::fs::read_dir(&folder).map_err(io(&folder))? {
                let entry = entry.map_err(io(&folder))?;
                let kind = entry.file_type().map_err(io(&folder))?;
                // A name that is not Unicode cannot be written in a settings file.
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                if kind.is_dir() {
                    folders.push((entry.path(), format!("{prefix}{name}/")));
                } else if kind.is_file() {
                    out.push(format!("{prefix}{name}"));
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

struct Source {
    file: String,
    include: String,
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> ConvertError + use<> {
    let path = path.display().to_string();
    move |source| ConvertError::Io { path, source }
}

fn quoted(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn extension(file: &str) -> &str {
    file.rsplit_once('.').map_or("", |(_, end)| end)
}

/// `text` as a name in a project: lower-case letters, digits, `-` and `_`, a letter first, at most 63 characters.
fn identifier(text: &str) -> String {
    let mut out: String = text
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if !out.starts_with(|c: char| c.is_ascii_lowercase()) {
        out.insert(0, 'p');
    }
    // Room for the number of a second pipeline with this name.
    out.truncate(56);
    out
}

/// `path` from `folder`, without `.` and `..`; `None` when it is absolute or leads out of the root.
fn normal(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

/// Whether `path` matches `pattern`: `**` stands for any folders, `*` and `?` for characters of one name.
fn matches(pattern: &str, path: &str) -> bool {
    let names: Vec<&str> = path.split('/').collect();
    // `reached[i]`: the pattern so far matches the first `i` names.
    let mut reached = vec![false; names.len() + 1];
    reached[0] = true;
    for part in pattern.split('/') {
        let mut next = vec![false; names.len() + 1];
        for at in 0..=names.len() {
            next[at] = if part == "**" {
                reached[at] || (at > 0 && next[at - 1])
            } else {
                at > 0 && reached[at - 1] && name_matches(part, names[at - 1])
            };
        }
        reached = next;
    }
    reached[names.len()]
}

fn name_matches(pattern: &str, name: &str) -> bool {
    let name: Vec<char> = name.chars().collect();
    let mut reached = vec![false; name.len() + 1];
    reached[0] = true;
    for part in pattern.chars() {
        let mut next = vec![false; name.len() + 1];
        for at in 0..=name.len() {
            next[at] = match part {
                '*' => reached[at] || (at > 0 && next[at - 1]),
                _ => at > 0 && reached[at - 1] && (part == '?' || part == name[at - 1]),
            };
        }
        reached = next;
    }
    reached[name.len()]
}

#[cfg(test)]
mod tests {
    use super::{identifier, matches, normal};

    #[test]
    fn patterns() {
        for (pattern, path, expected) in [
            ("resources/*.yml", "resources/a.yml", true),
            ("resources/*.yml", "resources/b/a.yml", false),
            ("resources/**/*.yml", "resources/a.yml", true),
            ("resources/**/*.yml", "resources/b/c/a.yml", true),
            ("src/**", "src/a/b.sql", true),
            ("src/**", "other/b.sql", false),
            ("**", "a.sql", true),
            ("a?c.sql", "abc.sql", true),
            ("a?c.sql", "ac.sql", false),
        ] {
            assert_eq!(matches(pattern, path), expected, "{pattern} {path}");
        }
        assert!(!matches(&"*a".repeat(2_000), &"a".repeat(1_000)));
    }

    #[test]
    fn paths_stay_in_the_root() {
        assert_eq!(
            normal("resources", "../src/./a.py").as_deref(),
            Some("src/a.py")
        );
        assert_eq!(normal("resources", "../../a.py"), None);
        assert_eq!(normal("", "/Workspace/a.py"), None);
    }

    #[test]
    fn names() {
        assert_eq!(identifier("My Pipeline.v2"), "my_pipeline_v2");
        assert_eq!(identifier("2024"), "p2024");
        assert_eq!(identifier(""), "p");
    }
}
