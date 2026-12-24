// SPDX-License-Identifier: Apache-2.0
//! Whole inputs: bundles, settings files, source files and folders.
#![expect(
    clippy::unwrap_used,
    reason = "helpers of tests, which the clippy setting for tests does not cover"
)]

use std::fs;
use std::path::Path;

use krishiv_convert::{ConvertError, Options, Outcome, Project};

const TABLE: &str = "CREATE OR REFRESH MATERIALIZED VIEW daily AS SELECT 1 AS id;\n";

fn folder(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    dir
}

fn options() -> Options {
    Options {
        name: Some("shop".into()),
        storage: Some("s3://state/pipelines/".into()),
    }
}

fn outcome(project: &Project, construct: &str) -> Outcome {
    let found: Vec<_> = project
        .report
        .entries
        .iter()
        .filter(|e| e.construct == construct)
        .collect();
    assert_eq!(found.len(), 1, "{construct}: {:#?}", project.report.entries);
    found[0].outcome
}

#[test]
fn a_bundle() {
    let dir = folder(&[
        (
            "databricks.yml",
            "bundle:\n  name: Shop\ninclude:\n  - resources/*.yml\nvariables:\n  catalog:\n    default: main\n  region: {}\ntargets:\n  dev: {}\n",
        ),
        (
            "resources/daily.pipeline.yml",
            "resources:\n  pipelines:\n    daily_sales:\n      name: daily-${bundle.name}\n      catalog: ${var.catalog}\n      target: sales\n      \
             photon: true\n      continuous: true\n      surprise: 1\n      clusters:\n        - label: default\n          spark_conf: {a: b}\n      \
             configuration:\n        day: \"2026-01-01\"\n        region: ${var.region}\n        token: \"{{secrets/a/b}}\"\n      \
             libraries:\n        - notebook:\n            path: ../src/daily\n        - glob:\n            include: ../more/**\n        - jar: a.jar\n  \
             jobs:\n    nightly: {}\n",
        ),
        ("src/daily.sql", TABLE),
        ("more/a/b.sql", TABLE),
        ("more/notes.txt", "not a source file"),
    ]);
    let project = Project::convert(dir.path(), &options()).unwrap();
    assert_eq!(
        project.files["pipelines/daily_sales/spark-pipeline.yml"],
        "name: \"daily-Shop\"\nstorage: \"s3://state/pipelines/daily_sales\"\ncatalog: \"main\"\ndatabase: \"sales\"\nconfiguration:\n  \
         \"day\": \"2026-01-01\"\n  \"region\": \"${var.region}\"\n  \"token\": \"{{secrets/a/b}}\"\nlibraries:\n  \
         - glob: {include: \"src/daily.sql\"}\n  - glob: {include: \"more/**\"}\n"
    );
    let names: Vec<_> = project.files.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "krishiv.yaml",
            "migration-report.json",
            "migration-report.md",
            "pipelines/daily_sales/more/a/b.sql",
            "pipelines/daily_sales/spark-pipeline.yml",
            "pipelines/daily_sales/src/daily.sql",
        ]
    );
    assert!(project.files["krishiv.yaml"].contains("project: \"shop\"\n"));
    assert!(
        project.files["krishiv.yaml"]
            .contains("pipeline/daily_sales: { spec: pipelines/daily_sales/spark-pipeline.yml }")
    );
    for (construct, expected) in [
        ("variables.catalog", Outcome::Different),
        ("variables.region", Outcome::NotTranslated),
        ("targets", Outcome::NotTranslated),
        ("resources.jobs", Outcome::NotTranslated),
        ("photon", Outcome::Different),
        ("continuous", Outcome::NotTranslated),
        ("clusters", Outcome::Different),
        ("clusters.spark_conf", Outcome::NotTranslated),
        ("surprise", Outcome::NotRecognised),
        ("${var.region}", Outcome::NotTranslated),
        ("configuration.token", Outcome::NotTranslated),
        ("libraries.jar", Outcome::NotTranslated),
        ("../more/**", Outcome::Different),
    ] {
        assert_eq!(outcome(&project, construct), expected, "{construct}");
    }
    let entry = project
        .report
        .entries
        .iter()
        .find(|e| e.construct == "photon")
        .unwrap();
    assert_eq!(
        (entry.file.as_str(), entry.line),
        ("resources/daily.pipeline.yml", 7)
    );
}

#[test]
fn settings_as_json() {
    let dir = folder(&[
        (
            "settings.json",
            "{\n  \"name\": \"Daily\",\n  \"schema\": \"sales\",\n  \"storage\": \"dbfs:/old\",\n  \"libraries\": [\n    {\"file\": {\"path\": \"daily.sql\"}},\n    \
             {\"notebook\": {\"path\": \"/Repos/me/daily\"}}\n  ]\n}\n",
        ),
        ("daily.sql", TABLE),
    ]);
    let project = Project::convert(&dir.path().join("settings.json"), &Options::default()).unwrap();
    assert_eq!(project.name, "settings");
    let spec = &project.files["pipelines/settings/spark-pipeline.yml"];
    assert!(spec.starts_with("name: \"Daily\"\n# Set this"), "{spec}");
    assert!(
        spec.contains("\n# storage: ") && spec.contains("database: \"sales\""),
        "{spec}"
    );
    let old = project
        .report
        .entries
        .iter()
        .find(|e| e.construct == "storage" && e.file == "settings.json")
        .unwrap();
    assert_eq!((old.line, old.outcome), (4, Outcome::NotTranslated));
    assert_eq!(outcome(&project, "/Repos/me/daily"), Outcome::NotTranslated);
}

#[test]
fn checks_get_a_file_per_dataset() {
    let source = "import dlt\n\n@dlt.table\n@dlt.expect(\"positive\", \"amount > 0\")\ndef Orders():\n    return spark.read.table(\"raw\")\n";
    let dir = folder(&[("orders.py", source)]);
    let project = Project::convert(&dir.path().join("orders.py"), &options()).unwrap();
    assert_eq!(
        project.files["pipelines/orders/checks/orders.yml"],
        "dataset: \"Orders\"\nchecks:\n  - {name: \"positive\", expr: \"amount > 0\", action: warn}\n"
    );
    assert!(
        project.files["pipelines/orders/orders.py"].contains("from pyspark import pipelines as dp")
    );
}

#[test]
fn a_folder_is_one_pipeline() {
    let dir = folder(&[
        ("a.sql", TABLE),
        ("deep/b.sql", TABLE),
        (".hidden/c.sql", TABLE),
        ("d.ipynb", "{}"),
    ]);
    let project = Project::convert(dir.path(), &options()).unwrap();
    let sources: Vec<_> = project
        .files
        .keys()
        .filter(|f| f.ends_with(".sql"))
        .collect();
    assert_eq!(sources.len(), 2, "{sources:?}");
    assert_eq!(outcome(&project, "d.ipynb"), Outcome::NotTranslated);
    assert!(project.report.entries.iter().all(|e| !e.file.is_empty()));
}

#[test]
fn settings_in_a_folder_of_sources_are_reported() {
    let settings = "{\"spec\": {\"catalog\": \"main\", \"libraries\": []}}";
    let dir = folder(&[
        ("a.sql", TABLE),
        ("pipeline.json", settings),
        ("app/databricks.yml", "bundle: {name: x}\n"),
        ("more.yaml", "resources: {pipelines: {x: {}}}\n"),
        ("tsconfig.json", "{\"include\": [\"src\"]}"),
        ("template.yml", "a: {{ x }}\nb: [\n"),
    ]);
    let project = Project::convert(dir.path(), &options()).unwrap();
    for name in ["pipeline.json", "databricks.yml", "more.yaml"] {
        assert_eq!(outcome(&project, name), Outcome::NotTranslated, "{name}");
    }
    let files: Vec<_> = project
        .report
        .entries
        .iter()
        .map(|e| e.file.as_str())
        .collect();
    assert!(!files.contains(&"tsconfig.json") && !files.contains(&"template.yml"));
    assert!(files.contains(&"app/databricks.yml") && files.contains(&"."));

    fs::remove_file(dir.path().join("a.sql")).unwrap();
    let error = Project::convert(dir.path(), &options()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("app/databricks.yml: these settings"),
        "{error}"
    );
}

#[test]
fn a_converted_project_in_the_folder_is_not_converted_again() {
    let dir = folder(&[("a.sql", TABLE)]);
    let first = Project::convert(dir.path(), &options()).unwrap();
    first.write(&dir.path().join("shop")).unwrap();
    let second = Project::convert(dir.path(), &options()).unwrap();
    let sources = |p: &Project| {
        let names = p.files.keys().filter(|f| f.ends_with(".sql"));
        names.cloned().collect::<Vec<_>>()
    };
    assert_eq!(sources(&second), sources(&first));
    assert_eq!(outcome(&second, "shop/"), Outcome::Different);

    // A report alone does not make a folder a result of this command.
    fs::remove_file(dir.path().join("shop/krishiv.yaml")).unwrap();
    let third = Project::convert(dir.path(), &options()).unwrap();
    assert_ne!(sources(&third), sources(&first));
}

#[test]
fn nothing_of_a_bundle_goes_without_a_word() {
    let dir = folder(&[
        (
            "databricks.yml",
            "bundle: {uuid: 1}\nresources: {pipelines: {a: {libraries: [{file: {path: a.sql}}]}}}\n",
        ),
        ("databricks.yaml", "bundle: {name: other}\n"),
        ("a.sql", TABLE),
    ]);
    let long = "a".repeat(63);
    let options = Options {
        name: Some(long.clone()),
        ..options()
    };
    let project = Project::convert(dir.path(), &options).unwrap();
    assert_eq!(project.name, long);
    assert_eq!(outcome(&project, "bundle.uuid"), Outcome::Different);
    assert_eq!(outcome(&project, "databricks.yaml"), Outcome::NotTranslated);
}

#[test]
fn a_value_of_the_wrong_shape_is_reported() {
    let dir = folder(&[(
        "databricks.yaml",
        "bundle: shop\ninclude: resources/*.yml\nvariables: [a]\nresources:\n  jobs: {}\n  pipelines:\n    none:\n    list: []\n    \
         text:\n      libraries: a.sql\n      configuration: 1\n      clusters: {}\n    bare:\n      libraries: [a.sql]\n",
    )]);
    let project = Project::convert(dir.path(), &options()).unwrap();
    let mut found: Vec<_> = project
        .report
        .entries
        .iter()
        .filter(|e| e.outcome == Outcome::NotRecognised)
        .map(|e| (e.line, e.construct.as_str()))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            (1, "bundle"),
            (2, "include"),
            (3, "variables"),
            (8, "the pipeline"),
            (10, "libraries"),
            (11, "configuration"),
            (12, "clusters"),
            (14, "libraries"),
        ]
    );
    let empty = project
        .report
        .entries
        .iter()
        .filter(|e| e.note.contains("the new pipeline is empty"));
    assert_eq!(empty.count(), 4);
}

#[test]
fn a_bundle_of_several_files() {
    let one = "variables: {day: {default: x}}\nresources: {pipelines: {A: {libraries: [{file: {path: ../a.sql}}]}}}\n";
    let dir = folder(&[
        (
            "databricks.yml",
            "bundle: {name: null}\ninclude: [\"*.yml\", \"r/*\", gone/*.yml]\nvariables: {day: {default: y}}\n",
        ),
        ("r/1.yml", one),
        ("r/2.yml", &one.replace("variables", "sync")),
        ("r/notes.md", "* text\n: ["),
        ("a.sql", TABLE),
    ]);
    let project = Project::convert(dir.path(), &options()).unwrap();
    assert_eq!(
        outcome(&project, "include: gone/*.yml"),
        Outcome::NotTranslated
    );
    assert_eq!(outcome(&project, "r/notes.md"), Outcome::NotRecognised);
    assert_eq!(outcome(&project, "a"), Outcome::Different);
    assert!(project.files.contains_key("pipelines/a_2/a.sql"));
    let day: Vec<_> = project
        .report
        .entries
        .iter()
        .filter(|e| e.construct == "variables.day" && e.outcome == Outcome::NotTranslated)
        .map(|e| e.file.as_str())
        .collect();
    assert_eq!(day, ["r/1.yml"]);
}

#[test]
fn what_cannot_be_converted() {
    let dir = folder(&[
        ("empty/readme.txt", ""),
        ("notebooks/a.ipynb", "{}"),
        ("other.yml", "a: 1\n"),
        ("alias.yml", "libraries: &a []\nname: *a\n"),
        ("a.ipynb", "{}"),
        ("a.sql", TABLE),
    ]);
    for (input, expected) in [
        ("empty", "no pipeline found"),
        ("notebooks", "a.ipynb: a notebook file"),
        ("other.yml", "no pipeline found"),
        ("alias.yml", "alias.yml:1: "),
        ("a.ipynb", "export it from Databricks"),
        ("absent.sql", "absent.sql: "),
    ] {
        let error = Project::convert(&dir.path().join(input), &options())
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{input}: {error}");
    }
    let bad = Options {
        name: Some("My Shop".into()),
        storage: None,
    };
    assert!(matches!(
        Project::convert(&dir.path().join("a.sql"), &bad),
        Err(ConvertError::Usage(_))
    ));
}

#[test]
fn nothing_outside_the_folder_is_read() {
    let settings = "libraries:\n  - file: {path: ../secret.sql}\n  - file: {path: link.sql}\n";
    let dir = folder(&[
        ("secret.sql", "SELECT 'secret';"),
        ("in/settings.yml", settings),
    ]);
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        dir.path().join("secret.sql"),
        dir.path().join("in/link.sql"),
    )
    .unwrap();
    let project = Project::convert(&dir.path().join("in/settings.yml"), &options()).unwrap();
    assert!(
        project
            .files
            .values()
            .all(|text| !text.contains("'secret'"))
    );
    assert_eq!(outcome(&project, "../secret.sql"), Outcome::NotTranslated);
    #[cfg(unix)]
    assert!(
        project
            .report
            .entries
            .iter()
            .any(|e| e.construct == "link.sql" && e.note.contains("a link is not followed"))
    );
}

#[cfg(unix)]
#[test]
fn a_linked_bundle_is_not_read() {
    let bundle = "bundle: {name: outside}\nresources: {pipelines: {secret: {libraries: [{file: {path: a.sql}}]}}}\n";
    let own =
        "bundle: {name: own}\nresources: {pipelines: {p: {libraries: [{file: {path: a.sql}}]}}}\n";
    let dir = folder(&[("outside.yml", bundle), ("in/a.sql", TABLE)]);
    let input = dir.path().join("in");
    std::os::unix::fs::symlink(dir.path().join("outside.yml"), input.join("databricks.yml"))
        .unwrap();
    let unnamed = Options {
        name: None,
        ..options()
    };

    // The folder is one of plain source files then, and the link is in the report.
    let project = Project::convert(&input, &unnamed).unwrap();
    assert_eq!(project.name, "in");
    assert!(project.files.values().all(|text| !text.contains("secret")));
    let entries = &project.report.entries;
    assert!(
        entries
            .iter()
            .any(|e| e.file == "databricks.yml" && e.note.contains("a link is not followed"))
    );

    // The folder's own bundle is read, whichever name it has.
    fs::write(input.join("databricks.yaml"), own).unwrap();
    let project = Project::convert(&input, &unnamed).unwrap();
    assert_eq!(project.name, "own");
    assert_eq!(outcome(&project, "databricks.yml"), Outcome::NotTranslated);

    // Nothing but the link: the error says why.
    fs::remove_file(input.join("databricks.yaml")).unwrap();
    fs::remove_file(input.join("a.sql")).unwrap();
    let error = Project::convert(&input, &unnamed).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("databricks.yml: a link is not followed"),
        "{error}"
    );
}

#[test]
fn an_existing_file_is_kept() {
    let dir = folder(&[
        ("a.sql", TABLE),
        ("full/krishiv.yaml", "mine"),
        ("new/.git/config", ""),
    ]);
    let project = Project::convert(&dir.path().join("a.sql"), &options()).unwrap();
    assert!(matches!(
        project.write(&dir.path().join("full")),
        Err(ConvertError::Usage(_))
    ));
    assert_eq!(
        fs::read_to_string(dir.path().join("full/krishiv.yaml")).unwrap(),
        "mine"
    );
    project.write(&dir.path().join("new")).unwrap();
    assert_eq!(
        read(dir.path(), "new/krishiv.yaml"),
        project.files["krishiv.yaml"]
    );
    assert_eq!(
        read(dir.path(), "new/migration-report.md"),
        project.report.to_markdown()
    );
}

fn read(dir: &Path, file: &str) -> String {
    fs::read_to_string(dir.join(file)).unwrap()
}

#[cfg(feature = "commands")]
mod commands {
    use clap::Parser;
    use krishiv_convert::commands::{ConvertArgs, run_convert};

    use super::{TABLE, folder};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: ConvertArgs,
    }

    fn run(args: &[&str]) -> i32 {
        run_convert(
            &Cli::try_parse_from([&["convert"], args].concat())
                .unwrap()
                .args,
        )
    }

    #[test]
    fn exit_codes() {
        let dir = folder(&[
            ("a.sql", TABLE),
            ("bad.sql", "SOMETHING ELSE;\n"),
            ("broken.yml", "a: [\n"),
        ]);
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let (good, bad, out) = (path("a.sql"), path("bad.sql"), path("out"));
        assert_eq!(run(&[&good, "--check"]), 0);
        assert_eq!(run(&[&bad, "--check", "--json"]), 1);
        assert!(!dir.path().join("out").exists());
        assert_eq!(run(&[&bad, &out]), 0);
        assert!(dir.path().join("out/migration-report.md").exists());
        assert_eq!(run(&[&good, &out]), 2);
        assert_eq!(run(&[&path("broken.yml"), "--check"]), 1);
        assert!(Cli::try_parse_from(["convert", &good, &out, "--check"]).is_err());
    }
}
