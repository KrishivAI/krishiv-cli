// SPDX-License-Identifier: Apache-2.0
//! `krishiv deploy` and `krishiv rollback`: show what would change, ask, send it, and wait until it is done.

use std::path::Path;

use krishiv_client::session::{Answer, Body, Error};
use serde_json::{Value, json};

use crate::api::{Deployment, DeploymentState, ResourceState};
use crate::commands::{DeployArgs, RollbackArgs};
use crate::manifest::Project;
use crate::plan::Version;
use crate::remote::{
    Console, Platform, bad, describe, find_target, list, make_plan, read_plan, text, version,
};
use crate::{ExitCode, ProjectError, api};

/// How many reads of a deployment's state may fail in a row before the command gives up watching it.
const MISSED_READS: u32 = 10;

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

    let shown = describe(&plan, target, None);
    // A deployment of the version already there would make it its own predecessor, and a rollback would go nowhere.
    if plan.is_empty() && plan.base.as_ref() == Some(&plan.version) {
        let result = json!({"plan": doc, "deployment": null});
        print(io, args.json, &result, &shown);
        return Ok(());
    }
    let question = format!("Deploy version {} to `{name}`?", plan.version.short());
    confirm(args.yes, args.json, &shown, &question, io)?;

    let base = api::target_path(&target.workspace, &project.name, name);
    let sent = platform.send(
        "POST",
        &format!("{base}/deployments"),
        Body::Json(&json!({"plan": plan.id})),
    )?;
    let (answer, deployment) = watch(&sent, platform.as_mut(), &base, io.pause)?;
    let result = json!({"plan": doc, "deployment": answer});
    finish(&deployment, &plan.version, name, args.json, &result, io)
}

/// Points the target at an earlier version: `--to`, else the one before the current.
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

    let (current, to) = find_versions(platform.as_mut(), &base, name, wanted)?;
    if current.version == to && current.state == DeploymentState::Done {
        let shown = format!("`{name}` is already at version {}.\n", to.short());
        print(io, args.json, &json!({"deployment": null}), &shown);
        return Ok(());
    }
    let shown = format!(
        "Rollback of `{name}` (workspace `{}` on {}): version {} -> {}\n",
        target.workspace,
        target.platform,
        current.version.short(),
        to.short()
    );
    let question = format!("Roll `{name}` back to version {}?", to.short());
    confirm(args.yes, args.json, &shown, &question, io)?;

    // The version is always sent: the one before the current may be another by now.
    let sent = platform.send(
        "POST",
        &format!("{base}:rollback"),
        Body::Json(&json!({"to": to.as_str()})),
    )?;
    let (answer, deployment) = watch(&sent, platform.as_mut(), &base, io.pause)?;
    let result = json!({"deployment": answer});
    finish(&deployment, &to, name, args.json, &result, io)
}

/// What `--to` names.
enum Wanted {
    Version(Version),
    /// The first digits of one, as `krishiv` prints it.
    Short(String),
}

impl Wanted {
    fn parse(given: &str) -> Result<Self, ProjectError> {
        if let Some(version) = Version::parse(given) {
            return Ok(Self::Version(version));
        }
        let hex = given.strip_prefix("sha256:").unwrap_or(given);
        let digits = hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if digits && (12..64).contains(&hex.len()) {
            return Ok(Self::Short(format!("sha256:{hex}")));
        }
        Err(ProjectError::Usage(format!(
            "--to {given}: expected a version (`sha256:...`) or its first 12 digits"
        )))
    }
}

/// The target's newest deployment and the version to go back to.
fn find_versions(
    platform: &mut dyn Platform,
    base: &str,
    target: &str,
    wanted: Option<Wanted>,
) -> Result<(Deployment, Version), ProjectError> {
    let invalid = |why| ProjectError::Failed(format!("the platform's deployments: {why}"));
    let mut current = None;
    let mut found: Vec<Version> = Vec::new();
    let mut page = String::new();
    loop {
        let path = format!("{base}/deployments{page}");
        let doc = platform.send("GET", &path, Body::Empty)?.json()?;
        for item in list(&doc, "items").map_err(invalid)? {
            let deployment = read_deployment(item).map_err(invalid)?;
            if let Some(Wanted::Short(short)) = &wanted
                && deployment.version.as_str().starts_with(short)
                && !found.contains(&deployment.version)
            {
                found.push(deployment.version.clone());
            }
            current.get_or_insert(deployment);
        }
        // Only a short version needs the older pages: it has to be the only one that starts so.
        match doc.get("next_page_token") {
            Some(Value::String(next)) if matches!(wanted, Some(Wanted::Short(_))) => {
                if !is_plain(next) {
                    return Err(invalid(bad("next_page_token")));
                }
                page = format!("?page_token={next}");
            }
            _ => break,
        }
    }
    let none = |why: String| ProjectError::NoVersion(why);
    let current = current.ok_or_else(|| none(format!("`{target}` has no deployment")))?;
    let to = match wanted {
        Some(Wanted::Version(version)) => version,
        Some(Wanted::Short(short)) => match found.as_slice() {
            [only] => only.clone(),
            [] => {
                return Err(none(format!(
                    "no version of `{target}` starts with {short}"
                )));
            }
            _ => {
                return Err(ProjectError::Usage(format!(
                    "{} versions of `{target}` start with {short}; give more digits",
                    found.len()
                )));
            }
        },
        None => current.previous.clone().ok_or_else(|| {
            none(format!(
                "`{target}` has no version before {}",
                current.version.short()
            ))
        })?,
    };
    Ok((current, to))
}

/// Refuses a command that would have to ask and cannot, before anything is sent.
fn can_confirm(yes: bool, io: &Console<'_>) -> Result<(), ProjectError> {
    if yes || io.ask.is_some() {
        return Ok(());
    }
    Err(ProjectError::Usage(
        "there is no terminal to ask on; use `-y` to go ahead without asking".to_owned(),
    ))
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

/// Follows the deployment the platform accepted until it is no longer applying.
fn watch(
    sent: &Answer,
    platform: &mut dyn Platform,
    base: &str,
    pause: &mut dyn FnMut(),
) -> Result<(Value, Deployment), ProjectError> {
    let invalid = |why| ProjectError::Failed(format!("the platform's deployment: {why}"));
    let mut doc = sent.json()?;
    let mut deployment = read_deployment(&doc).map_err(invalid)?;
    let path = format!("{base}/deployments/{}", deployment.id);
    let mut missed = 0;
    while deployment.state == DeploymentState::Applying {
        pause();
        match platform
            .send("GET", &path, Body::Empty)
            .and_then(|a| a.json())
        {
            Ok(next) => {
                missed = 0;
                deployment = read_deployment(&next).map_err(invalid)?;
                doc = next;
            }
            Err(source) => {
                missed += 1;
                if missed == MISSED_READS || !may_pass(&source) {
                    return Err(ProjectError::Unwatched {
                        id: deployment.id,
                        source,
                    });
                }
            }
        }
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
    wanted: &Version,
    target: &str,
    json: bool,
    result: &Value,
    io: &mut Console<'_>,
) -> Result<(), ProjectError> {
    let id = &deployment.id;
    if deployment.version != *wanted {
        return Err(ProjectError::Failed(format!(
            "deployment {id} is of version {}, not of {}",
            deployment.version.short(),
            wanted.short()
        )));
    }
    let failed: Vec<&ResourceState> = deployment.resources.iter().filter(|r| !r.ok).collect();
    let mut shown = String::new();
    if deployment.state == DeploymentState::Done {
        shown = format!(
            "`{target}` is at version {} (deployment {id}).\n",
            wanted.short()
        );
    } else {
        for resource in &failed {
            let why = resource.error.as_deref().unwrap_or("no reason given");
            shown += &format!("  failed {}: {why}\n", resource.address);
        }
    }
    print(io, json, result, &shown);
    match deployment.state {
        DeploymentState::Done => Ok(()),
        DeploymentState::Superseded => Err(ProjectError::Superseded {
            target: target.to_owned(),
            id: id.clone(),
        }),
        // `watch` returns no deployment that is still applying.
        DeploymentState::Partial | DeploymentState::Applying => Err(ProjectError::Failed(format!(
            "deployment {id}: {} of {} resources failed; the others are at version {}",
            failed.len(),
            deployment.resources.len(),
            wanted.short()
        ))),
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
    let optional = |item: &Value, key: &str| match item.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => text(item, key).map(Some),
    };
    let resources = list(doc, "resources")?.iter().map(|item| {
        Ok(ResourceState {
            address: text(item, "address")?,
            object_id: optional(item, "object_id")?,
            ok: item
                .get("ok")
                .and_then(Value::as_bool)
                .ok_or_else(|| bad("ok"))?,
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
        state: DeploymentState::parse(&text(doc, "state")?).ok_or_else(|| bad("state"))?,
        by: text(doc, "by")?,
        resources: resources.collect::<Result<_, String>>()?,
    })
}
