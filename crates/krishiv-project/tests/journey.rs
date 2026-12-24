// SPDX-License-Identifier: Apache-2.0
//! The laptop-to-deploy journey, one test per step, in the order a person takes them:
//! init -> dev -> test -> plan -t staging -> deploy -t staging -> the run on the platform -> rollback.
//!
//! Draft: a step that is not built is ignored with the reason it waits for. `plan`, `deploy` and `rollback` run
//! against a fake of the proposed routes; no platform serves them yet.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::rc::Rc;

use krishiv_client::session::{Answer, Body, Error};
use krishiv_project::commands::{
    DeployArgs, DevArgs, ExportArgs, ImportArgs, InitArgs, PlanArgs, RollbackArgs, run_deploy_on,
    run_dev, run_export_on, run_import_on, run_init, run_plan_on, run_rollback_on,
};
use krishiv_project::local::{LocalData, LocalEngine, TaskOutput};
use krishiv_project::manifest::{Project, Resource};
use krishiv_project::remote::{Console, Platform};
use serde_json::{Value, json};

fn init(template: &str, dir: &Path, name: Option<&str>) -> i32 {
    run_init(&InitArgs {
        template: template.to_owned(),
        dir: Some(dir.to_owned()),
        name: name.map(str::to_owned),
    })
}

fn temp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn step_1_init_writes_a_project_that_checks_clean() {
    let root = temp();
    let dir = root.path().join("sales");
    assert_eq!(init("jobs", &dir, None), 0);

    // `open` checks every address, reference and named file.
    let project = Project::open(&dir).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(project.name, "sales", "named after the folder");
    assert_eq!(project.target(None).map(|t| t.0), Some("staging"));
    let order: Vec<_> = project
        .resources
        .values()
        .filter_map(|r| match r {
            Resource::Job(job) => Some(job.order()),
            _ => None,
        })
        .collect();
    assert_eq!(order, [Ok(vec!["load", "revenue"])]);

    // The sample data has the columns the table declares, in their order.
    let read = |path: &str| {
        std::fs::read_to_string(dir.join(path)).unwrap_or_else(|e| unreachable!("{path}: {e}"))
    };
    let declared: Vec<_> = read("schema/raw_orders.yaml")
        .lines()
        .filter_map(|l| Some(l.split_once(':')?.0.to_owned()))
        .collect();
    let csv = read("data/workspace.sales.raw_orders/orders.csv");
    assert_eq!(csv.lines().next(), Some(declared.join(",").as_str()));
    assert!(read("README.md").starts_with("# sales\n"));
    assert!(read(".github/workflows/krishiv.yml").contains("krishiv plan -t staging"));
}

#[test]
fn step_1_init_empty_is_only_the_project_file() {
    let root = temp();
    assert_eq!(init("empty", root.path(), Some("bare")), 0);
    let names: Vec<_> = std::fs::read_dir(root.path())
        .unwrap_or_else(|e| unreachable!("{e}"))
        .filter_map(|e| Some(e.ok()?.file_name()))
        .collect();
    assert_eq!(names, ["krishiv.yaml"]);
    let project = Project::open(root.path()).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        (project.name.as_str(), project.resources.len()),
        ("bare", 0)
    );
}

#[test]
fn step_1_init_refuses_a_folder_that_is_not_empty() {
    let root = temp();
    let count = || std::fs::read_dir(root.path()).map_or(0, Iterator::count);
    std::fs::create_dir(root.path().join(".git")).unwrap_or_else(|e| unreachable!("{e}"));
    std::fs::write(root.path().join("notes.txt"), "mine").unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(init("jobs", root.path(), Some("p")), 2);
    assert_eq!(count(), 2, "nothing written");

    // After `git init` alone the folder counts as empty.
    std::fs::remove_file(root.path().join("notes.txt")).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(init("jobs", root.path(), Some("p")), 0);
}

#[test]
fn step_1_init_refuses_a_bad_name_or_template_before_writing() {
    let root = temp();
    let dir = root.path().join("My Project");
    assert_eq!(init("jobs", &dir, None), 2);
    assert_eq!(init("pipelines", &dir, Some("p")), 2);
    assert!(!dir.exists());
}

#[test]
fn a_named_file_that_is_missing_is_an_error() {
    let root = temp();
    assert_eq!(init("jobs", root.path(), Some("p")), 0);
    std::fs::remove_file(root.path().join("sql/load_orders.sql"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let e = Project::open(root.path()).err().map(|e| e.to_string());
    assert_eq!(
        e.as_deref(),
        Some("krishiv.yaml: job/daily_revenue names `sql/load_orders.sql`, which does not exist")
    );
}

/// An engine that records what it is asked and fails on SQL that contains `fail_on`.
#[derive(Default)]
struct FakeEngine {
    data: Vec<LocalData>,
    ran: Vec<String>,
    fail_on: Option<&'static str>,
}

impl LocalEngine for FakeEngine {
    fn prepare(&mut self, data: &LocalData) -> Result<(), String> {
        self.data.push(data.clone());
        Ok(())
    }

    fn run_sql(&mut self, sql: &str) -> Result<TaskOutput, String> {
        self.ran.push(sql.to_owned());
        match self.fail_on {
            Some(text) if sql.contains(text) => Err("[TABLE_OR_VIEW_NOT_FOUND] no".to_owned()),
            _ => Ok(TaskOutput { rows: 1 }),
        }
    }
}

fn dev(root: &Path, selector: Option<&str>, engine: &mut FakeEngine) -> i32 {
    let args = DevArgs {
        selector: selector.map(str::to_owned),
        from: None,
        once: true,
    };
    run_dev(&args, root, engine)
}

fn project() -> tempfile::TempDir {
    let root = temp();
    assert_eq!(init("jobs", root.path(), Some("p")), 0);
    root
}

fn write(root: &Path, path: &str, text: &str) {
    std::fs::write(root.join(path), text).unwrap_or_else(|e| unreachable!("{path}: {e}"));
}

#[test]
fn step_2_dev_runs_the_job_on_local_data() {
    let root = project();
    let mut engine = FakeEngine::default();
    assert_eq!(dev(root.path(), None, &mut engine), 0);

    let [data] = engine.data.as_slice() else {
        unreachable!("one load: {:?}", engine.data)
    };
    assert_eq!(data.schemas, ["workspace.sales"]);
    let [table] = data.tables.as_slice() else {
        unreachable!("one table: {:?}", data.tables)
    };
    assert_eq!(table.name, "workspace.sales.raw_orders");
    let columns: Vec<_> = table
        .columns
        .iter()
        .flatten()
        .map(|(name, kind)| format!("{name} {kind}"))
        .collect();
    assert_eq!(
        columns,
        [
            "order_id bigint",
            "customer string",
            "order_date date",
            "amount decimal(10,2)",
            "status string"
        ]
    );
    let csv = root
        .path()
        .join("data/workspace.sales.raw_orders/orders.csv");
    assert_eq!(table.files, [csv]);

    let order: Vec<_> = engine
        .ran
        .iter()
        .map(|sql| sql.contains("TABLE workspace.sales.daily_revenue"))
        .collect();
    assert_eq!(order, [false, true], "load, then revenue");
}

#[test]
fn step_2_dev_stops_a_job_at_its_failed_task_and_exits_1() {
    let root = project();
    let mut engine = FakeEngine {
        fail_on: Some("raw_orders"),
        ..FakeEngine::default()
    };
    assert_eq!(dev(root.path(), None, &mut engine), 1);
    assert_eq!(engine.ran.len(), 1, "`revenue` waits for `load`");
}

#[test]
fn step_2_dev_runs_only_the_selected_jobs() {
    let root = project();
    let mut engine = FakeEngine::default();
    assert_eq!(dev(root.path(), Some("job/weekly_*"), &mut engine), 2);
    assert!(engine.data.is_empty() && engine.ran.is_empty());
    assert_eq!(dev(root.path(), Some("job/daily_*"), &mut engine), 0);
    assert_eq!(engine.ran.len(), 2);
}

#[test]
fn step_2_dev_refuses_what_it_cannot_run_before_the_first_task() {
    let root = project();
    let path = root.path();
    let yaml =
        std::fs::read_to_string(path.join("krishiv.yaml")).unwrap_or_else(|e| unreachable!("{e}"));
    let mut engine = FakeEngine::default();

    write(path, "sql/revenue.py", "");
    write(
        path,
        "krishiv.yaml",
        &yaml.replace("sql: sql/daily_revenue.sql", "python: sql/revenue.py"),
    );
    assert_eq!(dev(path, None, &mut engine), 2, "a Python task");

    write(path, "krishiv.yaml", &yaml);
    write(path, "schema/raw_orders.yaml", "- order_id\n");
    assert_eq!(
        dev(path, None, &mut engine),
        2,
        "columns that are not a map"
    );
    assert!(engine.data.is_empty() && engine.ran.is_empty());
}

#[test]
fn step_2_dev_loads_tables_the_project_does_not_declare() {
    let root = project();
    let folder = root.path().join("data/workspace.crm.customers");
    std::fs::create_dir(&folder).unwrap_or_else(|e| unreachable!("{e}"));
    write(&folder, "c.csv", "id\n1\n");
    write(&folder, ".hidden", "");
    let mut engine = FakeEngine::default();
    assert_eq!(dev(root.path(), None, &mut engine), 0);
    let tables: Vec<_> = engine
        .data
        .iter()
        .flat_map(|d| &d.tables)
        .map(|t| (t.name.as_str(), t.columns.is_some(), t.files.len()))
        .collect();
    assert_eq!(
        tables,
        [
            ("workspace.crm.customers", false, 1),
            ("workspace.sales.raw_orders", true, 1)
        ]
    );
}

#[test]
#[ignore = "step 2 dev: needs zero-copy branches on the platform"]
fn step_2_dev_from_staging_reads_a_branch_and_drops_it() {
    // `krishiv dev --from staging --once`: a branch of staging's tables is made in seconds, read, then dropped.
}

#[test]
#[ignore = "step 3 test: the project test format is not decided"]
fn step_3_test_runs_the_project_checks() {}

/// What the fake answers `deployments:plan` with, given the version the bundle was uploaded as.
type Planner = dyn Fn(&str) -> (u16, Value);

/// The status of a reply that never arrives.
const CUT: u16 = 0;

/// The connection broke after the request went out.
fn lost() -> Error {
    let cut = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    Error::broken("krishiv.example.com", cut)
}

/// A platform with the proposed routes that records every request.
#[derive(Clone)]
struct FakePlatform {
    plan: Rc<Planner>,
    /// What it answers every other request with, in order.
    replies: Rc<RefCell<VecDeque<(u16, Value)>>>,
    /// What the uploads before the one that stays lead to: a plan that finds its bundle gone.
    gone: Rc<RefCell<usize>>,
    seen: Rc<RefCell<Vec<(String, Value)>>>,
}

impl FakePlatform {
    fn new(plan: impl Fn(&str) -> (u16, Value) + 'static) -> Self {
        Self {
            plan: Rc::new(plan),
            replies: Rc::default(),
            gone: Rc::default(),
            seen: Rc::default(),
        }
    }
}

impl Platform for FakePlatform {
    fn send(&mut self, method: &str, path: &str, body: Body<'_>) -> Result<Answer, Error> {
        let next = || self.replies.borrow_mut().pop_front();
        let next = || next().unwrap_or_else(|| unreachable!("{method} {path}"));
        let (body, (status, answer)) = match body {
            Body::Json(doc) => (
                doc.clone(),
                match doc["bundle"].as_str() {
                    Some(_) if *self.gone.borrow() > 0 => {
                        *self.gone.borrow_mut() -= 1;
                        let class = krishiv_project::api::BUNDLE_GONE;
                        (
                            409,
                            json!({"error": {"class": class, "message": "the bundle is gone"}}),
                        )
                    }
                    Some(version) => (self.plan)(version),
                    None => next(),
                },
            ),
            Body::Bytes(kind, _) => (Value::from(kind), (201, Value::Null)),
            Body::Empty if path.ends_with("/projects:suffix") => {
                (Value::Null, (200, json!({"suffix": "ana"})))
            }
            Body::Empty => (Value::Null, next()),
        };
        let line = format!("{method} {path}");
        self.seen.borrow_mut().push((line, body));
        if status == CUT {
            return Err(lost());
        }
        // A text is sent as it is, so it is a body that is not JSON.
        let body = answer.as_str().map(str::to_owned);
        let body = body.unwrap_or_else(|| answer.to_string());
        Ok(Answer::new(status, body.into_bytes()))
    }
}

#[derive(clap::Parser)]
struct PlanCli {
    #[command(flatten)]
    args: PlanArgs,
}

/// Runs `krishiv plan` with these flags; the exit code and what it printed.
fn plan(root: &Path, platform: &FakePlatform, flags: &[&str]) -> (i32, String) {
    let cli = <PlanCli as clap::Parser>::try_parse_from([&["plan"], flags].concat())
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut out = Vec::new();
    let code = run_plan_on(
        &cli.args,
        root,
        &mut |url| {
            assert_eq!(url, "https://krishiv.example.com");
            Ok(Box::new(platform.clone()))
        },
        &mut out,
    );
    (code, String::from_utf8_lossy(&out).into_owned())
}

fn first_plan(version: &str) -> (u16, Value) {
    let create = |address: &str| json!({"address": address, "action": "create"});
    let plan = json!({
        "id": "plan_1",
        "target": "staging",
        "base": null,
        "base_deployment": null,
        "version": version,
        "rollback_to": null,
        "changes": [
            create("schema/workspace.sales"),
            create("table/workspace.sales.raw_orders"),
            create("compute/etl-small"),
            create("job/daily_revenue"),
        ],
        "drift": [],
        "identities": [],
        "kept": [],
        "unchanged": false,
    });
    (200, plan)
}

#[test]
fn step_4_first_plan_creates_every_resource() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let file = root.path().join("p.json").display().to_string();
    let flags = ["-t", "staging", "--out", file.as_str()];
    let (code, text) = plan(root.path(), &platform, &flags);
    assert_eq!(code, 0);

    let seen = platform.seen.borrow().clone();
    let [(upload, kind), (request, body)] = seen.as_slice() else {
        unreachable!("an upload and a plan: {seen:?}")
    };
    let version = body["bundle"].as_str().unwrap_or("");
    let project = "/api/v1/w/staging/projects/p";
    let encoded = version.replace("sha256:", "sha256%3A");
    assert_ne!(encoded, version);
    assert_eq!(*upload, format!("PUT {project}/bundles/{encoded}"));
    assert_eq!(kind, "application/x-tar");
    assert_eq!(
        *request,
        format!("POST {project}/targets/staging/deployments:plan")
    );
    assert_eq!(body["params"], json!({}));
    let keys: Vec<_> = body
        .as_object()
        .into_iter()
        .flat_map(|b| b.keys())
        .collect();
    assert_eq!(
        keys,
        ["bundle", "params", "resources"],
        "no run_as, no isolate"
    );
    let addresses: Vec<_> = body["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["address"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        addresses,
        [
            "schema/workspace.sales",
            "table/workspace.sales.raw_orders",
            "compute/etl-small",
            "job/daily_revenue",
        ]
    );
    let job = &body["resources"][3]["spec"];
    assert_eq!(job["compute"], "shared:etl-small");
    assert_eq!(job["tasks"][0]["key"], "load");
    assert_eq!(body["resources"][2]["spec"]["idle_stop_seconds"], 1200);

    let short = &version[7..19];
    let lines: Vec<_> = text.lines().map(str::to_owned).collect();
    assert_eq!(
        lines,
        [
            format!(
                "Plan for `staging` (workspace `staging` on https://krishiv.example.com): first deploy, version {short}"
            ),
            "  + create schema/workspace.sales".to_owned(),
            "  + create table/workspace.sales.raw_orders".to_owned(),
            "  + create compute/etl-small".to_owned(),
            "  + create job/daily_revenue".to_owned(),
            "4 to create, 0 to update, 0 to delete, 0 unchanged, 0 to put back.".to_owned(),
            format!(
                "Plan written to {file}. To apply exactly this: krishiv deploy -t staging --plan {file}"
            ),
        ]
    );

    // The file and `--json` are the platform's plan as it is.
    let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap_or_default();
    let saved = std::fs::read_to_string(&file).unwrap_or_default();
    assert_eq!(parse(&saved), first_plan(version).1);
    let (code, text) = plan(root.path(), &platform, &["--json"]);
    assert_eq!((code, parse(&text)), (0, first_plan(version).1));
}

#[test]
fn step_4_plan_shows_drift_made_in_the_console() {
    let root = project();
    let platform = FakePlatform::new(|version| {
        let plan = json!({
            "id": "plan_2",
            "target": "staging",
            "base": format!("sha256:{}", "0123456789abcdef".repeat(4)),
            "base_deployment": "d1",
            "version": version,
            "changes": [
                {"address": "compute/etl-small", "action": "keep", "fields": []},
                {"address": "job/daily_revenue", "action": "update", "fields": ["trigger.cron", "retries"]},
                {"address": "job/old", "action": "delete"},
                {"address": "table/workspace.sales.t", "action": "create", "note": "created empty"},
            ],
            "drift": [
                {"address": "compute/etl-small", "field": "size", "reason": "ana: month end\u{1b}[2J"},
                {"address": "compute/etl-small", "field": "idle_stop", "reason": null},
                {"address": "table/workspace.sales.raw_orders", "field": "note", "kept": true},
                {"address": "table/workspace.sales.t", "field": null, "reason": "ben"},
            ],
            "identities": [
                {"address": "job/daily_revenue", "from": "ana@example.com", "to": "svc-sales"},
            ],
            "kept": ["schema/workspace.old"],
            "unchanged": false,
        });
        (200, plan)
    });
    let (code, text) = plan(root.path(), &platform, &[]);
    assert_eq!(code, 0);
    assert!(text.contains("): version 0123456789ab -> "), "{text}");
    let lines: Vec<_> = text.lines().skip(1).collect();
    assert_eq!(
        lines,
        [
            "  ~ update job/daily_revenue: trigger.cron, retries",
            "  - delete job/old",
            "  + create table/workspace.sales.t (created empty)",
            "  ! put back compute/etl-small: size was changed outside the project (ana: month end[2J)",
            "  ! put back compute/etl-small: idle_stop was changed outside the project (no reason recorded)",
            "  ! leave table/workspace.sales.raw_orders: note was changed outside the project (no reason recorded)",
            "  ! table/workspace.sales.t was removed outside the project (ben)",
            "  > job/daily_revenue will run as svc-sales, not as ana@example.com",
            "  = keep schema/workspace.old: not in that version; it stays, as a rollback deletes no data",
            "1 to create, 1 to update, 1 to delete, 1 unchanged, 2 to put back.",
        ]
    );
}

#[test]
fn step_4_plan_of_what_is_deployed_changes_nothing() {
    let root = project();
    let platform = FakePlatform::new(|version| {
        let (status, mut plan) = first_plan(version);
        plan["base"] = json!(version);
        plan["base_deployment"] = json!("d1");
        plan["unchanged"] = json!(true);
        plan["changes"] = json!([{"address": "job/daily_revenue", "action": "keep"}]);
        (status, plan)
    });
    let (code, text) = plan(root.path(), &platform, &[]);
    assert_eq!(code, 0);
    assert!(text.ends_with("\nNothing to change.\n"), "{text}");
}

#[test]
fn step_4_plan_refuses_an_answer_it_cannot_show_in_full() {
    let root = project();
    let change = |address: &str, action: &str, fields: Value| json!([{"address": address, "action": action, "fields": fields}]);
    for (key, value) in [
        ("changes", change("job/j", "replace", json!([]))),
        ("changes", change("job/j", "update", json!([1]))),
        ("changes", change("widget/x", "create", json!([]))),
        ("drift", Value::Null),
        (
            "drift",
            json!([{"address": "job/j", "field": "retries", "reason": 1}]),
        ),
        ("drift", json!([{"address": "job/j", "kept": "yes"}])),
        ("identities", Value::Null),
        ("identities", json!([{"address": "job/j", "from": "ana"}])),
        ("kept", Value::Null),
        ("kept", json!([1])),
        ("kept", json!(["widget/x"])),
        ("kept", json!([{"address": "schema/workspace.old"}])),
        ("base_deployment", json!("d1")),
        // With changes in it: they would never be deployed.
        ("unchanged", json!(true)),
        ("unchanged", Value::Null),
        ("base", json!("v1")),
        ("target", json!("prod")),
        ("version", json!(format!("sha256:{}", "0".repeat(64)))),
    ] {
        let wrong = value.clone();
        let platform = FakePlatform::new(move |version| {
            let (status, mut plan) = first_plan(version);
            plan[key] = wrong.clone();
            (status, plan)
        });
        let result = plan(root.path(), &platform, &[]);
        assert_eq!(result, (1, String::new()), "{key}: {value}");
    }
}

#[test]
fn step_4_plan_exits_with_the_platforms_error() {
    let root = project();
    for (status, code) in [(403, 4), (404, 5), (409, 6), (429, 3), (500, 1)] {
        let platform = FakePlatform::new(move |_| (status, json!({"error": {"message": "no"}})));
        for flags in [&[][..], &["--json"]] {
            let result = plan(root.path(), &platform, flags);
            assert_eq!(result, (code, String::new()), "{status}");
        }
    }
}

#[test]
fn step_4_plan_checks_targets_and_params_before_it_connects() {
    let root = project();
    let yaml = std::fs::read_to_string(root.path().join("krishiv.yaml"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let params = "params:\n  owner: { type: email }\n  days: { type: integer, default: 7 }\n";
    let yaml = yaml.replace("targets:\n", &format!("{params}targets:\n"));
    write(root.path(), "krishiv.yaml", &yaml);
    let platform = FakePlatform::new(first_plan);
    let owner = "owner=ana@example.com";
    for flags in [
        &[][..],
        &["--param", "owner"],
        &["--param", "owner=ana"],
        &["--param", owner, "--param", owner],
        &["--param", owner, "--param", "days=many"],
        &["--param", owner, "--param", "size=big"],
        &["--param", owner, "-t", "qa"],
    ] {
        let result = plan(root.path(), &platform, flags);
        assert_eq!(result, (2, String::new()), "{flags:?}");
    }
    assert!(platform.seen.borrow().is_empty());

    let flags = ["--param", owner, "--param", "days=30"];
    assert_eq!(plan(root.path(), &platform, &flags).0, 0);
    assert_eq!(
        platform.seen.borrow()[1].1["params"],
        json!({"owner": "ana@example.com", "days": "30"})
    );
    let yaml = yaml.replace(", default: true", "");
    write(root.path(), "krishiv.yaml", &yaml);
    let result = plan(root.path(), &platform, &flags);
    assert_eq!(result.0, 2, "no default target");
}

#[test]
fn step_4_plan_sends_what_the_target_gets() {
    let root = project();
    let yaml = std::fs::read_to_string(root.path().join("krishiv.yaml"))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let yaml = yaml
        .replace(
            "workspace: staging, default: true",
            "workspace: staging, default: true, run_as: svc-sales, isolate: per-user",
        )
        .replace(
            "targets:\n",
            "params:\n  days: { type: integer, default: 7 }\ntargets:\n",
        );
    write(root.path(), "krishiv.yaml", &yaml);
    let platform = FakePlatform::new(first_plan);

    // The template's SQL names the schema everyone shares, so nothing is uploaded.
    assert_eq!(plan(root.path(), &platform, &[]), (2, String::new()));
    let suffix = (
        "POST /api/v1/w/staging/projects:suffix".to_owned(),
        Value::Null,
    );
    assert_eq!(*platform.seen.borrow(), std::slice::from_ref(&suffix));

    for file in ["sql/load_orders.sql", "sql/daily_revenue.sql"] {
        write(root.path(), file, "SELECT 1; SELECT 2;");
    }
    platform.seen.borrow_mut().clear();
    assert_eq!(plan(root.path(), &platform, &[]).0, 0);
    let seen = platform.seen.borrow();
    assert_eq!(seen[0], suffix);
    let body = &seen[2].1;
    assert_eq!(body["run_as"], "svc-sales");
    assert_eq!(body["isolate"], "per-user");
    assert_eq!(body["params"], json!({"days": "7"}));
    assert_eq!(
        body["resources"][1]["address"],
        "table/workspace.sales_ana.raw_orders"
    );
    let job = &body["resources"][3];
    assert_eq!(job["address"], "job/daily_revenue_ana");
    assert_eq!(job["spec"]["compute"], "shared:etl-small_ana");
    assert_eq!(
        job["spec"]["tasks"][0]["statements"],
        json!(["SELECT 1", "SELECT 2"])
    );
}

#[test]
fn step_4_plan_uploads_again_when_the_bundle_is_gone() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    for (gone, uploads, code) in [(1, 2, 0), (2, 3, 0), (3, 3, 6)] {
        platform.seen.borrow_mut().clear();
        *platform.gone.borrow_mut() = gone;
        assert_eq!(plan(root.path(), &platform, &[]).0, code, "{gone}");
        let seen = platform.seen.borrow();
        let puts = seen.iter().filter(|(line, _)| line.starts_with("PUT "));
        assert_eq!(puts.count(), uploads, "{gone}");
    }
}

#[derive(clap::Parser)]
enum ApplyCli {
    Deploy(DeployArgs),
    Rollback(RollbackArgs),
}

/// What a command did: its exit code, what it printed, what it asked and how often it waited.
#[derive(Debug, Default, PartialEq)]
struct Ran {
    code: i32,
    out: String,
    err: String,
    asked: Vec<String>,
    waits: usize,
}

/// Runs `krishiv deploy` or `rollback` at a terminal where someone types `answer`, or at none.
fn apply(root: &Path, platform: &FakePlatform, line: &[&str], answer: Option<bool>) -> Ran {
    let cli = <ApplyCli as clap::Parser>::try_parse_from([&["krishiv"], line].concat())
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut ran = Ran::default();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut ask = |question: &str| {
        ran.asked.push(question.to_owned());
        answer == Some(true)
    };
    let mut io = Console {
        connect: &mut |_| Ok(Box::new(platform.clone())),
        ask: answer.is_some().then_some(&mut ask),
        pause: &mut || ran.waits += 1,
        out: &mut out,
        err: &mut err,
    };
    ran.code = match &cli {
        ApplyCli::Deploy(args) => run_deploy_on(args, root, &mut io),
        ApplyCli::Rollback(args) => run_rollback_on(args, root, &mut io),
    };
    ran.out = String::from_utf8_lossy(&out).into_owned();
    ran.err = String::from_utf8_lossy(&err).into_owned();
    ran
}

fn reply(platform: &FakePlatform, replies: impl IntoIterator<Item = (u16, Value)>) {
    platform.replies.borrow_mut().extend(replies);
}

/// The requests so far, the uploads and plans aside.
fn sent(platform: &FakePlatform) -> Vec<(String, Value)> {
    let mut seen = platform.seen.borrow().clone();
    seen.retain(|(line, _)| !line.starts_with("PUT ") && !line.ends_with(":plan"));
    seen
}

fn version(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

fn deployment(id: &str, state: &str, version: &str, previous: Option<&str>) -> Value {
    json!({
        "id": id,
        "state": state,
        "version": version,
        "previous": previous,
        "by": "ana@example.com",
        "resources": [
            {
                "address": "compute/etl-small",
                "object_id": "c1",
                "state": if state == "done" { "done" } else { "failed" },
            },
            {"address": "job/daily_revenue", "object_id": null, "state": "done", "error": null},
        ],
    })
}

const TARGET: &str = "/api/v1/w/staging/projects/p/targets/staging";

/// A project, a platform and the plan `krishiv plan --out` saved there: its file and its version.
fn planned() -> (tempfile::TempDir, FakePlatform, String, String) {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let file = root.path().join("p.json").display().to_string();
    assert_eq!(plan(root.path(), &platform, &["--out", &file]).0, 0);
    let version = platform.seen.borrow()[1].1["bundle"].clone();
    let version = version.as_str().unwrap_or("").to_owned();
    (root, platform, file, version)
}

#[test]
fn step_5_deploy_applies_the_reviewed_plan() {
    let (root, platform, file, v) = planned();
    platform.seen.borrow_mut().clear();
    // What is deployed is the plan, not the folder as it is now.
    write(root.path(), "sql/daily_revenue.sql", "SELECT 2");
    reply(
        &platform,
        [
            (202, deployment("d1", "applying", &v, None)),
            (200, deployment("d1", "applying", &v, None)),
            (200, deployment("d1", "done", &v, None)),
        ],
    );
    let line = ["deploy", "-t", "staging", "--plan", &file, "-y"];
    let ran = apply(root.path(), &platform, &line, None);
    assert_eq!((ran.code, ran.waits), (0, 2), "{ran:?}");
    let short = &v[7..19];
    assert!(ran.out.starts_with("Plan for `staging`"), "{}", ran.out);
    let last = format!("\n`staging` is at version {short} (deployment d1).\n");
    assert!(ran.out.ends_with(&last), "{}", ran.out);
    let read = (format!("GET {TARGET}/deployments/d1"), Value::Null);
    assert_eq!(
        *platform.seen.borrow(),
        [
            (
                format!("POST {TARGET}/deployments"),
                json!({"plan": "plan_1"})
            ),
            read.clone(),
            read,
        ]
    );
}

#[test]
fn step_5_deploy_without_a_plan_makes_one_and_asks() {
    let (root, platform, _, v) = planned();
    let no = apply(root.path(), &platform, &["deploy"], Some(false));
    assert_eq!(no.code, 3);
    assert_eq!(
        no.asked,
        [format!("Deploy version {} to `staging`?", &v[7..19])]
    );
    assert!(no.out.contains("+ create job/daily_revenue"), "{}", no.out);
    assert_eq!(sent(&platform), []);

    reply(&platform, [(202, deployment("d1", "done", &v, None))]);
    let yes = apply(root.path(), &platform, &["deploy"], Some(true));
    assert_eq!((yes.code, yes.waits), (0, 0));

    // Stdout is the one object, so the plan is shown with the question.
    reply(&platform, [(202, deployment("d1", "done", &v, None))]);
    let json = apply(root.path(), &platform, &["deploy", "--json"], Some(true));
    assert!(json.asked[0].starts_with("Plan for `staging`"));
    let doc: Value = serde_json::from_str(&json.out).unwrap_or_default();
    assert_eq!(
        doc,
        json!({"plan": first_plan(&v).1, "deployment": deployment("d1", "done", &v, None)})
    );
}

#[test]
fn step_5_deploy_sends_nothing_it_cannot_ask_about() {
    let (root, platform, file, _) = planned();
    platform.seen.borrow_mut().clear();
    for line in [&["deploy"][..], &["deploy", "--plan", &file], &["rollback"]] {
        let ran = apply(root.path(), &platform, line, None);
        assert_eq!((ran.code, ran.out.as_str()), (2, ""), "{line:?}");
    }
    assert!(platform.seen.borrow().is_empty());
}

#[test]
fn step_5_deploy_of_a_stale_plan_exits_6() {
    let (root, platform, file, _) = planned();
    for json in [&[][..], &["--json"]] {
        let moved = json!({"error": {"code": "conflict", "message": "staging moved"}});
        reply(&platform, [(409, moved)]);
        let line = [&["deploy", "--plan", &file, "-y"], json].concat();
        assert_eq!(apply(root.path(), &platform, &line, None).code, 6);
    }
}

#[test]
fn step_5_deploy_refuses_a_plan_file_it_cannot_use() {
    let (root, platform, file, v) = planned();
    let mut other = first_plan(&v).1;
    other["target"] = json!("prod");
    let mut unknown = first_plan(&v).1;
    unknown["changes"][0]["action"] = json!("replace");
    for text in [other.to_string(), unknown.to_string(), "{".to_owned()] {
        write(root.path(), "p.json", &text);
        let ran = apply(
            root.path(),
            &platform,
            &["deploy", "--plan", &file, "-y"],
            None,
        );
        assert_eq!((ran.code, ran.out.as_str()), (2, ""), "{text}");
    }
    let line = ["deploy", "--plan", "/nowhere/p.json", "-y"];
    assert_eq!(apply(root.path(), &platform, &line, None).code, 1);
    assert_eq!(sent(&platform), []);
}

#[test]
fn step_5_deploy_of_what_is_there_changes_nothing() {
    let root = project();
    let platform = FakePlatform::new(|version| {
        let (status, mut plan) = first_plan(version);
        plan["base"] = json!(version);
        plan["base_deployment"] = json!("d1");
        plan["unchanged"] = json!(true);
        plan["changes"] = json!([]);
        (status, plan)
    });
    // No question either: there is nothing to confirm.
    let ran = apply(root.path(), &platform, &["deploy"], Some(false));
    assert_eq!((ran.code, ran.asked.len()), (0, 0));
    assert!(ran.out.ends_with("\nNothing to change.\n"), "{}", ran.out);
    assert_eq!(sent(&platform), []);

    // A saved plan says so only while the target is still where it was.
    let file = root.path().join("p.json").display().to_string();
    assert_eq!(plan(root.path(), &platform, &["--out", &file]).0, 0);
    let v = platform.seen.borrow()[1].1["bundle"].clone();
    let v = v.as_str().unwrap_or("");
    let moved = version('e');
    for (newest, code) in [
        (Some(deployment("d1", "done", v, None)), 0),
        (Some(deployment("d2", "done", &moved, Some(v))), 6),
        (Some(deployment("d2", "done", v, None)), 6),
        (Some(deployment("d1", "partial", v, None)), 6),
        (None, 6),
    ] {
        let items: Vec<Value> = newest.into_iter().collect();
        reply(&platform, [(200, json!({"items": items}))]);
        let ran = apply(
            root.path(),
            &platform,
            &["deploy", "--plan", &file, "-y"],
            None,
        );
        assert_eq!(ran.code, code, "{items:?}");
        assert_eq!(
            ran.err.contains("has moved since"),
            code == 6,
            "{}",
            ran.err
        );
        assert_eq!(ran.out.is_empty(), code == 6, "{}", ran.out);
    }
    assert!(
        sent(&platform)
            .iter()
            .all(|(line, _)| line.starts_with("GET "))
    );
}

#[test]
fn step_5_deploy_sends_a_plan_that_only_records() {
    let root = project();
    // The same resources, and someone else deploys them: the platform has to know who.
    let platform = FakePlatform::new(|version| {
        let (status, mut plan) = first_plan(version);
        plan["base"] = json!(version);
        plan["base_deployment"] = json!("d1");
        plan["changes"] = json!([{"address": "job/daily_revenue", "action": "keep"}]);
        (status, plan)
    });
    let no = apply(root.path(), &platform, &["deploy"], Some(false));
    assert_eq!((no.code, no.asked.len()), (3, 1));
    assert!(
        no.out.contains("\nNo resource changes. A deploy records"),
        "{}",
        no.out
    );
    let v = platform.seen.borrow()[1].1["bundle"].clone();
    let v = v.as_str().unwrap_or("");
    reply(&platform, [(202, deployment("d2", "done", v, Some(v)))]);
    assert_eq!(
        apply(root.path(), &platform, &["deploy"], Some(true)).code,
        0
    );
    assert_eq!(sent(&platform)[0].1, json!({"plan": "plan_1"}));
}

#[test]
fn step_5_deploy_prints_every_problem_of_a_plan() {
    let root = project();
    let problems = json!([
        {"field": "resources.job/daily_revenue.spec.triggers", "problem": "no such zone\u{1b}[2J"},
        {"problem": "a plan has at most 200 resources"},
    ]);
    let answer = json!({"error": {"message": "2 problems", "details": problems}});
    let platform = FakePlatform::new(move |_| (400, answer.clone()));
    let ran = apply(root.path(), &platform, &["deploy", "-y"], None);
    assert_eq!((ran.code, ran.out.as_str()), (1, ""));
    let end = "2 problems\n  resources.job/daily_revenue.spec.triggers: no such zone[2J\n  a plan has at \
               most 200 resources\n";
    assert!(ran.err.ends_with(end), "{}", ran.err);
    let ran = apply(root.path(), &platform, &["deploy", "-y", "--json"], None);
    let doc: Value = serde_json::from_str(&ran.err).unwrap_or_default();
    assert_eq!(doc["error"]["details"], problems);
}

#[test]
fn step_5_deploy_says_how_it_ended() {
    let (root, platform, file, v) = planned();
    let mut partial = deployment("d1", "partial", &v, None);
    partial["resources"][0]["error"] = json!("no capacity\u{1b}[2J");
    let of_another = deployment("d1", "done", &version('a'), None);
    let mut unknown = deployment("d1", "done", &v, None);
    unknown["state"] = json!("paused");
    let mut path = deployment("../x", "applying", &v, None);
    path["id"] = json!("../x");
    let replaced = deployment("d1", "superseded", &v, None);
    // Done as a whole with a resource that is not: the target is not at the version.
    let mut not_quite = deployment("d1", "done", &v, None);
    not_quite["resources"][0]["state"] = json!("failed");
    let mut cancelled = deployment("d1", "cancelled", &v, None);
    cancelled["resources"][0]["state"] = json!("not_run");
    cancelled["resources"][0]["error"] = json!("cancelled by ben");
    // It did its part before the later one came.
    let mut done_and_replaced = deployment("d1", "done", &v, None);
    done_and_replaced["state"] = json!("superseded");
    let no_reason = "\n  failed compute/etl-small: no reason given\n";
    let one_of_two = "deployment d1: 1 of 2 resources failed";
    let accepted = "the platform accepted the deployment d1, and how it ended is not known: ";
    let no_id = "the platform accepted the deployment, and how it ended is not known: ";
    let plan_only = "to put back.\n";
    for (answer, code, end, why) in [
        (
            partial,
            1,
            "\n  failed compute/etl-small: no capacity[2J\n",
            one_of_two,
        ),
        (not_quite, 1, no_reason, one_of_two),
        (replaced, 6, no_reason, "was replaced by a later change"),
        (
            cancelled,
            1,
            "\n  not run compute/etl-small: cancelled by ben\n",
            "was cancelled: 0 of 2 resources failed, 1 were not run",
        ),
        (done_and_replaced, 0, "; a later one has replaced it.\n", ""),
        (of_another, 1, plan_only, accepted),
        (unknown, 1, plan_only, accepted),
        (path, 1, plan_only, no_id),
        (json!("<html>"), 1, plan_only, no_id),
        (json!({}), 1, plan_only, no_id),
    ] {
        reply(&platform, [(202, answer.clone())]);
        let line = ["deploy", "--plan", &file, "-y"];
        let ran = apply(root.path(), &platform, &line, None);
        assert_eq!(ran.code, code, "{answer}");
        assert!(ran.out.ends_with(end), "{answer}: {}", ran.out);
        assert!(ran.err.contains(why), "{answer}: {}", ran.err);
    }

    // The same for an answer to a later look, the deployment of someone else included.
    let mut paused = deployment("d1", "done", &v, None);
    paused["state"] = json!("paused");
    for later in [paused, deployment("d2", "done", &v, None)] {
        reply(
            &platform,
            [(202, deployment("d1", "applying", &v, None)), (200, later)],
        );
        let ran = apply(
            root.path(),
            &platform,
            &["deploy", "--plan", &file, "-y"],
            None,
        );
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains(accepted), "{}", ran.err);
        assert!(
            ran.err.contains(&format!("{TARGET}/deployments/d1")),
            "{}",
            ran.err
        );
    }
}

#[test]
fn step_5_deploy_says_when_it_may_have_been_accepted() {
    let (root, platform, file, _) = planned();
    let line = ["deploy", "--plan", &file, "-y", "--json"];
    let quota = json!({"error": {"code": "quota_exceeded", "message": "no"}});
    for (status, answer, code, unclear) in [
        (CUT, Value::Null, 1, true),
        (504, Value::Null, 1, true),
        // Refusals: nothing was accepted, and the exit code says why.
        (422, Value::Null, 1, false),
        (403, Value::Null, 4, false),
        (429, Value::Null, 3, false),
        (503, quota, 3, false),
    ] {
        reply(&platform, [(status, answer)]);
        let ran = apply(root.path(), &platform, &line, None);
        assert_eq!(ran.code, code, "{status}");
        let error: Value = serde_json::from_str(&ran.err).unwrap_or_default();
        let message = error["error"]["message"].as_str().unwrap_or("");
        let says = message.starts_with("the deployment may have been accepted: ")
            && message.ends_with(&format!("{TARGET}/deployments"));
        assert_eq!(says, unclear, "{status}: {message}");
        assert_eq!(error["error"]["cause"].is_object(), unclear, "{status}");
    }
}

#[test]
fn step_5_deploy_outlasts_a_platform_that_is_away_for_a_moment() {
    let (root, platform, file, v) = planned();
    let line = ["deploy", "--plan", &file, "-y"];
    let applying = || (202, deployment("d1", "applying", &v, None));
    let away = || (503, Value::Null);
    reply(&platform, [applying()]);
    reply(&platform, (0..9).map(|_| away()));
    reply(&platform, [applying()]);
    reply(&platform, (0..9).map(|_| away()));
    reply(&platform, [(200, deployment("d1", "done", &v, None))]);
    assert_eq!(apply(root.path(), &platform, &line, None).code, 0);

    reply(&platform, [applying()]);
    reply(&platform, (0..10).map(|_| away()));
    let ran = apply(root.path(), &platform, &line, None);
    assert_eq!((ran.code, ran.waits), (1, 10));

    // Waiting does not bring back a right to read that was taken away.
    reply(&platform, [applying(), (403, Value::Null)]);
    let ran = apply(root.path(), &platform, &line, None);
    assert_eq!((ran.code, ran.waits), (1, 1));
    assert!(
        ran.err.contains("accepted the deployment d1,"),
        "{}",
        ran.err
    );

    // The platform accepted it, so "not run" (3) would be wrong however often the reads are refused.
    reply(&platform, [applying()]);
    reply(&platform, (0..10).map(|_| (429, Value::Null)));
    let ran = apply(root.path(), &platform, &line, None);
    assert_eq!((ran.code, ran.waits), (1, 10));
    assert!(
        ran.err.contains("accepted the deployment d1,"),
        "{}",
        ran.err
    );
}

#[test]
#[ignore = "step 6 run: needs jobs on the platform"]
fn step_6_the_job_runs_on_staging_and_records_its_version() {}

/// The target's deployments: `b` after `a`, the newest first.
fn history() -> (u16, Value) {
    let (a, b) = (version('a'), version('b'));
    let items = [
        deployment("d2", "done", &b, Some(&a)),
        deployment("d1", "done", &a, None),
    ];
    (200, json!({"items": items, "next_page_token": null}))
}

/// The plan of going back from `b` to the deployment `id` of `to`.
fn back_to(id: &str, to: &str) -> (u16, Value) {
    let (status, mut plan) = first_plan(to);
    plan["id"] = json!("plan_back");
    plan["base"] = json!(version('b'));
    plan["base_deployment"] = json!("d2");
    plan["rollback_to"] = json!(id);
    plan["changes"] =
        json!([{"address": "job/daily_revenue", "action": "update", "fields": ["retries"]}]);
    plan["kept"] = json!(["schema/workspace.new"]);
    (status, plan)
}

#[test]
fn step_7_rollback_brings_staging_back() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let (a, b) = (version('a'), version('b'));
    reply(
        &platform,
        [
            back_to("d1", &a),
            (202, deployment("d3", "applying", &a, Some(&b))),
            (200, deployment("d3", "done", &a, Some(&b))),
        ],
    );
    let ran = apply(root.path(), &platform, &["rollback"], Some(true));
    assert_eq!((ran.code, ran.waits), (0, 1), "{ran:?}");
    assert_eq!(ran.asked, ["Roll `staging` back to version aaaaaaaaaaaa?"]);
    let lines: Vec<_> = ran.out.lines().collect();
    assert_eq!(
        lines,
        [
            "Rollback of `staging` (workspace `staging` on https://krishiv.example.com): version bbbbbbbbbbbb -> \
             aaaaaaaaaaaa, as in deployment d1",
            "  ~ update job/daily_revenue: retries",
            "  = keep schema/workspace.new: not in that version; it stays, as a rollback deletes no data",
            "0 to create, 1 to update, 0 to delete, 0 unchanged, 0 to put back.",
            "`staging` is at version aaaaaaaaaaaa (deployment d3).",
        ]
    );
    // Nothing is uploaded: the platform has what it needs.
    assert_eq!(
        *platform.seen.borrow(),
        [
            (
                format!("POST {TARGET}/deployments:plan"),
                json!({"rollback": {}})
            ),
            (
                format!("POST {TARGET}/deployments"),
                json!({"plan": "plan_back"})
            ),
            (format!("GET {TARGET}/deployments/d3"), Value::Null),
        ]
    );

    // Nothing is sent after a no.
    reply(&platform, [back_to("d1", &a)]);
    assert_eq!(
        apply(root.path(), &platform, &["rollback"], Some(false)).code,
        3
    );
    assert!(platform.replies.borrow().is_empty());
}

/// What the last plan request asked to go back to.
fn asked(platform: &FakePlatform) -> Value {
    let seen = platform.seen.borrow();
    let plans = seen.iter().rev().find(|(line, _)| line.ends_with(":plan"));
    plans
        .map(|(_, body)| body["rollback"].clone())
        .unwrap_or_default()
}

#[test]
fn step_7_rollback_finds_what_is_named() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let (a, b) = (version('a'), version('b'));
    // On the second page, and there twice.
    let old = format!("sha256:{}{}", "c".repeat(12), "0".repeat(52));
    let older = |id| deployment(id, "done", &old, None);
    let pages = || {
        let (_, mut first) = history();
        first["next_page_token"] = json!("p2");
        let last = json!({"items": [older("d0"), older("c9")]});
        [(200, first), (200, last)]
    };
    let short = ["rollback", "-y", "--json", "--to", "cccccccccccc"];
    let done = deployment("d3", "done", &old, Some(&b));
    reply(&platform, pages());
    reply(&platform, [back_to("d0", &old), (202, done.clone())]);
    let ran = apply(root.path(), &platform, &short, None);
    let doc: Value = serde_json::from_str(&ran.out).unwrap_or_default();
    assert_eq!(
        (ran.code, doc),
        (
            0,
            json!({"plan": back_to("d0", &old).1, "deployment": done})
        )
    );
    let page = format!("GET {TARGET}/deployments?page_token=p2");
    assert_eq!(platform.seen.borrow()[1].0, page);
    assert_eq!(asked(&platform), json!({"to": old}));

    // A platform that gives the same page again and again.
    let mut round = pages();
    round[1].1["next_page_token"] = json!("p2");
    reply(&platform, round);
    let ran = apply(root.path(), &platform, &short, None);
    assert_eq!(ran.code, 1);
    assert!(ran.err.contains("the list does not end"), "{}", ran.err);

    // Two versions that start alike, and none.
    let mut twins = pages();
    twins[1].1["items"][1]["version"] = json!(format!("sha256:{}", "c".repeat(64)));
    reply(&platform, twins);
    assert_eq!(apply(root.path(), &platform, &short, None).code, 2);
    reply(&platform, [history()]);
    assert_eq!(apply(root.path(), &platform, &short, None).code, 5);

    // A version in full is for the platform to know, also without the prefix and in upper case. So is an id.
    let done = || (202, deployment("d3", "done", &a, Some(&b)));
    for (to, sent) in [
        (a.clone(), a.as_str()),
        (a.to_uppercase(), &a),
        (a[7..].to_uppercase(), &a),
        ("d1".to_owned(), "d1"),
    ] {
        reply(&platform, [back_to("d1", &a), done()]);
        let line = ["rollback", "-y", "--to", &to, "--run-as", "ana"];
        assert_eq!(apply(root.path(), &platform, &line, None).code, 0, "{to}");
        assert_eq!(asked(&platform), json!({"to": sent, "run_as": "ana"}));
    }

    let ran = apply(
        root.path(),
        &platform,
        &["rollback", "-y", "--to", "a/b"],
        None,
    );
    assert_eq!(ran.code, 2);
    assert!(platform.replies.borrow().is_empty());
}

#[test]
fn step_7_rollback_refuses_a_plan_of_something_else() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let (a, c) = (version('a'), version('c'));
    let mut forward = back_to("d1", &a);
    forward.1["rollback_to"] = Value::Null;
    for (answer, to) in [
        (forward, &[][..]),
        (back_to("d1", &a), &["--to", &c]),
        (back_to("d1", &a), &["--to", "d0"]),
    ] {
        reply(&platform, [answer]);
        let line = [&["rollback", "-y"], to].concat();
        let ran = apply(root.path(), &platform, &line, None);
        assert_eq!((ran.code, ran.out.as_str()), (1, ""), "{to:?}");
        assert!(ran.err.contains("not what was asked for"), "{}", ran.err);
    }
}

#[test]
fn step_7_rollback_of_a_target_that_moved_exits_6() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    // Someone deployed between the question and the answer; the platform sees that the plan's base is not the newest.
    let moved = json!({"error": {"code": "conflict", "message": "staging moved"}});
    reply(&platform, [back_to("d1", &version('a')), (409, moved)]);
    let ran = apply(root.path(), &platform, &["rollback"], Some(true));
    assert_eq!((ran.code, ran.waits), (6, 0), "{}", ran.err);
}

#[test]
fn step_7_rollback_without_a_default_prints_the_choices() {
    let root = project();
    let platform = FakePlatform::new(first_plan);
    let choices = json!([
        {"id": "d1", "version": version('a'), "by": "ana@example.com"},
        {"id": "d0", "version": version('c')},
    ]);
    let refused = json!({"error": {"message": "name one", "details": {"deployments": choices}}});
    reply(&platform, [(404, refused)]);
    let ran = apply(root.path(), &platform, &["rollback", "-y"], None);
    assert_eq!((ran.code, ran.out.as_str()), (5, ""));
    let end = "name one\n  d1  version aaaaaaaaaaaa  ana@example.com\n  d0  version cccccccccccc\n";
    assert!(ran.err.ends_with(end), "{}", ran.err);
}

#[derive(clap::Parser)]
enum ObjectCli {
    Export(ExportArgs),
    Import(ImportArgs),
}

/// Runs `krishiv export` or `import` with these words; the exit code, what it printed and, of `import`, the error.
fn object(root: &Path, platform: &FakePlatform, words: &[&str]) -> (i32, String, String) {
    let cli = <ObjectCli as clap::Parser>::try_parse_from([&["krishiv"], words].concat())
        .unwrap_or_else(|e| unreachable!("{e}"));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut connect = |url: &str| {
        assert_eq!(url, "https://krishiv.example.com");
        Ok(Box::new(platform.clone()) as Box<dyn Platform>)
    };
    let code = match &cli {
        ObjectCli::Export(args) => run_export_on(args, root, &mut connect, &mut out),
        ObjectCli::Import(args) => run_import_on(args, root, &mut connect, &mut out, &mut err),
    };
    let text = |bytes: Vec<u8>| String::from_utf8_lossy(&bytes).into_owned();
    (code, text(out), text(err))
}

fn late_orders() -> Value {
    json!({
        "version": 1, "title": "Late: orders", "saved_query": "late",
        "parameters": {"days": "3"}, "condition": {"type": "any_rows"},
        "every_minutes": 15, "for_seconds": 0, "on_no_data": "ok", "destinations": [],
    })
}

/// The alert list narrowed to `late`, as `export` reads it first.
fn listed() -> (u16, Value) {
    (200, json!({"items": [{"id": "a-1", "name": "late"}]}))
}

fn manifest(root: &Path) -> String {
    std::fs::read_to_string(root.join("krishiv.yaml")).unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn export_prints_the_object_and_changes_nothing() {
    let root = project();
    let before = manifest(root.path());
    let platform = FakePlatform::new(first_plan);
    let exported = json!({"address": "alert/late", "spec": late_orders()});
    reply(
        &platform,
        [
            listed(),
            (200, exported.clone()),
            listed(),
            (200, exported.clone()),
        ],
    );

    let (code, yaml, _) = object(root.path(), &platform, &["export", "alert/late"]);
    assert_eq!(code, 0);
    let start = "resources:\n  alert/late:\n    version: 1\n    title: \"Late: orders\"\n";
    assert!(yaml.starts_with(start), "{yaml}");
    let words = ["export", "alert/late", "--json", "-t", "staging"];
    let (code, out, _) = object(root.path(), &platform, &words);
    assert_eq!(code, 0);
    assert_eq!(serde_json::from_str::<Value>(&out).ok(), Some(exported));

    let list = "GET /api/v1/w/staging/alerts?name=late";
    let asked = "GET /api/v1/w/staging/alerts/a-1/export";
    let lines: Vec<_> = sent(&platform).into_iter().map(|(line, _)| line).collect();
    assert_eq!(lines, [list, asked, list, asked]);
    assert_eq!(manifest(root.path()), before);
}

/// What an import writes is what the next plan sends, so a deploy of it changes nothing.
#[test]
fn an_imported_object_is_planned_as_it_was_exported() {
    for template in ["jobs", "empty"] {
        let root = temp();
        assert_eq!(init(template, root.path(), Some("p")), 0);
        let before = manifest(root.path());
        let platform = FakePlatform::new(first_plan);
        let exported = json!({"address": "alert/late", "spec": late_orders()});
        reply(&platform, [listed(), (200, exported.clone())]);

        let (code, out, err) = object(root.path(), &platform, &["import", "alert/late"]);
        assert_eq!((code, err.as_str()), (0, ""), "{template}");
        assert!(
            out.starts_with("Added alert/late to krishiv.yaml."),
            "{out}"
        );
        let kept = before.trim_end().trim_end_matches(" {}");
        assert!(manifest(root.path()).starts_with(kept), "{template}");

        plan(root.path(), &platform, &[]);
        let seen = platform.seen.borrow();
        let planned = seen.iter().find(|(line, _)| line.ends_with(":plan"));
        let (_, body) = planned.unwrap_or_else(|| unreachable!("no plan: {seen:?}"));
        let resources = body["resources"].as_array();
        assert!(
            resources.is_some_and(|all| all.contains(&exported)),
            "{body}"
        );
    }
}

#[test]
fn import_refuses_without_touching_the_file() {
    let root = project();
    let before = manifest(root.path());
    let platform = FakePlatform::new(first_plan);
    // Refused before the platform is asked.
    for (address, why) in [
        ("job/daily_revenue", "is already in krishiv.yaml"),
        ("job/other", "only a `saved_query`"),
        ("alert/../x", "alert/../x"),
        ("alert/Late", "lower-case letters"),
    ] {
        let (code, out, err) = object(root.path(), &platform, &["import", address]);
        assert_eq!((code, out.as_str()), (2, ""), "{address}: {err}");
        assert!(err.contains(why), "{address}: {err}");
    }
    assert!(sent(&platform).is_empty());

    let other = json!({"address": "alert/early", "spec": late_orders()});
    let no = json!({"error": {"message": "no"}});
    for (status, answer, expected) in [
        (404, no.clone(), 5),
        (403, no, 4),
        (200, other, 1),
        (200, json!({"address": "alert/late"}), 1),
        (
            200,
            json!({"address": "alert/late", "spec": {"title": "${x}"}}),
            1,
        ),
    ] {
        reply(&platform, [listed(), (status, answer.clone())]);
        let (code, out, err) = object(root.path(), &platform, &["import", "alert/late"]);
        assert_eq!((code, out.as_str()), (expected, ""), "{answer}: {err}");
    }
    // The list answers without the object, or with an id that no path can hold.
    for (items, why) in [
        (json!([]), "there is no alert/late you can read"),
        (
            json!([{"id": "a-1", "name": "early"}]),
            "there is no alert/late you can read",
        ),
        (
            json!([{"id": "../x", "name": "late"}]),
            "not one a path can hold",
        ),
    ] {
        let before = sent(&platform).len();
        reply(&platform, [(200, json!({"items": items}))]);
        let (code, out, err) = object(root.path(), &platform, &["import", "alert/late"]);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        assert!(err.contains(why), "{err}");
        assert_eq!(sent(&platform).len(), before + 1);
    }
    assert_eq!(manifest(root.path()), before);
}

#[test]
fn import_refuses_a_target_with_names_per_person() {
    let root = project();
    let staging = "workspace: staging, default: true";
    let text = manifest(root.path()).replace(staging, &format!("{staging}, isolate: per-user"));
    write(root.path(), "krishiv.yaml", &text);
    let platform = FakePlatform::new(first_plan);
    let (code, _, err) = object(root.path(), &platform, &["import", "alert/late"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("`isolate: per-user`"), "{err}");
    assert!(sent(&platform).is_empty());
    assert_eq!(manifest(root.path()), text);
}
