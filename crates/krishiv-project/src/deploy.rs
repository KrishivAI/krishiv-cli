// SPDX-License-Identifier: Apache-2.0
//! `krishiv deploy` and `krishiv rollback`: show what would change, ask, send it, and wait until it is done.

use std::path::Path;

use krishiv_client::session::{Body, Error};
use serde_json::{Value, json};

use crate::api::{
    DeployRequest, Deployment, DeploymentState, PlanRequest, ResourceProgress, ResourceState,
};
use crate::commands::{DeployArgs, RollbackArgs};
use crate::manifest::Project;
use crate::plan::{Plan, Version};
use crate::remote::{
    Console, Platform, bad, describe, find_target, list, make_plan, optional, read_plan,
    request_plan, text, version,
};
use crate::{ExitCode, ProjectError, api};

/// How many reads of a deployment's state may fail in a row before the command gives up watching it.
const MISSED_READS: u32 = 10;

/// How many pages of deployments a short `--to` is looked for in.
const MAX_PAGES: usize = 1000;

/// Deploys to the target: the plan in `--plan`, else one made now.
pub(crate) fn deploy(
    args: &DeployArgs,
    root: &Path,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    can_confirm(args.yes, io)?;
    let project = Project::open(root)?;
    let (name, target) = find_target(&project, args.target.as_deref())?;
    let (mut platform, doc, plan) = if let Some(file) = &args.plan {
        let path = file.display().to_string();
        let saved = std::fs::read_to_string(file).map_err(|source| ProjectError::Io {
            path: path.clone(),
            source,
        })?;
        let invalid = |message| ProjectError::Invalid {
            path: path.clone(),
            message,
        };
        let doc: Value = serde_json::from_str(&saved)
            .map_err(|e| invalid(format!("not a plan of `krishiv plan --out`: {e}")))?;
        let plan = read_plan(&doc).map_err(invalid)?;
        if plan.target != name {
            return Err(ProjectError::Usage(format!(
                "the plan in {path} is for `{}`, not for `{name}`; use `-t {}`",
                plan.target, plan.target
            )));
        }
        ((io.connect)(&target.platform)?, doc, plan)
    } else {
        make_plan(root, &project, name, target, &args.params, io.connect)?
    };

    let base = api::target_path(&target.workspace, &project.name, name);
    if plan.unchanged && args.plan.is_some() {
        // A saved plan is as old as its file: "nothing to change" holds only while the target is still there.
        let (_, newest) = read_page(platform.as_mut(), &base, "")?;
        let there = newest.first().is_some_and(|d| {
            Some(&d.id) == plan.base_deployment.as_ref() && d.state == DeploymentState::Done
        });
        if !there {
            return Err(ProjectError::Moved(name.to_owned()));
        }
    }
    let question = format!("Deploy version {} to `{name}`?", plan.version.short());
    let shown = Shown {
        doc: &doc,
        plan: &plan,
        text: describe(&plan, target, None),
        question,
    };
    carry_out(&shown, args.yes, args.json, platform.as_mut(), &base, io)
}

/// Brings the target back to an earlier deployment: `--to`, else the one the platform picks.
pub(crate) fn rollback(
    args: &RollbackArgs,
    root: &Path,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    can_confirm(args.yes, io)?;
    let wanted = args.to.as_deref().map(Wanted::parse).transpose()?;
    let project = Project::open(root)?;
    let (name, target) = find_target(&project, args.target.as_deref())?;
    let base = api::target_path(&target.workspace, &project.name, name);
    let mut platform = (io.connect)(&target.platform)?;

    let wanted = match wanted {
        Some(Wanted::Short(short)) => Some(Wanted::Version(find_version(
            platform.as_mut(),
            &base,
            name,
            &short,
        )?)),
        other => other,
    };
    let request = PlanRequest::Rollback {
        to: wanted.as_ref().map(|wanted| wanted.as_str().to_owned()),
        run_as: args.run_as.clone(),
    };
    let (doc, plan) = request_plan(platform.as_mut(), &base, name, &request)?;
    let back_to = plan.rollback_to.as_deref();
    let asked_for = match &wanted {
        None => back_to.is_some(),
        Some(Wanted::Version(version)) => back_to.is_some() && plan.version == *version,
        Some(Wanted::Id(id) | Wanted::Short(id)) => back_to == Some(id),
    };
    if !asked_for {
        return Err(ProjectError::Failed(format!(
            "the platform's plan goes to {} of version {}, which is not what was asked for",
            back_to.map_or_else(
                || "no deployment".to_owned(),
                |id| format!("deployment {id}")
            ),
            plan.version.short()
        )));
    }
    let question = format!("Roll `{name}` back to version {}?", plan.version.short());
    let shown = Shown {
        doc: &doc,
        plan: &plan,
        text: describe(&plan, target, None),
        question,
    };
    carry_out(&shown, args.yes, args.json, platform.as_mut(), &base, io)
}

/// A plan as it is put to the person.
struct Shown<'a> {
    /// The platform's document.
    doc: &'a Value,
    plan: &'a Plan,
    text: String,
    question: String,
}

/// Shows the plan, asks, has the platform deploy it and waits until it is done.
fn carry_out(
    shown: &Shown<'_>,
    yes: bool,
    json: bool,
    platform: &mut dyn Platform,
    base: &str,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    let plan = shown.plan;
    if plan.unchanged {
        let result = json!({"plan": shown.doc, "deployment": null});
        print(io, json, &result, &shown.text);
        return Ok(());
    }
    confirm(yes, json, &shown.text, &shown.question, io)?;
    let request = DeployRequest {
        plan: plan.id.clone(),
    };
    let (answer, deployment) = apply(&request, &plan.version, platform, base, io)?;
    let result = json!({"plan": shown.doc, "deployment": answer});
    finish(&deployment, &plan.target, json, &result, io)
}

/// What `--to` names.
enum Wanted {
    Version(Version),
    /// The first digits of a version, as `krishiv` prints it.
    Short(String),
    /// A deployment.
    Id(String),
}

impl Wanted {
    fn parse(given: &str) -> Result<Self, ProjectError> {
        let lower = given.to_ascii_lowercase();
        let hex = lower.strip_prefix("sha256:").unwrap_or(&lower);
        let full = format!("sha256:{hex}");
        if let Some(version) = Version::parse(&full) {
            return Ok(Self::Version(version));
        }
        if (12..64).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(Self::Short(full));
        }
        if is_plain(given) {
            return Ok(Self::Id(given.to_owned()));
        }
        Err(ProjectError::Usage(format!(
            "--to {given}: expected a deployment's id, a version (`sha256:...`) or its first 12 digits"
        )))
    }

    fn as_str(&self) -> &str {
        match self {
            Self::Version(version) => version.as_str(),
            Self::Short(text) | Self::Id(text) => text,
        }
    }
}

/// A deployment as the list shows it.
struct Listed {
    id: String,
    version: Version,
    state: DeploymentState,
}

/// One page of the target's deployments, newest first, with the platform's document.
fn read_page(
    platform: &mut dyn Platform,
    base: &str,
    page: &str,
) -> Result<(Value, Vec<Listed>), ProjectError> {
    let path = format!("{base}/deployments{page}");
    let doc = platform.send("GET", &path, Body::Empty)?.json()?;
    let read = |item| {
        Ok(Listed {
            id: text(item, "id")?,
            version: version(item, "version")?,
            state: state(item)?,
        })
    };
    let items = list(&doc, "items")
        .and_then(|items| items.iter().map(read).collect())
        .map_err(unreadable_list)?;
    Ok((doc, items))
}

fn state(doc: &Value) -> Result<DeploymentState, String> {
    DeploymentState::parse(&text(doc, "state")?).ok_or_else(|| bad("state"))
}

fn unreadable_list(why: impl std::fmt::Display) -> ProjectError {
    ProjectError::Failed(format!("the platform's deployments: {why}"))
}

/// The only version of the target that starts with `short`.
fn find_version(
    platform: &mut dyn Platform,
    base: &str,
    target: &str,
    short: &str,
) -> Result<Version, ProjectError> {
    let mut found: Vec<Version> = Vec::new();
    let mut pages = vec![String::new()];
    while let Some(page) = pages.last() {
        let (doc, deployments) = read_page(platform, base, page)?;
        for Listed { version, .. } in deployments {
            if version.as_str().starts_with(short) && !found.contains(&version) {
                found.push(version);
            }
        }
        let Some(Value::String(next)) = doc.get("next_page_token") else {
            break;
        };
        if !is_plain(next) {
            return Err(unreadable_list(bad("next_page_token")));
        }
        let next = format!("?page_token={next}");
        if pages.contains(&next) || pages.len() == MAX_PAGES {
            return Err(unreadable_list("the list does not end"));
        }
        pages.push(next);
    }
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(ProjectError::NoVersion(format!(
            "no version of `{target}` starts with {short}"
        ))),
        _ => Err(ProjectError::Usage(format!(
            "{} versions of `{target}` start with {short}; give more digits",
            found.len()
        ))),
    }
}

/// Refuses a command that would have to ask and cannot, before anything is sent.
fn can_confirm(yes: bool, io: &Console<'_>) -> Result<(), ProjectError> {
    if yes || io.ask.is_some() {
        return Ok(());
    }
    let why = "nobody can answer here (no terminal, or CI or KRISHIV_NO_INPUT is set); use `-y` to go ahead \
               without asking";
    Err(ProjectError::Usage(why.to_owned()))
}

/// Shows what would change and asks, unless `yes`. With `json` stdout is kept for the one object, so the question
/// carries the text.
fn confirm(
    yes: bool,
    json: bool,
    shown: &str,
    question: &str,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    if !json {
        // Asking about a change nobody could read would be worse than stopping.
        io.out
            .write_all(shown.as_bytes())
            .and_then(|()| io.out.flush())
            .map_err(|source| ProjectError::Io {
                path: "stdout".to_owned(),
                source,
            })?;
    }
    if yes {
        return Ok(());
    }
    let question = if json {
        format!("{shown}{question}")
    } else {
        question.to_owned()
    };
    if io.ask.as_mut().is_some_and(|ask| ask(&question)) {
        return Ok(());
    }
    Err(ProjectError::Declined)
}

/// Asks for a deployment, which has to be of `wanted`, and follows it until it is no longer applying. Once the
/// platform may have accepted it, every failure says so.
fn apply(
    request: &DeployRequest,
    wanted: &Version,
    platform: &mut dyn Platform,
    base: &str,
    io: &mut Console<'_>,
) -> Result<(Value, Deployment), ProjectError> {
    let list_path = format!("{base}/deployments");
    let unanswered = |source| ProjectError::Unanswered {
        path: list_path.clone(),
        source,
    };
    // A refusal has its own exit code, or is a 4xx. A lost connection, or a gateway's 502 or 504, does not say what
    // the platform did.
    let unclear = |e: &Error| ExitCode::of(e.exit_code()) == ExitCode::Failed;
    let sent = match platform.send("POST", &list_path, Body::Json(&request.to_json())) {
        Ok(sent) => sent,
        Err(e) if unclear(&e) => return Err(unanswered(e)),
        Err(e) => return Err(e.into()),
    };
    match sent.ok() {
        Ok(()) => {}
        Err(e) if sent.status() >= 500 && unclear(&e) => return Err(unanswered(e)),
        Err(e) => return Err(e.into()),
    }

    let unknown = |id: Option<&str>, why: String, source: Option<Error>| ProjectError::Unknown {
        id: id.map(str::to_owned),
        path: id.map_or_else(|| list_path.clone(), |id| format!("{list_path}/{id}")),
        why,
        source: source.map(Box::new),
    };
    let mut doc = sent
        .json()
        .map_err(|e| unknown(None, e.to_string(), Some(e)))?;
    let given = text(&doc, "id").ok().filter(|id| is_plain(id));
    let given = given.as_deref();
    let mut deployment = read_deployment(&doc).map_err(|why| unknown(given, why, None))?;
    let id = deployment.id.clone();
    let path = format!("{list_path}/{id}");
    let mut missed = 0;
    while deployment.state == DeploymentState::Applying {
        (io.pause)();
        match platform
            .send("GET", &path, Body::Empty)
            .and_then(|a| a.json())
        {
            Ok(next) => {
                missed = 0;
                deployment = read_deployment(&next).map_err(|why| unknown(Some(&id), why, None))?;
                if deployment.id != id {
                    let why = format!("the platform answered with deployment {}", deployment.id);
                    return Err(unknown(Some(&id), why, None));
                }
                doc = next;
            }
            Err(source) => {
                missed += 1;
                if missed == MISSED_READS || !may_pass(&source) {
                    return Err(unknown(Some(&id), source.to_string(), Some(source)));
                }
            }
        }
    }
    if deployment.version != *wanted {
        let why = format!(
            "it is of version {}, not of {}",
            deployment.version.short(),
            wanted.short()
        );
        return Err(unknown(Some(&id), why, None));
    }
    Ok((doc, deployment))
}

/// Whether the next read could succeed: not for a refused sign-in or a deployment that is gone.
fn may_pass(e: &Error) -> bool {
    matches!(
        ExitCode::of(e.exit_code()),
        ExitCode::Failed | ExitCode::NotRun
    )
}

/// Prints how the deployment ended; an error unless every resource is at the version.
fn finish(
    deployment: &Deployment,
    target: &str,
    json: bool,
    result: &Value,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    let id = &deployment.id;
    let version = deployment.version.short();
    let count = |state| {
        let in_state = deployment.resources.iter().filter(|r| r.state == state);
        in_state.count()
    };
    let total = deployment.resources.len();
    let all_there = count(ResourceProgress::Done) == total;
    let done = match deployment.state {
        DeploymentState::Done | DeploymentState::Superseded => all_there,
        _ => false,
    };
    let mut shown = String::new();
    if !done {
        for resource in &deployment.resources {
            let why = resource.error.as_deref().unwrap_or("no reason given");
            let what = match resource.state {
                ResourceProgress::Done => continue,
                ResourceProgress::Failed => "failed",
                ResourceProgress::NotRun | ResourceProgress::Pending => "not run",
            };
            shown += &format!("  {what} {}: {why}\n", resource.address);
        }
    } else if deployment.state == DeploymentState::Done {
        shown = format!("`{target}` is at version {version} (deployment {id}).\n");
    } else {
        shown = format!(
            "Deployment {id} brought `{target}` to version {version}; a later one has replaced it.\n"
        );
    }
    print(io, json, result, &shown);
    let failed = count(ResourceProgress::Failed);
    let not_run = total - failed - count(ResourceProgress::Done);
    match deployment.state {
        _ if done => Ok(()),
        DeploymentState::Superseded => Err(ProjectError::Superseded {
            target: target.to_owned(),
            id: id.clone(),
        }),
        // `apply` returns no deployment that is still applying.
        DeploymentState::Cancelled => Err(ProjectError::Failed(format!(
            "deployment {id} was cancelled: {failed} of {total} resources failed, {not_run} were not run; the \
             others are at version {version}"
        ))),
        DeploymentState::Done | DeploymentState::Partial | DeploymentState::Applying => {
            Err(ProjectError::Failed(format!(
                "deployment {id}: {failed} of {total} resources failed, {not_run} were not run; the others are \
                 at version {version}"
            )))
        }
    }
}

fn print(io: &mut Console<'_>, json: bool, result: &Value, shown: &str) {
    // The platform has done its part; a closed stdout does not undo that.
    let _ = if json {
        writeln!(io.out, "{result}")
    } else {
        write!(io.out, "{shown}")
    };
}

/// Text of the platform's that can stand in a URL as it is.
fn is_plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Reads a deployment. A state this version does not know is an error: the command could not say how it ended.
fn read_deployment(doc: &Value) -> Result<Deployment, String> {
    let resources = list(doc, "resources")?.iter().map(|item| {
        Ok(ResourceState {
            address: text(item, "address")?,
            object_id: optional(item, "object_id")?,
            state: ResourceProgress::parse(&text(item, "state")?).ok_or_else(|| bad("state"))?,
            error: optional(item, "error")?,
        })
    });
    let id = text(doc, "id")?;
    if !is_plain(&id) {
        return Err(bad("id"));
    }
    Ok(Deployment {
        id,
        version: version(doc, "version")?,
        previous: match doc.get("previous") {
            Some(Value::Null) => None,
            _ => Some(version(doc, "previous")?),
        },
        state: state(doc)?,
        by: text(doc, "by")?,
        resources: resources.collect::<Result<_, String>>()?,
    })
}
