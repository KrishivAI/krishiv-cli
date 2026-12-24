// SPDX-License-Identifier: Apache-2.0
//! `krishiv export` and `krishiv import`: an object made in the console, as code.

use std::io::Write;
use std::path::Path;

use krishiv_client::session::Body;
use serde_json::{Map, Value, json};

use crate::commands::{ExportArgs, ImportArgs};
use crate::manifest::{Isolation, Project, Target};
use crate::remote::{Connect, find_target, text};
use crate::yaml;
use crate::{Address, PROJECT_FILE, ProjectError, document};

/// The longest name the platform gives an object.
const MAX_NAME: usize = 64;

/// Prints the object as `krishiv.yaml` declares it.
pub(crate) fn export(
    args: &ExportArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> Result<(), ProjectError> {
    let project = Project::open(root)?;
    let (_, target) = find_target(&project, args.target.as_deref())?;
    let address = args.address.parse()?;
    let spec = fetch(&address, target, connect)?;
    let shown = if args.json {
        json!({"address": address.to_string(), "spec": spec}).to_string()
    } else {
        let lines = indented(&declaration(&address, &spec)?, 2, "\n");
        format!("resources:\n{}", lines.trim_end())
    };
    writeln!(out, "{shown}").map_err(|source| ProjectError::Io {
        path: "the output".to_owned(),
        source,
    })
}

/// Adds the object to the project's `krishiv.yaml`.
pub(crate) fn import(
    args: &ImportArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> Result<(), ProjectError> {
    let project = Project::open(root)?;
    let (name, target) = find_target(&project, args.target.as_deref())?;
    let address: Address = args.address.parse()?;
    if target.isolate == Isolation::PerUser {
        return Err(ProjectError::Usage(format!(
            "target `{name}` has `isolate: per-user`, where names end in their owner's; import from a target that \
             everyone shares"
        )));
    }
    if project.resources.contains_key(&address) {
        return Err(ProjectError::Usage(format!(
            "{address} is already in {PROJECT_FILE}"
        )));
    }
    let spec = fetch(&address, target, connect)?;
    let path = root.join(PROJECT_FILE);
    let io = |source| ProjectError::Io {
        path: path.display().to_string(),
        source,
    };
    let before = std::fs::read_to_string(&path).map_err(io)?;
    let after = insert(&before, &declaration(&address, &spec)?)
        .filter(|after| adds_only(&before, after, &address, &spec) && Project::parse(after).is_ok())
        .ok_or_else(|| {
            ProjectError::Usage(format!(
                "{address} cannot be added to {PROJECT_FILE} as the file is laid out; add what `krishiv export \
                 {address}` prints by hand"
            ))
        })?;
    std::fs::write(&path, after).map_err(io)?;
    // The file is written; a closed stdout does not undo that.
    let _ = writeln!(
        out,
        "Added {address} to {PROJECT_FILE}. The object itself is unchanged and not part of the project yet: this \
         version cannot take over an existing object, so a deploy to `{name}` refuses it while it exists there."
    );
    Ok(())
}

/// The object's fields, as the target's platform exports them.
fn fetch(
    address: &Address,
    target: &Target,
    connect: &mut Connect<'_>,
) -> Result<Value, ProjectError> {
    let unsupported = || {
        ProjectError::Usage(format!(
            "{address}: only a `saved_query`, a `dashboard` and an `alert` can be exported in this version"
        ))
    };
    let list = crate::api::object_list_path(&target.workspace, address).ok_or_else(unsupported)?;
    // The name becomes part of the list's query.
    let name = address.name();
    let fits = name.len() <= MAX_NAME
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !fits {
        return Err(ProjectError::Address {
            address: address.to_string(),
            reason: format!(
                "the name is up to {MAX_NAME} lower-case letters, digits and `_`, a letter first"
            ),
        });
    }
    let mut platform = connect(&target.platform)?;
    let failed = |why: &str| ProjectError::Failed(format!("the platform's export: {why}"));
    let found = platform.send("GET", &list, Body::Empty)?.json()?;
    let id = id_of(&found, name)
        .map_err(|why| failed(&why))?
        .ok_or_else(|| {
            ProjectError::Failed(format!(
                "there is no {address} you can read in workspace `{}`",
                target.workspace
            ))
        })?;
    let path = crate::api::export_path(&target.workspace, address, &id).ok_or_else(unsupported)?;
    let answer = platform.send("GET", &path, Body::Empty)?.json()?;
    let got = text(&answer, "address").map_err(|why| failed(&why))?;
    if got != address.to_string() {
        return Err(failed(&format!("it is of `{got}`, not of `{address}`")));
    }
    answer
        .get("spec")
        .filter(|spec| spec.is_object())
        .cloned()
        .ok_or_else(|| failed("it has no `spec`"))
}

/// The id of the object called `name` on a page of its list.
fn id_of(page: &Value, name: &str) -> Result<Option<String>, String> {
    let Some(item) = crate::remote::list(page, "items")?
        .iter()
        .find(|item| item.get("name").and_then(Value::as_str) == Some(name))
    else {
        return Ok(None);
    };
    let id = text(item, "id")?;
    // The id becomes part of the path.
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("an object's id is not one a path can hold".to_owned());
    }
    Ok(Some(id.to_owned()))
}

fn declaration(address: &Address, spec: &Value) -> Result<Vec<String>, ProjectError> {
    document::write(&address.to_string(), spec)
        .map_err(|why| ProjectError::Failed(format!("{address}: {why}")))
}

/// `lines` as text, `indent` spaces in; a blank line stays empty.
fn indented(lines: &[String], indent: usize, end: &str) -> String {
    let mut text = String::new();
    for line in lines {
        if !line.is_empty() {
            text.push_str(&" ".repeat(indent));
            text.push_str(line);
        }
        text.push_str(end);
    }
    text
}

/// `file` with `lines` as its last resource; `None` when the place is not clear.
fn insert(file: &str, lines: &[String]) -> Option<String> {
    let root = yaml::parse(file).ok()?;
    let old: Vec<&str> = file.split_inclusive('\n').collect();
    let end = if file.contains("\r\n") { "\r\n" } else { "\n" };
    let yaml::Value::Map(top) = &root.value else {
        return None;
    };
    let resources = top.iter().position(|entry| entry.key == "resources");
    let (at, indent, header) = match resources {
        None => (old.len(), 2, true),
        Some(at) => {
            let resources = top.get(at)?;
            let (first, indent) = match &resources.value.value {
                yaml::Value::Map(entries) if !entries.is_empty() => {
                    let first = entries.first()?.line;
                    let line = old.get(first.checked_sub(1)?)?;
                    (first, line.len() - line.trim_start_matches(' ').len())
                }
                yaml::Value::Null => (resources.line, 2),
                // `resources: {}`, as `krishiv init empty` writes it.
                yaml::Value::Map(_) => {
                    let line = resources.line.checked_sub(1)?;
                    let after = old.get(line)?.strip_prefix("resources:")?;
                    let after = after.trim_start_matches(' ').strip_prefix("{}")?;
                    let before = old.get(..line)?.concat();
                    let rest = old.get(line + 1..)?.concat();
                    return insert(&format!("{before}resources:{after}{rest}"), lines);
                }
                _ => return None,
            };
            let next = top.get(at + 1).map_or(old.len(), |entry| entry.line - 1);
            // Blank lines and comments before the next part belong to that part.
            let belongs = |line: &str| line.trim().is_empty() || line.starts_with('#');
            let mut place = next;
            while place > first && old.get(place - 1).is_some_and(|line| belongs(line)) {
                place -= 1;
            }
            (place, indent, false)
        }
    };
    let mut text: String = old.get(..at)?.concat();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push_str(end);
    }
    if header {
        text.push_str("resources:");
        text.push_str(end);
    }
    text.push_str(&indented(lines, indent, end));
    text.extend(old.get(at..)?.iter().copied());
    Some(text)
}

/// Whether `after` is a project that declares what `before` does, `address` with `spec` and nothing else.
fn adds_only(before: &str, after: &str, address: &Address, spec: &Value) -> bool {
    let read = |text: &str| {
        let node = yaml::parse(text).ok()?;
        let doc = document::value(&node, &|text| Ok(text.to_owned())).ok()?;
        match doc {
            Value::Object(fields) => Some(fields),
            _ => None,
        }
    };
    let (Some(mut before), Some(mut after)) = (read(before), read(after)) else {
        return false;
    };
    let resources = before.remove("resources").unwrap_or_default();
    let mut expected = match resources {
        Value::Object(fields) => fields,
        Value::Null => Map::new(),
        _ => return false,
    };
    expected.insert(address.to_string(), spec.clone());
    after.remove("resources") == Some(expected.into()) && before == after
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{adds_only, declaration, insert};
    use crate::Address;

    /// `file` with an alert added, if that can be done.
    fn added(file: &str) -> Option<String> {
        let address: Address = "alert/late".parse().unwrap_or_else(|e| unreachable!("{e}"));
        let spec = json!({"version": 1, "title": "Late\n\norders"});
        let lines = declaration(&address, &spec).unwrap_or_else(|e| unreachable!("{e}"));
        insert(file, &lines).filter(|after| adds_only(file, after, &address, &spec))
    }

    const ALERT: &str =
        "  alert/late:\n    version: 1\n    title: |-\n      Late\n\n      orders\n";

    #[test]
    fn the_object_becomes_the_last_resource() {
        for (before, after) in [
            ("project: a\n", "resources:\n"),
            ("project: a\nresources:\n", ""),
            (
                "project: a\nresources:\n  schema/b:\n    comment: x # why\n",
                "",
            ),
        ] {
            let expected = format!("{before}{after}{ALERT}");
            assert_eq!(added(before).as_deref(), Some(expected.as_str()));
        }
        assert_eq!(
            added("project: a").as_deref(),
            Some(format!("project: a\nresources:\n{ALERT}").as_str())
        );
        // What `krishiv init empty` writes.
        assert_eq!(
            added("# Owned.\nresources: {} # none\ntargets: {}\n"),
            Some(format!(
                "# Owned.\nresources: # none\n{ALERT}targets: {{}}\n"
            ))
        );
    }

    #[test]
    fn the_next_part_keeps_its_comment() {
        let head = "resources:\n  schema/b:\n    comment: x\n  # of b\n";
        let tail = "\n# Where it runs.\ntargets:\n  dev: {}\n";
        assert_eq!(
            added(&format!("{head}{tail}")),
            Some(format!("{head}{ALERT}{tail}"))
        );
    }

    #[test]
    fn the_files_own_indentation_and_line_ends_are_kept() {
        let before = "resources:\r\n    schema/b:\r\n        comment: x\r\n";
        let alert: String = ALERT
            .lines()
            .map(|line| match line {
                "" => "\r\n".to_owned(),
                line => format!("  {line}\r\n"),
            })
            .collect();
        assert_eq!(added(before), Some(format!("{before}{alert}")));
    }

    #[test]
    fn a_file_where_the_place_is_not_clear_is_left_alone() {
        for file in [
            "resources: {schema/b: {comment: x}}\n",
            "resources: ~\n",
            "{project: a}\n",
            "resources:\n  alert/late:\n    version: 2\n",
            "resources:\n  schema/b:\n    comment: x\n...\n",
            "- a\n",
        ] {
            assert_eq!(added(file), None, "{file}");
        }
    }
}
