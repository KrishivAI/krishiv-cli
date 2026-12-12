// SPDX-License-Identifier: Apache-2.0
//! The laptop-to-deploy journey, one test per step, in the order a person takes them:
//! init -> dev -> test -> plan -t staging -> deploy -t staging -> the run on the platform -> rollback.
//!
//! Draft: a step that is not built is ignored with the reason it waits for. `plan` runs against a fake of the
//! proposed routes; no platform serves them yet.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use krishiv_client::session::{Answer, Body, Error};
use krishiv_project::commands::{DevArgs, InitArgs, PlanArgs, run_dev, run_init, run_plan_on};
use krishiv_project::local::{LocalData, LocalEngine, TaskOutput};
use krishiv_project::manifest::{Project, Resource};
use krishiv_project::remote::Platform;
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

/// A platform with the proposed routes that records every request.
#[derive(Clone)]
struct FakePlatform {
    plan: Rc<Planner>,
    seen: Rc<RefCell<Vec<(String, Value)>>>,
}

impl FakePlatform {
    fn new(plan: impl Fn(&str) -> (u16, Value) + 'static) -> Self {
        Self {
            plan: Rc::new(plan),
            seen: Rc::default(),
        }
    }
}

impl Platform for FakePlatform {
    fn send(&mut self, method: &str, path: &str, body: Body<'_>) -> Result<Answer, Error> {
        let (body, (status, answer)) = match body {
            Body::Json(doc) => (
                doc.clone(),
                (self.plan)(doc["bundle"].as_str().unwrap_or("")),
            ),
            Body::Bytes(kind, _) => (Value::from(kind), (201, Value::Null)),
            Body::Empty => (Value::Null, (404, Value::Null)),
        };
        let line = format!("{method} {path}");
        self.seen.borrow_mut().push((line, body));
        Ok(Answer::new(status, answer.to_string().into_bytes()))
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
        "version": version,
        "changes": [
            create("schema/workspace.sales"),
            create("table/workspace.sales.raw_orders"),
            create("compute/etl-small"),
            create("job/daily_revenue"),
        ],
        "drift": [],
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
    assert_eq!(*upload, format!("PUT {project}/bundles/{version}"));
    assert_eq!(kind, "application/x-tar");
    assert_eq!(
        *request,
        format!("POST {project}/targets/staging/deployments:plan")
    );
    assert_eq!(body["params"], json!({}));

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
            "version": version,
            "changes": [
                {"address": "compute/etl-small", "action": "keep", "fields": []},
                {"address": "job/daily_revenue", "action": "update", "fields": ["trigger.cron", "retries"]},
                {"address": "job/old", "action": "delete"},
            ],
            "drift": [
                {"address": "compute/etl-small", "field": "size", "reason": "ana: month end\u{1b}[2J"},
                {"address": "compute/etl-small", "field": "idle_stop", "reason": null},
            ],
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
            "  ! put back compute/etl-small: size was changed outside the project (ana: month end[2J)",
            "  ! put back compute/etl-small: idle_stop was changed outside the project (no reason recorded)",
            "0 to create, 1 to update, 1 to delete, 1 unchanged, 2 to put back.",
        ]
    );
}

#[test]
fn step_4_plan_of_what_is_deployed_changes_nothing() {
    let root = project();
    let platform = FakePlatform::new(|version| {
        let (status, mut plan) = first_plan(version);
        plan["base"] = json!(version);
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
#[ignore = "step 5 deploy: needs the platform's deployments route"]
fn step_5_deploy_applies_the_reviewed_plan() {
    // `krishiv plan -t staging --out p.json` then `krishiv deploy -t staging --plan p.json -y`: state Done,
    // a second plan is empty.
}

#[test]
#[ignore = "step 5 deploy: needs the platform's deployments route"]
fn step_5_deploy_of_a_stale_plan_exits_6() {}

#[test]
#[ignore = "step 6 run: needs jobs on the platform"]
fn step_6_the_job_runs_on_staging_and_records_its_version() {}

#[test]
#[ignore = "step 7 rollback: needs the platform's rollback route"]
fn step_7_rollback_points_staging_at_the_previous_version() {
    // `krishiv rollback -t staging -y`: the target's version is the first deploy's; the job keeps its id and
    // its run history.
}
