// SPDX-License-Identifier: Apache-2.0
//! The resolved resources: what a target gets of a project, with its patches applied, every parameter filled in,
//! SQL files split into statements and per-person names written out. The platform reads no YAML; it reads this.
//!
//! Each resource is `{"address", "spec"}`:
//!
//! | Kind | `spec` |
//! |---|---|
//! | `schema`, `secret` | `{}` |
//! | `table` | `{"protect", "columns": [{"name", "type"}]}`, without `columns` when the project names no file |
//! | `compute` | `{"size", "idle_stop_seconds"}`, without the second when it is not set |
//! | `job` | the platform's job definition: `tasks` with `statements` or `file`, `triggers` and `compute` |
//! | `saved_query`, `dashboard`, `alert` | the platform's document, as the project writes it |

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::manifest::{Document, Job, Project, Resource, Target, Task, TaskRun, Trigger};
use crate::{Address, Kind, ProjectError};

/// The zone of a `cron` without `tz`.
const UTC: &str = "UTC";

/// Replaces every `${name}` in `text`; the name of a parameter without a value as the error.
pub(crate) fn fill(text: &str, params: &BTreeMap<&str, &str>) -> Result<String, String> {
    let mut filled = String::new();
    let mut rest = text;
    while let Some((before, (name, after))) = rest
        .split_once("${")
        .and_then(|(before, tail)| Some((before, tail.split_once('}')?)))
    {
        filled.push_str(before);
        filled.push_str(params.get(name).ok_or(name)?);
        rest = after;
    }
    filled.push_str(rest);
    Ok(filled)
}

/// The resources of `project` for `target`. `files` holds the files of the bundle by name, `suffix` the caller's
/// own for a target with `isolate: per-user`.
pub(crate) fn resolve(
    project: &Project,
    target: &Target,
    params: &BTreeMap<&str, &str>,
    suffix: Option<&str>,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<Value>, ProjectError> {
    let mut names = Names {
        params,
        suffix,
        declared: BTreeSet::new(),
    };
    for address in project.resources.keys() {
        let name = names.fill(address, address.name())?;
        names.declared.insert((address.kind(), name));
    }
    let mut seen = BTreeSet::new();
    let mut resources = Vec::new();
    for (address, declared) in &project.resources {
        let resource = target.patched.get(address).unwrap_or(declared);
        let name = format!("{}/{}", address.kind(), names.of(address)?);
        if !seen.insert(name.clone()) {
            return Err(ProjectError::Usage(format!(
                "two resources are `{name}` once the parameters are filled in"
            )));
        }
        let spec = match resource {
            Resource::Schema | Resource::Secret => json!({}),
            Resource::Table { protect, columns } => {
                let mut spec = json!({"protect": protect});
                if let Some(file) = columns {
                    let columns = crate::read::columns(file, text(files, file)?)?;
                    spec["columns"] = columns
                        .into_iter()
                        .map(|(name, kind)| json!({"name": name, "type": kind}))
                        .collect();
                }
                spec
            }
            Resource::Compute { size, idle_stop } => {
                let mut spec = json!({"size": names.fill(address, size)?});
                if let Some(time) = idle_stop {
                    spec["idle_stop_seconds"] = seconds(time).into();
                }
                spec
            }
            Resource::Job(job) => names.job(address, job, files)?,
            Resource::Document(document) => names.document(address, document)?,
        };
        resources.push(json!({"address": name, "spec": spec}));
    }
    Ok(resources)
}

/// What a name becomes on the target.
struct Names<'a> {
    params: &'a BTreeMap<&'a str, &'a str>,
    suffix: Option<&'a str>,
    /// The declared resources, filled in and without the suffix.
    declared: BTreeSet<(Kind, String)>,
}

impl Names<'_> {
    fn fill(&self, address: &Address, text: &str) -> Result<String, ProjectError> {
        fill(text, self.params).map_err(|name| {
            ProjectError::Usage(format!("{address}: parameter `{name}` has no value"))
        })
    }

    /// `name`, or the caller's own `name_suffix`.
    fn own(&self, name: &str) -> String {
        match self.suffix {
            Some(suffix) => format!("{name}_{suffix}"),
            None => name.to_owned(),
        }
    }

    fn declares(&self, kind: Kind, name: &str) -> bool {
        self.declared.contains(&(kind, name.to_owned()))
    }

    /// What a resource calls another one: the caller's own when the project declares it, else the name as it is.
    fn reference(&self, kind: Kind, name: &str) -> String {
        if self.declares(kind, name) {
            self.own(name)
        } else {
            name.to_owned()
        }
    }

    /// Refuses SQL that names a declared schema where the caller has their own; `why` ends the sentence.
    fn check_sql<'s>(
        &self,
        address: &Address,
        sql: impl Iterator<Item = &'s str> + Clone,
        why: &str,
    ) -> Result<(), String> {
        if self.suffix.is_none() {
            return Ok(());
        }
        let shared = self
            .declared
            .iter()
            .find(|(kind, name)| *kind == Kind::Schema && sql.clone().any(|sql| names(sql, name)));
        match shared {
            None => Ok(()),
            Some((_, schema)) => Err(format!(
                "{address} would use `{schema}`, which is not your own: with `isolate: per-user` the schema is \
                 `{}`, and {why} cannot name it in this version",
                self.own(schema)
            )),
        }
    }

    /// The document of a saved query, dashboard or alert. What it names gets the name it has on the target.
    fn document(&self, address: &Address, document: &Document) -> Result<Value, ProjectError> {
        let mut spec = crate::document::value(&document.0, &|text| self.fill(address, text))?;
        let mut rename = |pointer: &str, kind| {
            if let Some(Value::String(name)) = spec.pointer_mut(pointer) {
                *name = self.reference(kind, name);
            }
        };
        rename("/compute", Kind::Compute);
        rename("/saved_query", Kind::SavedQuery);
        rename("/panel/dashboard", Kind::Dashboard);
        for variable in items(&mut spec, "variables") {
            if let Some(Value::String(name)) = variable.pointer_mut("/kind/saved_query") {
                *name = self.reference(Kind::SavedQuery, name);
            }
        }
        for panel in items(&mut spec, "panels") {
            if panel.pointer("/source/type") != Some(&json!("saved_query")) {
                continue;
            }
            if let Some(Value::String(name)) = panel.pointer_mut("/source/name") {
                *name = self.reference(Kind::SavedQuery, name);
            }
        }
        let own = spec.get("sql").into_iter();
        let panels = spec.get("panels").and_then(Value::as_array);
        let panels = panels
            .into_iter()
            .flatten()
            .filter_map(|panel| panel.pointer("/source/sql"));
        self.check_sql(
            address,
            own.chain(panels).filter_map(Value::as_str),
            "its SQL",
        )
        .map_err(ProjectError::Usage)?;
        Ok(spec)
    }

    /// A table gets the suffix in its schema. One in a schema that is not declared stays as it is; the platform
    /// refuses it in a per-person target.
    fn of(&self, address: &Address) -> Result<String, ProjectError> {
        let name = self.fill(address, address.name())?;
        if address.kind() != Kind::Table {
            return Ok(self.own(&name));
        }
        Ok(match name.rsplit_once('.') {
            Some((schema, table)) if self.declares(Kind::Schema, schema) => {
                format!("{}.{table}", self.own(schema))
            }
            _ => name,
        })
    }

    fn job(
        &self,
        address: &Address,
        job: &Job,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Value, ProjectError> {
        let compute = self.fill(address, &job.compute)?;
        let compute = self.reference(Kind::Compute, &compute);
        let triggers = match &job.trigger {
            None => json!([]),
            Some(Trigger::Cron { expr, tz }) => json!([{
                "kind": "cron",
                "expression": self.fill(address, expr)?,
                "time_zone": self.fill(address, tz.as_deref().unwrap_or(UTC))?,
            }]),
        };
        // `Project::parse` refused a job whose tasks wait for each other.
        let order = job.order().unwrap_or_default();
        let tasks = order
            .into_iter()
            .filter_map(|key| Some((key, job.tasks.get(key)?)))
            .map(|(key, task)| self.task(address, key, task, job.retries, files))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"compute": format!("shared:{compute}"), "triggers": triggers, "tasks": tasks}))
    }

    fn task(
        &self,
        address: &Address,
        key: &str,
        task: &Task,
        retries: u32,
        files: &BTreeMap<String, Vec<u8>>,
    ) -> Result<Value, ProjectError> {
        let (kind, field, value) = match &task.run {
            TaskRun::Python(file) => ("python", "file", json!(file)),
            TaskRun::Sql(file) => {
                let invalid = |message: String| ProjectError::Invalid {
                    path: file.clone(),
                    message,
                };
                let statements =
                    crate::sql::split(text(files, file)?).map_err(|why| invalid(why.to_owned()))?;
                if statements.is_empty() {
                    return Err(invalid("has no statement".to_owned()));
                }
                self.check_sql(address, statements.iter().map(String::as_str), "a SQL file")
                    .map_err(invalid)?;
                ("sql", "statements", json!(statements))
            }
        };
        let mut doc = json!({"key": key, "kind": kind, "after": task.after, "retries": retries});
        doc[field] = value;
        Ok(doc)
    }
}

/// The entries of the list `key` of `doc`; none when it is something else, which the platform refuses.
fn items<'a>(doc: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> + use<'a> {
    let list = doc.get_mut(key).and_then(Value::as_array_mut);
    list.into_iter().flatten()
}

/// Whether `sql` holds the name `schema`, in any case, with or without backticks and with any space around a dot.
fn names(sql: &str, schema: &str) -> bool {
    let plain = |text: &str| {
        let text = text.replace('`', "").to_lowercase();
        text.split('.').map(str::trim).collect::<Vec<_>>().join(".")
    };
    let (sql, schema) = (plain(sql), plain(schema));
    let part = |c: char| c.is_alphanumeric() || c == '_';
    sql.match_indices(&schema).any(|(at, found)| {
        let before = sql.get(..at).and_then(|s| s.chars().next_back());
        let after = sql.get(at + found.len()..).and_then(|s| s.chars().next());
        !before.is_some_and(|c| part(c) || c == '.') && !after.is_some_and(part)
    })
}

fn text<'a>(files: &'a BTreeMap<String, Vec<u8>>, file: &str) -> Result<&'a str, ProjectError> {
    let invalid = |message: &str| ProjectError::Invalid {
        path: file.to_owned(),
        message: message.to_owned(),
    };
    let bytes = files
        .get(file)
        .ok_or_else(|| invalid("is not in the bundle"))?;
    std::str::from_utf8(bytes).map_err(|_| invalid("is not UTF-8 text"))
}

/// `20m` in seconds; the reader took only a whole number with `s`, `m` or `h`.
fn seconds(time: &str) -> u64 {
    let unit = match time.as_bytes().last() {
        Some(b'h') => 3600,
        Some(b'm') => 60,
        _ => 1,
    };
    let count: u32 = time
        .trim_end_matches(['s', 'm', 'h'])
        .parse()
        .unwrap_or_default();
    u64::from(count) * unit
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::{Value, json};

    use super::{names, resolve};
    use crate::ProjectError;
    use crate::manifest::Project;

    const YAML: &str = "\
format: 1
project: p
params:
  env: { type: string, default: sales }
  size: { type: string, default: small }
targets:
  dev:
    platform: https://a
    workspace: w
    patch:
      job/j.trigger.cron: \"0 1 * * *\"
      job/j.retries: 5
      job/j.tasks.load.sql: other.sql
      compute/c.idle_stop: 2h
  prod: { platform: https://a, workspace: w }
resources:
  schema/workspace.${env}: {}
  table/workspace.${env}.t: { columns: t.yaml, protect: true }
  table/workspace.crm.u: {}
  compute/c: { size: \"${size}\" }
  secret/KEY: {}
  job/j:
    compute: c
    retries: 1
    tasks:
      a: { python: a.py, after: load }
      load: { sql: load.sql }
";

    fn resolved(
        target: &str,
        suffix: Option<&str>,
    ) -> Result<BTreeMap<String, Value>, ProjectError> {
        let project = Project::parse(YAML)?;
        let target = &project.targets[target];
        let params = BTreeMap::from([("env", "sales"), ("size", "large")]);
        let files = [
            ("t.yaml", "id: bigint\nname: string\n"),
            ("load.sql", "SELECT 1; SELECT ';'"),
            ("other.sql", "SELECT 1 FROM workspace.Sales.t"),
        ];
        let files = files.map(|(name, text)| (name.to_owned(), text.as_bytes().to_vec()));
        let all = resolve(&project, target, &params, suffix, &files.into())?;
        Ok(all
            .into_iter()
            .filter_map(|r| Some((r["address"].as_str()?.to_owned(), r["spec"].clone())))
            .collect())
    }

    #[test]
    fn resources_are_written_out() -> Result<(), ProjectError> {
        let all = resolved("prod", None)?;
        assert_eq!(all["schema/workspace.sales"], json!({}));
        assert_eq!(all["secret/KEY"], json!({}));
        assert_eq!(
            all["table/workspace.sales.t"],
            json!({"protect": true, "columns": [
                {"name": "id", "type": "bigint"},
                {"name": "name", "type": "string"},
            ]})
        );
        assert_eq!(all["table/workspace.crm.u"], json!({"protect": false}));
        assert_eq!(all["compute/c"], json!({"size": "large"}));
        assert_eq!(
            all["job/j"],
            json!({"compute": "shared:c", "triggers": [], "tasks": [
                {"key": "load", "kind": "sql", "after": [], "retries": 1,
                 "statements": ["SELECT 1", "SELECT ';'"]},
                {"key": "a", "kind": "python", "after": ["load"], "retries": 1, "file": "a.py"},
            ]})
        );
        Ok(())
    }

    #[test]
    fn a_targets_patches_reach_its_resources_only() -> Result<(), ProjectError> {
        let all = resolved("dev", None)?;
        let job = &all["job/j"];
        assert_eq!(
            job["triggers"],
            json!([{"kind": "cron", "expression": "0 1 * * *", "time_zone": "UTC"}])
        );
        assert_eq!(job["tasks"][0]["retries"], 5);
        assert_eq!(
            job["tasks"][0]["statements"],
            json!(["SELECT 1 FROM workspace.Sales.t"])
        );
        assert_eq!(
            all["compute/c"],
            json!({"size": "large", "idle_stop_seconds": 7200})
        );
        // The file only a patch names is part of the bundle.
        let project = Project::parse(YAML)?;
        assert!(project.files().iter().any(|(_, file)| *file == "other.sql"));
        Ok(())
    }

    #[test]
    fn a_per_person_target_has_its_own_names() -> Result<(), ProjectError> {
        let all = resolved("prod", Some("ana"))?;
        let names: Vec<_> = all.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "compute/c_ana",
                "job/j_ana",
                "schema/workspace.sales_ana",
                "secret/KEY_ana",
                "table/workspace.crm.u",
                "table/workspace.sales_ana.t",
            ]
        );
        assert_eq!(all["job/j_ana"]["compute"], "shared:c_ana");

        // SQL that names the shared schema would write into everyone's.
        let refused = resolved("dev", Some("ana")).err().map(|e| e.to_string());
        let refused = refused.unwrap_or_default();
        assert!(
            refused.starts_with("other.sql: job/j would use"),
            "{refused}"
        );
        Ok(())
    }

    const DOCUMENTS: &str = "\
format: 1
project: p
params:
  every: { type: integer, default: 5 }
targets:
  prod: { platform: https://a, workspace: w }
resources:
  schema/workspace.sales: {}
  compute/c: { size: small }
  saved_query/late:
    version: 1
    sql: SELECT * FROM workspace.crm.t
    compute: c
  dashboard/sales:
    compute: shared_one
    variables:
      - { name: day, kind: { type: query, saved_query: late } }
      - { name: shop, kind: { type: query, saved_query: theirs } }
      - { name: free, kind: { type: text } }
    panels:
      - { id: p1, source: { type: saved_query, name: late } }
      - { id: p2, source: { type: saved_query, name: theirs } }
      - { id: p3, source: { type: sql, sql: SELECT 1 } }
      - { id: p4, source: { type: none } }
  alert/late:
    title: \"${every}\"
    saved_query: late
    every_minutes: ${every}
    panel: { dashboard: sales, panel: p1 }
";

    fn documents(
        yaml: &str,
        suffix: Option<&str>,
    ) -> Result<BTreeMap<String, Value>, ProjectError> {
        let project = Project::parse(yaml)?;
        let params = BTreeMap::from([("every", "15")]);
        let target = &project.targets["prod"];
        let all = resolve(&project, target, &params, suffix, &BTreeMap::new())?;
        Ok(all
            .into_iter()
            .filter_map(|r| Some((r["address"].as_str()?.to_owned(), r["spec"].clone())))
            .collect())
    }

    #[test]
    fn a_document_is_sent_as_it_is_written() -> Result<(), ProjectError> {
        let all = documents(DOCUMENTS, None)?;
        assert_eq!(
            all["saved_query/late"],
            json!({"version": 1, "sql": "SELECT * FROM workspace.crm.t", "compute": "c"})
        );
        // Quoted, the parameter is text; unquoted it is the number it looks like.
        assert_eq!(
            all["alert/late"],
            json!({"title": "15", "saved_query": "late", "every_minutes": 15,
                   "panel": {"dashboard": "sales", "panel": "p1"}})
        );
        Ok(())
    }

    #[test]
    fn a_per_person_document_names_the_persons_own_objects() -> Result<(), ProjectError> {
        let all = documents(DOCUMENTS, Some("ana"))?;
        assert_eq!(all["saved_query/late_ana"]["compute"], "c_ana");
        let dashboard = &all["dashboard/sales_ana"];
        // What the project does not declare is the workspace's and keeps its name.
        assert_eq!(dashboard["compute"], "shared_one");
        assert_eq!(dashboard["variables"][0]["kind"]["saved_query"], "late_ana");
        assert_eq!(dashboard["variables"][1]["kind"]["saved_query"], "theirs");
        assert_eq!(dashboard["panels"][0]["source"]["name"], "late_ana");
        assert_eq!(dashboard["panels"][1]["source"]["name"], "theirs");
        let alert = &all["alert/late_ana"];
        assert_eq!(alert["saved_query"], "late_ana");
        assert_eq!(
            alert["panel"],
            json!({"dashboard": "sales_ana", "panel": "p1"})
        );
        Ok(())
    }

    #[test]
    fn a_per_person_document_cannot_read_the_shared_schema() -> Result<(), ProjectError> {
        for (from, to, address) in [
            ("workspace.crm.t", "workspace.Sales.t", "saved_query/late"),
            (
                "sql: SELECT 1 }",
                "sql: SELECT 1 FROM workspace.sales.t }",
                "dashboard/sales",
            ),
        ] {
            let yaml = DOCUMENTS.replace(from, to);
            documents(&yaml, None)?;
            let refused = documents(&yaml, Some("ana")).err().map(|e| e.to_string());
            let refused = refused.unwrap_or_default();
            let start = format!("{address} would use `workspace.sales`");
            assert!(refused.contains(&start), "{refused}");
            assert!(refused.contains("its SQL cannot name it"), "{refused}");
        }
        Ok(())
    }

    #[test]
    fn a_schema_is_found_by_its_whole_name() {
        for (sql, found) in [
            ("SELECT * FROM `workspace`.`Sales`.t", true),
            ("USE workspace.sales", true),
            ("SELECT * FROM workspace.sales2.t", false),
            ("SELECT * FROM my_workspace.sales.t", false),
            ("SELECT * FROM workspace . sales.t", true),
            ("SELECT * FROM `workspace`\n  .`sales` .t", true),
        ] {
            assert_eq!(names(sql, "workspace.sales"), found, "{sql}");
        }
    }
}
