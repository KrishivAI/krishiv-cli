// SPDX-License-Identifier: Apache-2.0
//! The laptop-to-deploy journey, one test per step, in the order a person takes them:
//! init -> dev -> test -> plan -t staging -> deploy -t staging -> the run on the platform -> rollback.
//!
//! Draft: every step is ignored with the reason it waits for. A step is un-ignored in the commit that makes it
//! pass; the platform steps run against a platform started by the test harness.

use std::path::Path;

use krishiv_project::commands::{DevArgs, InitArgs, run_dev, run_init};
use krishiv_project::local::{LocalData, LocalEngine, TaskOutput};
use krishiv_project::manifest::{Project, Resource};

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

#[test]
#[ignore = "step 4 plan: needs the platform's deployments:plan route"]
fn step_4_first_plan_creates_every_resource() {
    // `krishiv plan -t staging --json`: one Create per resource, in creation order; base is null.
}

#[test]
#[ignore = "step 4 plan: needs the platform's deployments:plan route"]
fn step_4_plan_shows_drift_made_in_the_console() {}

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
