// SPDX-License-Identifier: Apache-2.0
//! Reads Databricks pipeline settings: the JSON of one pipeline, or the pipelines of a bundle.

use crate::Outcome::{Different, NotRecognised, NotTranslated, Translated};
use crate::report::Notes;
use crate::yaml::{Entry, Node, Value};

/// What a pipeline's settings say, in the words of `spark-pipeline.yml`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    pub name: Option<String>,
    pub catalog: Option<String>,
    pub database: Option<String>,
    pub configuration: Vec<(String, String)>,
    pub libraries: Vec<Library>,
}

/// One source of a pipeline: a file, or a pattern such as `transformations/**`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Library {
    pub line: usize,
    pub path: String,
}

/// The parts of a bundle file that decide what its pipelines are.
#[derive(Debug, Default)]
pub(crate) struct Bundle {
    pub name: Option<String>,
    pub include: Vec<Library>,
    /// `variables.<name>.default`.
    pub variables: Vec<(String, Node)>,
    /// `resources.pipelines.<key>`.
    pub pipelines: Vec<(String, Node)>,
}

/// Whether this is a bundle file, and not the settings of one pipeline.
pub(crate) fn is_bundle(root: &Node) -> bool {
    ["bundle", "resources", "include", "targets", "variables"]
        .iter()
        .any(|key| get(root, key).is_some())
}

/// Whether a file nobody named decides what a pipeline is. Stricter than `is_bundle`: many tools have an `include`.
pub(crate) fn holds_pipelines(root: &Node) -> bool {
    let spec = get(root, "spec").unwrap_or(root);
    get(spec, "libraries").is_some()
        || get(root, "resources").is_some_and(|r| get(r, "pipelines").is_some())
}

/// Reads one file of a bundle.
pub(crate) fn bundle(root: Node, notes: &mut Notes<'_>) -> Bundle {
    let mut out = Bundle::default();
    for Entry { key, line, value } in entries(root, "the file", notes) {
        match key.as_str() {
            "bundle" => {
                for entry in entries(value, &key, notes) {
                    let construct = format!("bundle.{}", entry.key);
                    if entry.key != "name" {
                        notes.add(entry.line, construct, Different, "left out: the new project does not use it");
                    } else if let Some(name) = text(&entry.value) {
                        out.name = Some(name.to_owned());
                        notes.add(line, "bundle", Translated, "");
                    } else {
                        notes.add(entry.line, construct, NotRecognised, NOT_TEXT);
                    }
                }
            }
            "include" => {
                for item in items(value, &key, notes) {
                    match text(&item) {
                        Some(path) => out.include.push(Library { line: item.line, path: path.to_owned() }),
                        None => notes.add(item.line, "include", NotRecognised, NOT_TEXT),
                    }
                }
            }
            "variables" => {
                for entry in entries(value, &key, notes) {
                    let construct = format!("variables.{}", entry.key);
                    let default = entries(entry.value, &construct, notes).into_iter().find(|e| e.key == "default");
                    let (outcome, note) = match default {
                        Some(default) => {
                            out.variables.push((entry.key.clone(), default.value));
                            (Different, "its default is written where it is used. For a value per target, make it a parameter in `krishiv.yaml`")
                        }
                        None => (NotTranslated, "it has no default: write its value where `${var...}` is left"),
                    };
                    notes.add(entry.line, construct, outcome, note);
                }
            }
            "resources" => {
                for kind in entries(value, &key, notes) {
                    if kind.key == "pipelines" {
                        out.pipelines.extend(entries(kind.value, "resources.pipelines", notes).into_iter().map(|e| (e.key, e.value)));
                    } else {
                        let construct = format!("resources.{}", kind.key);
                        notes.add(kind.line, construct, NotTranslated, "only pipelines are converted: write this resource in `krishiv.yaml` yourself");
                    }
                }
            }
            "targets" => notes.add(line, key, NotTranslated, "set the platform and workspace of each target in `krishiv.yaml`, and what a target overrides as parameters"),
            "permissions" | "run_as" => notes.add(line, key, NotTranslated, ACCESS),
            "workspace" | "sync" | "presets" => notes.add(line, key, Different, "left out: it says how Databricks stores the bundle"),
            "artifacts" | "scripts" | "experimental" | "python" => notes.add(line, key, NotTranslated, "it builds or runs something: do this in your CI"),
            _ => notes.add(line, key, NotRecognised, "left out"),
        }
    }
    out
}

const NOT_TEXT: &str = "left out: it is not text";
const ACCESS: &str = "access is not carried over: grant it on the platform";

/// Reads the settings of one pipeline.
pub(crate) fn pipeline(root: Node, notes: &mut Notes<'_>) -> Settings {
    let mut out = Settings::default();
    let first = root.line;
    for Entry { key, line, value } in entries(root, "the pipeline", notes) {
        let scalar = text(&value).map(str::to_owned);
        match key.as_str() {
            "name" | "catalog" | "schema" | "target" => {
                let Some(value) = scalar else {
                    notes.add(line, key, NotRecognised, NOT_TEXT);
                    continue;
                };
                if !unresolved(line, &value, notes) {
                    notes.add(line, format!("{key}: {value}"), Translated, "");
                }
                match key.as_str() {
                    "name" => out.name = Some(value),
                    "catalog" => out.catalog = Some(value),
                    // `target` is the old name of `schema`, which wins.
                    "schema" => out.database = Some(value),
                    _ => out.database = out.database.or(Some(value)),
                }
            }
            "configuration" => configuration(value, notes, &mut out),
            "libraries" => {
                for item in items(value, &key, notes) {
                    library(item, notes, &mut out);
                }
            }
            "continuous" if scalar.as_deref() == Some("false") => {
                notes.add(line, "continuous: false", Translated, "")
            }
            _ => {
                if key == "clusters" {
                    clusters(value, notes);
                }
                let (outcome, note) = setting(&key);
                notes.add(line, key, outcome, note);
            }
        }
    }
    if out.libraries.is_empty() {
        notes.add(
            first,
            "libraries",
            NotTranslated,
            "no source file is named: the new pipeline is empty",
        );
    }
    out
}

fn configuration(node: Node, notes: &mut Notes<'_>, out: &mut Settings) {
    for Entry { key, line, value } in entries(node, "configuration", notes) {
        let construct = format!("configuration.{key}");
        let Some(value) = text(&value).map(str::to_owned) else {
            notes.add(line, construct, NotRecognised, NOT_TEXT);
            continue;
        };
        if value.contains("{{secrets/") {
            notes.add(line, construct, NotTranslated, "it reads a Databricks secret, and is left as written: use a secret of the platform");
        } else if key.starts_with("spark.databricks.") || key.starts_with("pipelines.") {
            notes.add(line, construct, NotTranslated, "a Databricks setting, left as written: it does nothing here, so check what the pipeline needs instead");
        } else if !unresolved(line, &value, notes) {
            notes.add(line, construct, Translated, "");
        }
        out.configuration.push((key, value));
    }
}

/// The settings of a cluster that change what the pipeline does, not only how fast.
fn clusters(value: Node, notes: &mut Notes<'_>) {
    let kept = [
        ("spark_conf", "write these settings under `configuration`"),
        (
            "spark_env_vars",
            "source files that read these variables need another way to get the values",
        ),
        (
            "init_scripts",
            "nothing is run on the machines: put the packages in the pipeline's environment",
        ),
    ];
    for cluster in items(value, "clusters", notes) {
        for (key, note) in kept {
            if let Some(found) = get(&cluster, key) {
                notes.add(found.line, format!("clusters.{key}"), NotTranslated, note);
            }
        }
    }
}

fn library(item: Node, notes: &mut Notes<'_>, out: &mut Settings) {
    for Entry { key, line, value } in entries(item, "libraries", notes) {
        let path = match key.as_str() {
            "notebook" | "file" => get(&value, "path"),
            "glob" => get(&value, "include"),
            "jar" | "whl" | "maven" | "pypi" => {
                notes.add(
                    line,
                    format!("libraries.{key}"),
                    NotTranslated,
                    "packages are not carried over: list them in the pipeline's environment",
                );
                continue;
            }
            _ => None,
        };
        match path.and_then(text) {
            Some(path) => out.libraries.push(Library {
                line,
                path: path.to_owned(),
            }),
            None => notes.add(line, format!("libraries.{key}"), NotRecognised, "left out"),
        }
    }
}

/// What becomes of a setting that `spark-pipeline.yml` has no key for.
fn setting(key: &str) -> (crate::Outcome, &'static str) {
    match key {
        "storage" => (
            NotTranslated,
            "tables do not move with the settings: name a new folder in `spark-pipeline.yml`",
        ),
        "continuous" | "trigger" => (
            NotTranslated,
            "the pipeline runs when it is started: give it a schedule",
        ),
        "clusters" => (
            Different,
            "left out: choose a compute for the pipeline in `krishiv.yaml`",
        ),
        "development" | "channel" | "edition" | "photon" | "serverless" => {
            (Different, "left out: it chooses a Databricks runtime")
        }
        "id"
        | "parent_path"
        | "deployment"
        | "allow_duplicate_names"
        | "cascade_on_destroy"
        | "dry_run"
        | "lifecycle"
        | "testing"
        | "tags"
        | "budget_policy_id"
        | "usage_policy_id"
        | "restart_window" => (
            Different,
            "left out: it manages the pipeline inside Databricks",
        ),
        "root_path" => (
            Different,
            "left out: only the files under `libraries` are copied. Copy the modules they import too",
        ),
        "permissions" | "run_as" => (NotTranslated, ACCESS),
        "notifications" => (NotTranslated, "set up notifications on the platform"),
        "environment" => (
            NotTranslated,
            "packages are not carried over: list them in the pipeline's environment",
        ),
        "event_log" => (
            NotTranslated,
            "the platform keeps its own event log: change what reads this table",
        ),
        "parameters" => (NotTranslated, "write the values under `configuration`"),
        "filters" => (
            NotTranslated,
            "it chooses packages inside a source file: remove the ones that must not run",
        ),
        "ingestion_definition" | "gateway_definition" => (
            NotTranslated,
            "a managed ingestion has no source files: create an ingest on the platform",
        ),
        _ => (NotRecognised, "left out"),
    }
}

/// Reports a `${...}` that is still there after the variables were put in. It stays as written.
fn unresolved(line: usize, value: &str, notes: &mut Notes<'_>) -> bool {
    let found = value.contains("${");
    if found {
        notes.add(
            line,
            value,
            NotTranslated,
            "left as written: Krishiv does not know this reference, so write its value",
        );
    }
    found
}

/// Puts the values of `known` where `${name}` stands. Once: a value is not searched again, so the text stays bounded.
pub(crate) fn substitute(node: &mut Node, known: &[(String, Node)]) {
    let line = node.line;
    match &mut node.value {
        Value::Plain(value) | Value::Quoted(value) => {
            let whole = value.strip_prefix("${").and_then(|v| v.strip_suffix('}'));
            if let Some((_, new)) = whole.and_then(|name| known.iter().find(|(n, _)| n == name)) {
                *node = Node {
                    line,
                    value: new.value.clone(),
                };
                return;
            }
            let mut out = String::with_capacity(value.len());
            let mut rest = value.as_str();
            while let Some(start) = rest.find("${") {
                let end = rest[start..]
                    .find('}')
                    .map_or(rest.len(), |e| start + e + 1);
                let name = rest[start + 2..end].trim_end_matches('}');
                let new = known
                    .iter()
                    .find(|(n, _)| n == name)
                    .and_then(|(_, node)| text(node));
                out.push_str(&rest[..start]);
                out.push_str(new.unwrap_or(&rest[start..end]));
                rest = &rest[end..];
            }
            out.push_str(rest);
            *value = out;
        }
        Value::List(list) => list.iter_mut().for_each(|n| substitute(n, known)),
        Value::Map(map) => map.iter_mut().for_each(|e| substitute(&mut e.value, known)),
        Value::Null => {}
    }
}

/// The value of `key` when `node` is a mapping that has it.
pub(crate) fn get<'a>(node: &'a Node, key: &str) -> Option<&'a Node> {
    let Value::Map(map) = &node.value else {
        return None;
    };
    map.iter().find(|e| e.key == key).map(|e| &e.value)
}

fn text(node: &Node) -> Option<&str> {
    match &node.value {
        Value::Plain(text) | Value::Quoted(text) => Some(text),
        _ => None,
    }
}

/// The keys of a mapping. Nothing after the key means none; any other value is reported as `what`.
fn entries(node: Node, what: &str, notes: &mut Notes<'_>) -> Vec<Entry> {
    match node.value {
        Value::Map(map) => return map,
        Value::Null => {}
        _ => notes.add(
            node.line,
            what,
            NotRecognised,
            "left out: `key: value` lines were expected here",
        ),
    }
    Vec::new()
}

/// The items of a list, like [`entries`].
fn items(node: Node, what: &str, notes: &mut Notes<'_>) -> Vec<Node> {
    match node.value {
        Value::List(list) => return list,
        Value::Null => {}
        _ => notes.add(
            node.line,
            what,
            NotRecognised,
            "left out: a list was expected here",
        ),
    }
    Vec::new()
}
