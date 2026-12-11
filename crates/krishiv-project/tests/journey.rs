// SPDX-License-Identifier: Apache-2.0
//! The laptop-to-deploy journey, one test per step, in the order a person takes them:
//! init -> dev -> test -> plan -t staging -> deploy -t staging -> the run on the platform -> rollback.
//!
//! Draft: every step is ignored with the reason it waits for. A step is un-ignored in the commit that makes it
//! pass; the platform steps run against a platform started by the test harness.

#[test]
#[ignore = "step 1 init: the `jobs` template is not written yet"]
fn step_1_init_writes_a_project_that_checks_clean() {
    // `krishiv init jobs sales` -> sales/krishiv.yaml, sql/, data/, .github/workflows/krishiv.yml;
    // the folder parses, every address resolves, every file a task names exists.
}

#[test]
#[ignore = "step 1 init: the `jobs` template is not written yet"]
fn step_1_init_refuses_a_folder_that_is_not_empty() {
    // exit 2, nothing written.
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
