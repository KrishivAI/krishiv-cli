// SPDX-License-Identifier: Apache-2.0
//! A target's platform, and `krishiv plan`: the bundle goes up, the platform's plan comes back and is printed.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use krishiv_client::session::{Answer, Body, Error, Session, printable};
use serde_json::Value;

use crate::api::PlanRequest;
use crate::commands::PlanArgs;
use crate::manifest::{Isolation, Project, Target};
use crate::plan::{Action, Change, Drift, IdentityChange, Plan, Version};
use crate::{ProjectError, api, bundle, resolve};

/// How often one plan may upload its bundle: the platform makes room by removing bundles that no plan uses.
const UPLOADS: usize = 3;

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

/// Uploads the project's bundle and has the platform plan its resources: the connection, the platform's answer
/// and the plan in it.
pub(crate) fn make_plan(
    root: &Path,
    project: &Project,
    name: &str,
    target: &Target,
    params: &[String],
    connect: &mut Connect<'_>,
) -> Result<(Box<dyn Platform>, Value, Plan), ProjectError> {
    let params = values(project, target, params)?;
    let bundle = bundle::pack(root, project)?;
    let resolved =
        |suffix: Option<&str>| resolve::resolve(project, target, &params, suffix, &bundle.files);

    let (mut platform, resources) = match target.isolate {
        // What is wrong in the project is said before anything is sent.
        Isolation::None => {
            let resources = resolved(None)?;
            (connect(&target.platform)?, resources)
        }
        Isolation::PerUser => {
            let mut platform = connect(&target.platform)?;
            let suffix = own_suffix(platform.as_mut(), &target.workspace)?;
            (platform, resolved(Some(&suffix))?)
        }
    };
    let owned = |(name, value): (&&str, &&str)| ((*name).to_owned(), (*value).to_owned());
    let request = PlanRequest::Project {
        bundle: bundle.version.clone(),
        params: params.iter().map(owned).collect(),
        resources,
        run_as: target.run_as.clone(),
        isolate: target.isolate,
    };
    let upload = api::bundle_path(&target.workspace, &project.name, &bundle.version);
    let target_path = api::target_path(&target.workspace, &project.name, name);
    let mut uploads = 0;
    let (answer, plan) = loop {
        uploads += 1;
        platform
            .send(
                "PUT",
                &upload,
                Body::Bytes("application/x-tar", &bundle.tar),
            )?
            .ok()?;
        match request_plan(platform.as_mut(), &target_path, name, &request) {
            Err(ProjectError::Platform(e))
                if uploads < UPLOADS && e.class() == Some(api::BUNDLE_GONE) => {}
            result => break result?,
        }
    };
    if plan.version != bundle.version {
        return Err(ProjectError::Failed(format!(
            "the platform's plan is of version {}, not of {}",
            plan.version.short(),
            bundle.version.short()
        )));
    }
    Ok((platform, answer, plan))
}

/// Asks for a plan for the target `name`: the platform's answer and the plan in it.
pub(crate) fn request_plan(
    platform: &mut dyn Platform,
    target_path: &str,
    name: &str,
    request: &PlanRequest,
) -> Result<(Value, Plan), ProjectError> {
    let path = format!("{target_path}/deployments:plan");
    let answer = platform
        .send("POST", &path, Body::Json(&request.to_json()))?
        .json()?;
    let plan = read_plan(&answer)
        .map_err(|why| ProjectError::Failed(format!("the platform's plan: {why}")))?;
    if plan.target != name {
        return Err(ProjectError::Failed(format!(
            "the platform's plan is for `{}`, not for `{name}`",
            plan.target
        )));
    }
    Ok((answer, plan))
}

/// What the caller's own names end in, as the platform made it.
fn own_suffix(platform: &mut dyn Platform, workspace: &str) -> Result<String, ProjectError> {
    let path = api::suffix_path(workspace);
    let answer = platform.send("POST", &path, Body::Empty)?.json()?;
    text(&answer, "suffix")
        .ok()
        // It becomes part of every name. Without `_` it is always what follows the last one.
        .filter(|suffix| {
            suffix.len() <= 16
                && suffix.starts_with(|c: char| c.is_ascii_lowercase())
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        .ok_or_else(|| ProjectError::Failed(format!("the platform's suffix: {}", bad("suffix"))))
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

/// Every parameter's value: from `--param`, else the target's, else the default.
fn values<'a>(
    project: &'a Project,
    target: &'a Target,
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
    for (name, param) in &project.params {
        if values.contains_key(name.as_str()) {
            continue;
        }
        let value = target.params.get(name).or(param.default.as_ref());
        let value = value.ok_or_else(|| {
            ProjectError::Usage(format!(
                "parameter `{name}` has no value; use `--param {name}=<VALUE>`, or set it in the target"
            ))
        })?;
        values.insert(name, value);
    }
    Ok(values)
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
            note: optional(item, "note")?,
        })
    });
    let drift = list(doc, "drift")?.iter().map(|item| {
        Ok(Drift {
            address: address(item)?,
            field: optional(item, "field")?,
            kept: flag(item, "kept")?.unwrap_or(false),
            reason: optional(item, "reason")?,
        })
    });
    let identities = list(doc, "identities")?.iter().map(|item| {
        Ok(IdentityChange {
            address: address(item)?,
            from: text(item, "from")?,
            to: text(item, "to")?,
        })
    });
    // Plain addresses, not objects.
    let kept = list(doc, "kept")?.iter().map(|item| {
        let text = item.as_str().ok_or_else(|| bad("kept"))?;
        printable(text)
            .parse()
            .map_err(|e: ProjectError| e.to_string())
    });
    let plan = Plan {
        id: text(doc, "id")?,
        target: text(doc, "target")?,
        // Absent is not null: the platform has to say that a deploy is the first.
        base: match doc.get("base") {
            Some(Value::Null) => None,
            _ => Some(version(doc, "base")?),
        },
        base_deployment: optional(doc, "base_deployment")?,
        version: version(doc, "version")?,
        rollback_to: optional(doc, "rollback_to")?,
        changes: changes.collect::<Result<_, String>>()?,
        drift: drift.collect::<Result<_, String>>()?,
        identities: identities.collect::<Result<_, String>>()?,
        kept: kept.collect::<Result<_, String>>()?,
        unchanged: flag(doc, "unchanged")?.ok_or_else(|| bad("unchanged"))?,
    };
    if plan.base.is_some() != plan.base_deployment.is_some() {
        return Err(bad("base_deployment"));
    }
    // Such a plan is never sent, so a change in it would be dropped without a word.
    if plan.unchanged && !(plan.is_empty() && plan.base.is_some()) {
        return Err(bad("unchanged"));
    }
    Ok(plan)
}

/// The text under `key`; `None` when it is absent or null.
pub(crate) fn optional(doc: &Value, key: &str) -> Result<Option<String>, String> {
    match doc.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text(doc, key).map(Some),
    }
}

fn flag(doc: &Value, key: &str) -> Result<Option<bool>, String> {
    match doc.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or_else(|| bad(key)),
    }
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
    let (what, back) = match &plan.rollback_to {
        None => ("Plan for", String::new()),
        Some(id) => ("Rollback of", format!(", as in deployment {id}")),
    };
    let mut lines = vec![format!(
        "{what} `{}` (workspace `{}` on {}): {versions}{back}",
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
        let note = change.note.as_ref().map(|note| format!(" ({note})"));
        lines.push(format!(
            "  {action} {}{fields}{}",
            change.address,
            note.unwrap_or_default()
        ));
    }
    for drift in &plan.drift {
        let reason = drift.reason.as_deref().unwrap_or("no reason recorded");
        let address = &drift.address;
        lines.push(match (&drift.field, drift.kept) {
            (Some(field), false) => {
                format!(
                    "  ! put back {address}: {field} was changed outside the project ({reason})"
                )
            }
            (Some(field), true) => {
                format!("  ! leave {address}: {field} was changed outside the project ({reason})")
            }
            (None, _) => format!("  ! {address} was removed outside the project ({reason})"),
        });
    }
    for job in &plan.identities {
        lines.push(format!(
            "  > {} will run as {}, not as {}",
            job.address, job.to, job.from
        ));
    }
    for address in &plan.kept {
        lines.push(format!(
            "  = keep {address}: not in that version; it stays, as a rollback deletes no data"
        ));
    }
    let count = |action| plan.changes.iter().filter(|c| c.action == action).count();
    if plan.unchanged {
        lines.push("Nothing to change.".to_owned());
    } else if plan.is_empty() {
        lines.push(
            "No resource changes. A deploy records the version and who deployed it.".to_owned(),
        );
    } else {
        lines.push(format!(
            "{} to create, {} to update, {} to delete, {} unchanged, {} to put back.",
            count(Action::Create),
            count(Action::Update),
            count(Action::Delete),
            count(Action::Keep),
            plan.drift
                .iter()
                .filter(|d| d.field.is_some() && !d.kept)
                .count()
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
