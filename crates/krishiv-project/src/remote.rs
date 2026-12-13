// SPDX-License-Identifier: Apache-2.0
//! A target's platform, and `krishiv plan`: the bundle goes up, the platform's plan comes back and is printed.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use krishiv_client::session::{Answer, Body, Error, Session, printable};
use serde_json::{Value, json};

use crate::commands::PlanArgs;
use crate::manifest::{Project, Target};
use crate::plan::{Action, Change, Drift, Plan, Version};
use crate::{ProjectError, api, bundle};

/// A target's platform, as whoever is signed in there.
pub trait Platform {
    /// Sends `method path` (from the API root) and gives the platform's answer, errors included.
    ///
    /// # Errors
    ///
    /// The platform could not be reached or refused the sign-in.
    fn send(&mut self, method: &str, path: &str, body: Body<'_>) -> Result<Answer, Error>;
}

impl Platform for Session {
    fn send(&mut self, method: &str, path: &str, body: Body<'_>) -> Result<Answer, Error> {
        Session::send(self, method, path, body)
    }
}

/// Gives the platform at an address.
pub type Connect<'a> = dyn FnMut(&str) -> Result<Box<dyn Platform>, Error> + 'a;

/// What `krishiv deploy` and `krishiv rollback` work with.
pub struct Console<'a> {
    /// Gives the platform at an address.
    pub connect: &'a mut Connect<'a>,
    /// Asks a yes-or-no question; `None` when there is no terminal to ask on.
    pub ask: Option<&'a mut dyn FnMut(&str) -> bool>,
    /// Waits before the next look at a deployment that is still applying.
    pub pause: &'a mut dyn FnMut(),
    /// Where the result goes.
    pub out: &'a mut dyn Write,
    /// Where an error goes.
    pub err: &'a mut dyn Write,
}

/// Makes a plan for the target and prints it on `out`.
pub(crate) fn plan(
    args: &PlanArgs,
    root: &Path,
    connect: &mut Connect<'_>,
    out: &mut dyn Write,
) -> Result<(), ProjectError> {
    let project = Project::open(root)?;
    let (name, target) = find_target(&project, args.target.as_deref())?;
    let (_, answer, plan) = make_plan(root, &project, name, target, &args.params, connect)?;
    if let Some(file) = &args.out {
        std::fs::write(file, format!("{answer:#}\n")).map_err(|source| ProjectError::Io {
            path: file.display().to_string(),
            source,
        })?;
    }
    // The plan is made; a closed stdout does not undo that.
    let _ = if args.json {
        writeln!(out, "{answer}")
    } else {
        let file = args.out.as_ref().map(|f| f.display().to_string());
        write!(out, "{}", describe(&plan, target, file.as_deref()))
    };
    Ok(())
}

/// Uploads the project's bundle and has the platform plan it: the connection, the platform's answer and the plan
/// in it.
pub(crate) fn make_plan(
    root: &Path,
    project: &Project,
    name: &str,
    target: &Target,
    params: &[String],
    connect: &mut Connect<'_>,
) -> Result<(Box<dyn Platform>, Value, Plan), ProjectError> {
    let params = overrides(project, target, params)?;
    let bundle = bundle::pack(root, project)?;

    let mut platform = connect(&target.platform)?;
    let path = api::bundle_path(&target.workspace, &project.name, &bundle.version);
    platform
        .send("PUT", &path, Body::Bytes("application/x-tar", &bundle.tar))?
        .ok()?;
    let path = api::target_path(&target.workspace, &project.name, name) + "/deployments:plan";
    let request = json!({"bundle": bundle.version.as_str(), "params": params});
    let answer = platform.send("POST", &path, Body::Json(&request))?.json()?;
    let plan = read_plan(&answer)
        .map_err(|why| ProjectError::Failed(format!("the platform's plan: {why}")))?;
    if plan.target != name || plan.version != bundle.version {
        return Err(ProjectError::Failed(format!(
            "the platform's plan is of {} for `{}`, not of {} for `{name}`",
            plan.version.short(),
            plan.target,
            bundle.version.short()
        )));
    }
    Ok((platform, answer, plan))
}

/// The target `-t` names, else the default one.
pub(crate) fn find_target<'a>(
    project: &'a Project,
    name: Option<&str>,
) -> Result<(&'a str, &'a Target), ProjectError> {
    project.target(name).ok_or_else(|| match name {
        Some(name) => ProjectError::NoTarget(name.to_owned()),
        None => ProjectError::Usage(
            "no target in krishiv.yaml has `default: true`; name one with `-t <TARGET>`".to_owned(),
        ),
    })
}

/// The `--param` values by name, once every parameter is known to have a value.
fn overrides<'a>(
    project: &Project,
    target: &Target,
    given: &'a [String],
) -> Result<BTreeMap<&'a str, &'a str>, ProjectError> {
    let mut values = BTreeMap::new();
    for text in given {
        let usage = |why: String| ProjectError::Usage(format!("--param {text}: {why}"));
        let (name, value) = text
            .split_once('=')
            .ok_or_else(|| usage("expected NAME=VALUE".to_owned()))?;
        let param = project
            .params
            .get(name)
            .ok_or_else(|| usage(format!("no parameter `{name}` in krishiv.yaml")))?;
        if let Some(wanted) = param.kind.refuses(value) {
            return Err(usage(format!("the value must be {wanted}")));
        }
        if values.insert(name, value).is_some() {
            return Err(usage(format!("`{name}` is given twice")));
        }
    }
    let unset = project.params.iter().find(|(name, param)| {
        param.default.is_none()
            && !target.params.contains_key(*name)
            && !values.contains_key(name.as_str())
    });
    match unset {
        Some((name, _)) => Err(ProjectError::Usage(format!(
            "parameter `{name}` has no value; use `--param {name}=<VALUE>`, or set it in the target"
        ))),
        None => Ok(values),
    }
}

/// Reads the platform's plan. An action or a kind this version does not know is an error: printing the rest
/// would hide a change.
pub(crate) fn read_plan(doc: &Value) -> Result<Plan, String> {
    let changes = list(doc, "changes")?.iter().map(|item| {
        let fields = match item.get("fields") {
            None => Vec::new(),
            Some(fields) => fields
                .as_array()
                .and_then(|all| all.iter().map(|f| f.as_str().map(printable)).collect())
                .ok_or_else(|| bad("fields"))?,
        };
        Ok(Change {
            address: address(item)?,
            action: Action::parse(&text(item, "action")?).ok_or_else(|| bad("action"))?,
            fields,
        })
    });
    let drift = list(doc, "drift")?.iter().map(|item| {
        let reason = match item.get("reason") {
            None | Some(Value::Null) => None,
            Some(_) => Some(text(item, "reason")?),
        };
        Ok(Drift {
            address: address(item)?,
            field: text(item, "field")?,
            reason,
        })
    });
    Ok(Plan {
        id: text(doc, "id")?,
        target: text(doc, "target")?,
        // Absent is not null: the platform has to say that a deploy is the first.
        base: match doc.get("base") {
            Some(Value::Null) => None,
            _ => Some(version(doc, "base")?),
        },
        version: version(doc, "version")?,
        changes: changes.collect::<Result<_, String>>()?,
        drift: drift.collect::<Result<_, String>>()?,
    })
}

pub(crate) fn bad(key: &str) -> String {
    format!("there is no valid `{key}` in it")
}

pub(crate) fn text(doc: &Value, key: &str) -> Result<String, String> {
    doc.get(key)
        .and_then(Value::as_str)
        .map(printable)
        .ok_or_else(|| bad(key))
}

pub(crate) fn version(doc: &Value, key: &str) -> Result<Version, String> {
    Version::parse(&text(doc, key)?).ok_or_else(|| bad(key))
}

fn address(item: &Value) -> Result<crate::Address, String> {
    text(item, "address")?
        .parse()
        .map_err(|e: ProjectError| e.to_string())
}

pub(crate) fn list<'a>(doc: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
    doc.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| bad(key))
}

/// The plan as text. `file` is where `--out` wrote it.
pub(crate) fn describe(plan: &Plan, target: &Target, file: Option<&str>) -> String {
    let versions = match &plan.base {
        None => format!("first deploy, version {}", plan.version.short()),
        Some(base) => format!("version {} -> {}", base.short(), plan.version.short()),
    };
    let mut lines = vec![format!(
        "Plan for `{}` (workspace `{}` on {}): {versions}",
        plan.target, target.workspace, target.platform,
    )];
    for change in &plan.changes {
        let fields = if change.fields.is_empty() {
            String::new()
        } else {
            format!(": {}", change.fields.join(", "))
        };
        let action = match change.action {
            Action::Create => "+ create",
            Action::Update => "~ update",
            Action::Delete => "- delete",
            Action::Keep => continue,
        };
        lines.push(format!("  {action} {}{fields}", change.address));
    }
    for drift in &plan.drift {
        let reason = drift.reason.as_deref().unwrap_or("no reason recorded");
        lines.push(format!(
            "  ! put back {}: {} was changed outside the project ({reason})",
            drift.address, drift.field
        ));
    }
    let count = |action| plan.changes.iter().filter(|c| c.action == action).count();
    if plan.is_empty() {
        lines.push("Nothing to change.".to_owned());
    } else {
        lines.push(format!(
            "{} to create, {} to update, {} to delete, {} unchanged, {} to put back.",
            count(Action::Create),
            count(Action::Update),
            count(Action::Delete),
            count(Action::Keep),
            plan.drift.len()
        ));
    }
    if let Some(file) = file {
        lines.push(format!(
            "Plan written to {file}. To apply exactly this: krishiv deploy -t {} --plan {file}",
            plan.target
        ));
    }
    lines.join("\n") + "\n"
}
