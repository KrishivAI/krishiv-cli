// SPDX-License-Identifier: Apache-2.0
//! The laptop-to-deploy journey, one test per step, in the order a person takes them:
//! init -> dev -> test -> plan -t staging -> deploy -t staging -> the run on the platform -> rollback.
//!
//! Draft: every step is ignored with the reason it waits for. A step is un-ignored in the commit that makes it
//! pass; the platform steps run against a platform started by the test harness.

use std::path::Path;

use krishiv_project::commands::{InitArgs, run_init};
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

#[test]
#[ignore = "step 2 dev: needs the engine binary's LocalEngine"]
fn step_2_dev_runs_the_job_on_local_data() {
    // `krishiv dev --once` runs every task of job/daily_revenue in `after` order on data/; exit 0.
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
